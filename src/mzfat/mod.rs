//! MzFAT File System.
//!
//!
//! © Stephen Marz
//! 8 June 2026

use crate::{
    bitmap::Bitmap,
    cache::BlockCache,
    fs::{
        DirEntry, FileSystem, FileType, FsDriver, FsStats, InodeOperations, NewAttr,
        SuperblockOperations, unsupported,
    },
};
use std::{
    fs::File,
    io::{self, SeekFrom},
};
use superblock::Superblock;

mod consts;
mod entry;
mod mkfs;
mod superblock;

const NOT_YET: &str = "MzFAT: this operation is not implemented yet";

pub struct MzfatFileSystem {
    pub sb: Superblock, // Cached Main Boot Sector (MBS)
    pub fat: Vec<u32>,  // Cached mzFAT file allocation table
    pub bitmap: Bitmap,
    pub stream: File,
    pub bcache: BlockCache,
}

impl FileSystem for MzfatFileSystem {
    fn name(&self) -> &str {
        "mzfat"
    }

    fn is_writable(&self) -> bool {
        false
    }

    fn root_inode(&self) -> u64 {
        self.sb.root_block_offset as u64
    }

    fn stats(&mut self) -> io::Result<FsStats> {
        unsupported(NOT_YET)
    }

    fn block_size(&self) -> u64 {
        self.sb.get_block_size()
    }

    fn read_block(&mut self, _block_num: u64, _data: &mut [u8]) -> io::Result<()> {
        unsupported(NOT_YET)
    }

    fn get_inode(&mut self, _inode_num: u64) -> io::Result<&dyn InodeOperations> {
        unsupported(NOT_YET)
    }

    fn get_inode_mut(&mut self, _inode_num: u64) -> io::Result<&mut dyn InodeOperations> {
        unsupported(NOT_YET)
    }

    fn read_dir(&mut self, _dir: u64) -> io::Result<Vec<DirEntry>> {
        unsupported(NOT_YET)
    }

    fn create(&mut self, _dir: u64, _name: &str, _ftype: FileType, _attr: &NewAttr)
    -> io::Result<u64> {
        unsupported(NOT_YET)
    }

    fn link(&mut self, _dir: u64, _name: &str, _ino: u64) -> io::Result<()> {
        unsupported("links are not supported")
    }

    fn unlink(&mut self, _dir: u64, _name: &str) -> io::Result<()> {
        unsupported(NOT_YET)
    }

    fn rename(&mut self, _sd: u64, _sn: &str, _dd: u64, _dn: &str) -> io::Result<()> {
        unsupported(NOT_YET)
    }

    fn read_file(&mut self, _inode: u64, _offset: u64, _buffer: &mut [u8]) -> io::Result<u64> {
        unsupported(NOT_YET)
    }

    fn write_file(&mut self, _inode: u64, _offset: u64, _buffer: &[u8]) -> io::Result<u64> {
        unsupported(NOT_YET)
    }

    fn truncate(&mut self, _inode: u64, _size: u64) -> io::Result<u64> {
        unsupported(NOT_YET)
    }

    fn read_symlink(&mut self, _inode: u64) -> io::Result<String> {
        unsupported("symbolic links are not supported")
    }

    fn write_symlink(&mut self, _inode: u64, _target: &str) -> io::Result<u64> {
        unsupported("symbolic links are not supported")
    }

    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The MzFAT plug-in (work in progress: only mkfs and probing work).
pub struct MzfatDriver;

/// The registered instance of the MzFAT driver.
pub static DRIVER: MzfatDriver = MzfatDriver;

impl FsDriver for MzfatDriver {
    fn name(&self) -> &'static str {
        "mzfat"
    }

    fn description(&self) -> &'static str {
        "MzFAT (work in progress: create only)"
    }

    fn fs_types(&self) -> &'static [&'static str] {
        &["mzfat"]
    }

    fn probe(&self, image: &mut File) -> io::Result<bool> {
        Ok(check_valid(image).unwrap_or(false))
    }

    fn open(&self, _image: File, _writable: bool) -> io::Result<Box<dyn FileSystem>> {
        unsupported("MzFAT images cannot be opened yet")
    }

    fn mkfs(&self, _fs_type: &str, image: &mut File, size: u64) -> io::Result<()> {
        MzfatFileSystem::mkfs(image, size)
    }
}

pub fn check_valid<U: io::Read + io::Seek>(stream: &mut U) -> io::Result<bool> {
    let mut superblock_bytes = [0_u8; consts::SUPERBLOCK_SIZE];
    stream.seek(SeekFrom::Start(0))?;
    stream.read_exact(&mut superblock_bytes)?;
    let sb = Superblock::from_bytes(&superblock_bytes);
    Ok(sb.magic == consts::MZFAT_MAGIC)
}
