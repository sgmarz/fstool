//! Minix 3 File System Building Routines
//!
//! Loads the on-disk bitmaps and inode table into memory. Directories are
//! read on demand by the [`crate::fs::FileSystem`] implementation.
//!
//! © Stephen Marz
//! 8 June 2026
use super::super::consts;
use super::Inode;
use super::MinixFileSystem;
use crate::minix::Bitmap;
use std::io::{self, Read, Seek, SeekFrom};
use std::slice::from_raw_parts_mut;

pub(super) fn buildfs(mut fs: MinixFileSystem) -> io::Result<MinixFileSystem> {
    let num_inodes = (fs.superblock.num_inodes as usize).div_ceil(8);
    let mut inode_bitmap = vec![0; num_inodes];
    fs.stream
        .seek(SeekFrom::Start(2 * fs.superblock.block_size as u64))?;
    fs.stream.read_exact(&mut inode_bitmap)?;
    let num_zones = (fs.superblock.num_zones as usize).div_ceil(8);
    let mut zone_bitmap = vec![0; num_zones];
    fs.stream.seek(SeekFrom::Start(
        (2 + fs.superblock.imap_blocks as u64) * fs.superblock.block_size as u64,
    ))?;
    fs.stream.read_exact(&mut zone_bitmap)?;
    fs.stream.seek(SeekFrom::Start(
        (2 + fs.superblock.imap_blocks as u64 + fs.superblock.zmap_blocks as u64)
            * fs.superblock.block_size as u64,
    ))?;
    let inode_bytes = fs.superblock.num_inodes as usize * consts::INODE_BYTES as usize;
    let mut raw_inodes = vec![0u8; inode_bytes];
    fs.stream.read_exact(&mut raw_inodes)?;
    // Copy out of the byte buffer rather than reinterpreting it, since a
    // Vec<u8> is not guaranteed to be aligned for Inode.
    let mut inodes = vec![Inode::default(); fs.superblock.num_inodes as usize];
    unsafe {
        from_raw_parts_mut(inodes.as_mut_ptr() as *mut u8, inode_bytes)
            .copy_from_slice(&raw_inodes);
    }
    let root = inodes.get(consts::ROOT_INODE as usize - 1);
    if !root.is_some_and(|r| r.is_dir()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "minix: the root inode is not a directory",
        ));
    }
    // Bit 0 of both bitmaps is reserved. Inode bitmap bit n is inode n, and
    // zone bitmap bit n is zone first_data_zone + n - 1.
    fs.imap = Bitmap::take(inode_bitmap, fs.superblock.num_inodes as usize + 1);
    let data_zones = (fs.superblock.num_zones as usize)
        .saturating_sub(fs.superblock.first_data_zone as usize)
        + 1;
    fs.zmap = Bitmap::take(zone_bitmap, data_zones);
    fs.inodes = inodes;
    verify_zone_map(&mut fs)?;
    Ok(fs)
}

/// Make sure every zone referenced by an allocated inode is marked as taken
/// in the zone bitmap. Images written by older versions of fstool numbered
/// the zone bitmap differently from Minix (off by one), which would cause
/// live zones to be handed out again. If any referenced zone is marked free,
/// the zone bitmap is rebuilt from the inodes (in memory; it reaches the image
/// on the next save).
fn verify_zone_map(fs: &mut MinixFileSystem) -> io::Result<()> {
    let first = fs.superblock.first_data_zone as u64;
    let num_zones = fs.superblock.num_zones as u64;
    let mut referenced = Vec::new();
    for ino in 1..=fs.superblock.num_inodes as u64 {
        if !fs.imap.is_set(ino as usize).unwrap_or(false) {
            continue;
        }
        let inode = fs.inodes[ino as usize - 1];
        if !(inode.is_dir() || inode.is_symlink() || inode.is_regular()) {
            continue;
        }
        fs.collect_zones(ino, &mut referenced)?;
    }
    let consistent = referenced.iter().all(|&z| {
        z >= first && z < num_zones && fs.zmap.is_set((z - first + 1) as usize).unwrap_or(false)
    });
    if consistent {
        return Ok(());
    }
    eprintln!(
        "minix: the zone bitmap does not match the inodes (possibly written by an older \
         fstool); rebuilding it. It will be written on the next save."
    );
    let mut map = vec![0u8; fs.zmap.len()];
    map[0] |= 1;
    let mut zmap = Bitmap::take(map, fs.zmap.max);
    for z in referenced {
        if z >= first && z < num_zones {
            let _ = zmap.set((z - first + 1) as usize);
        }
    }
    fs.zmap = zmap;
    Ok(())
}
