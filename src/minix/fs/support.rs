//! Minix 3 File System Support Routines
//!
//! © Stephen Marz
//! 8 June 2026
use super::build::buildfs;
use super::{Bitmap, MinixFileSystem, Superblock};
use crate::cache::BlockCache;
use std::{fs::File, io};

impl MinixFileSystem {
    pub fn new(mut stream: File) -> io::Result<Self> {
        let superblock = Superblock::from_stream(&mut stream)?;

        if !superblock.is_valid() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid superblock magic number",
            ));
        }

        buildfs(Self {
            superblock,
            imap: Bitmap::default(),
            zmap: Bitmap::default(),
            inodes: Vec::default(),
            stream,
            bcache: BlockCache::default(),
        })
    }
}

/// Whether the stream holds a Minix 3 file system: the magic number must
/// match and the geometry must be sane.
pub fn check_valid<U: io::Read + io::Seek>(stream: &mut U) -> io::Result<bool> {
    let sb = Superblock::from_stream(stream)?;
    Ok(sb.is_valid()
        && sb.block_size.is_power_of_two()
        && sb.block_size >= 1024
        && sb.num_inodes > 0
        && sb.imap_blocks > 0
        && sb.zmap_blocks > 0
        && (sb.first_data_zone as u32) < sb.num_zones)
}
