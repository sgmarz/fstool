//! Minix 3 Filesystem Module
//!
//! © Stephen Marz
//! 8 June 2026
pub mod consts;
pub mod direntry;
pub mod fs;
pub mod inode;
pub mod mkfs;
pub mod superblock;

// Exports
pub use super::bitmap::Bitmap;
use crate::fs::{FileSystem, FsDriver};
pub use direntry::DirEntry;
pub use fs::MinixFileSystem;
pub use fs::check_valid;
pub use inode::Inode;
use std::fs::File;
pub use superblock::Superblock;

use std::io;

pub(in crate::minix) fn get_indirect_zone(
    fs: &mut MinixFileSystem,
    zone: u64,
) -> io::Result<Vec<consts::ZonePointerType>> {
    let mut buf = vec![0u8; fs.superblock.block_size as usize];
    fs.read_zone(zone, &mut buf)?;

    Ok(buf
        .as_chunks::<{ consts::ZONE_POINTER_BYTES }>()
        .0
        .iter()
        .map(|chunk| chunk.iter().rfold(0, |acc, &b| (acc << 8) | b as u32))
        .collect())
}

/// The Minix 3 plug-in.
pub struct MinixDriver;

/// The registered instance of the Minix 3 driver.
pub static DRIVER: MinixDriver = MinixDriver;

impl FsDriver for MinixDriver {
    fn name(&self) -> &'static str {
        "minix"
    }

    fn description(&self) -> &'static str {
        "Minix 3 (V3 superblock, 60-byte names)"
    }

    fn fs_types(&self) -> &'static [&'static str] {
        &["minix"]
    }

    fn probe(&self, image: &mut File) -> io::Result<bool> {
        // A short or unreadable image simply isn't Minix.
        Ok(check_valid(image).unwrap_or(false))
    }

    fn open(&self, image: File, _writable: bool) -> io::Result<Box<dyn FileSystem>> {
        Ok(Box::new(MinixFileSystem::new(image)?))
    }

    fn mkfs(&self, _fs_type: &str, image: &mut File, size: u64) -> io::Result<()> {
        MinixFileSystem::mkfs(image, size)
    }
}
