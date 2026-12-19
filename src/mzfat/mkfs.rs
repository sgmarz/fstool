//! MZFAT Make File System
//!
//! Follows "Creating a file system" in `MZFAT.adoc`.
//!
//! © Stephen Marz
//! 19 December 2026
use super::disk::{
    ENTRY_SIZE, Entry, FAT_FREE, FAT_RESERVED, MAX_BLOCKS, ROOT_ENTRY_OFFSET, Superblock, kind,
};
use crate::image::le::put_u32;
use std::{
    fs::File,
    io::{self, Seek, SeekFrom, Write},
    time::{SystemTime, UNIX_EPOCH},
};

/// Pick a block size so that small images still get a useful number of
/// blocks.
fn choose_block_size(size: u64) -> u32 {
    if size >= 16 << 20 {
        4096
    }
    else if size >= 1 << 20 {
        1024
    }
    else {
        512
    }
}

/// Write an empty MZFAT file system to `file`, which is `size` bytes long
/// and already filled with zeros.
pub fn format(file: &mut File, size: u64) -> io::Result<()> {
    let block_size = choose_block_size(size);
    let bs = block_size as usize;
    let total_blocks = (size / block_size as u64).min(MAX_BLOCKS as u64) as u32;
    let fat_blocks = Superblock::fat_blocks_for(total_blocks, block_size);
    let sb = Superblock {
        block_size,
        total_blocks,
        fat_blocks,
    };
    // Require a few data blocks so the volume is usable at all.
    if total_blocks < 8 || sb.data_start() + 4 > total_blocks {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "the image is too small for MZFAT ({} bytes; at least {} needed)",
                size,
                8 * block_size
            ),
        ));
    }

    // Block 0: the superblock, with the root directory's entry at byte 64.
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs().min(u32::MAX as u64) as u32)
        .unwrap_or(0);
    let root = Entry {
        kind: kind::DIRECTORY,
        mode: 0o755,
        atime: time,
        mtime: time,
        ctime: time,
        ..Default::default()
    };
    let mut block0 = vec![0u8; bs];
    sb.encode(&mut block0);
    let root_off = ROOT_ENTRY_OFFSET as usize;
    block0[root_off..root_off + ENTRY_SIZE].copy_from_slice(&root.encode());
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&block0)?;

    // Blocks 1 ..= fat_blocks: the FAT. The superblock, the FAT itself and
    // the padding entries past the last block are RESERVED; everything else
    // starts out FREE.
    let per_block = bs / 4;
    let mut buf = vec![0u8; bs];
    for fat_block in 0..fat_blocks as usize {
        for i in 0..per_block {
            let n = (fat_block * per_block + i) as u64;
            let value = if n < sb.data_start() as u64 || n >= total_blocks as u64 {
                FAT_RESERVED
            }
            else {
                FAT_FREE
            };
            put_u32(&mut buf, i * 4, value);
        }
        file.seek(SeekFrom::Start((1 + fat_block as u64) * block_size as u64))?;
        file.write_all(&buf)?;
    }
    file.flush()
}
