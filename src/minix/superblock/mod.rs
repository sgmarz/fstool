//! Minix 3 Superblock
//!
//! © Stephen Marz
//! 8 June 2026
use super::MinixFileSystem;
use crate::fs::{AllocationData, SuperblockOperations};
use std::io;

#[repr(C)]
pub struct Superblock {
    pub num_inodes: u32,
    pad0: u16,
    pub imap_blocks: u16,
    pub zmap_blocks: u16,
    pub first_data_zone: u16,
    pub log_zone_size: u16,
    pad1: u16,
    pub max_size: u32,
    pub num_zones: u32,
    pub magic: u16,
    pad2: u16,
    pub block_size: u16,
    pub disk_version: u8,
}

pub mod debug;
pub mod support;

impl SuperblockOperations for MinixFileSystem {
    fn get_num_inodes(&self) -> AllocationData {
        AllocationData::new(
            self.imap.count_taken() as u64,
            self.imap.count_free() as u64,
        )
    }

    fn get_num_blocks(&self) -> AllocationData {
        AllocationData::new(
            self.zmap.count_taken() as u64,
            self.zmap.count_free() as u64,
        )
    }

    fn get_block_size(&self) -> u64 {
        self.superblock.block_size as u64
    }

    fn allocate_inode(&mut self) -> io::Result<u64> {
        match self.imap.take_next() {
            Some(t) if t > 0 => Ok(t as u64),
            _ => Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "no inodes left to allocate",
            )),
        }
    }

    fn deallocate_inode(&mut self, inode_num: u64) -> io::Result<()> {
        self.imap.clear(inode_num as usize)
    }

    fn allocate_block(&mut self) -> io::Result<u64> {
        self.alloc_zone()
    }

    fn deallocate_block(&mut self, block_num: u64) -> io::Result<()> {
        self.free_zone(block_num)
    }
}
