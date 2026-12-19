//! Ext2/3/4 Superblock
//!
//! The superblock is kept as its raw 1024 bytes; fields are reached through
//! accessor methods.
//!
//! © Stephen Marz
//! 19 December 2026
use super::{consts::*, csum::crc32c};
use crate::image::le;

/// The raw superblock with typed accessors.
#[derive(Clone)]
pub struct Superblock {
    pub raw: Vec<u8>,
}

impl Superblock {
    /// Wrap 1024 raw bytes.
    pub fn new(raw: Vec<u8>) -> Self {
        Self { raw }
    }

    pub fn u16(&self, off: usize) -> u16 {
        le::u16_at(&self.raw, off)
    }

    pub fn u32(&self, off: usize) -> u32 {
        le::u32_at(&self.raw, off)
    }

    pub fn set_u16(&mut self, off: usize, v: u16) {
        le::put_u16(&mut self.raw, off, v);
    }

    pub fn set_u32(&mut self, off: usize, v: u32) {
        le::put_u32(&mut self.raw, off, v);
    }

    pub fn magic(&self) -> u16 {
        self.u16(SB_MAGIC)
    }

    pub fn rev_level(&self) -> u32 {
        self.u32(SB_REV_LEVEL)
    }

    pub fn compat(&self) -> u32 {
        if self.rev_level() == 0 {
            0
        } else {
            self.u32(SB_FEATURE_COMPAT)
        }
    }

    pub fn incompat(&self) -> u32 {
        if self.rev_level() == 0 {
            0
        } else {
            self.u32(SB_FEATURE_INCOMPAT)
        }
    }

    pub fn ro_compat(&self) -> u32 {
        if self.rev_level() == 0 {
            0
        } else {
            self.u32(SB_FEATURE_RO_COMPAT)
        }
    }

    pub fn has_compat(&self, f: u32) -> bool {
        self.compat() & f != 0
    }

    pub fn has_incompat(&self, f: u32) -> bool {
        self.incompat() & f != 0
    }

    pub fn has_ro_compat(&self, f: u32) -> bool {
        self.ro_compat() & f != 0
    }

    pub fn is_64bit(&self) -> bool {
        self.has_incompat(INCOMPAT_64BIT)
    }

    pub fn log_block_size(&self) -> u32 {
        self.u32(SB_LOG_BLOCK_SIZE)
    }

    pub fn blocks_count(&self) -> u64 {
        let lo = self.u32(SB_BLOCKS_COUNT_LO) as u64;
        if self.is_64bit() {
            lo | (self.u32(SB_BLOCKS_COUNT_HI) as u64) << 32
        } else {
            lo
        }
    }

    pub fn free_blocks(&self) -> u64 {
        let lo = self.u32(SB_FREE_BLOCKS_LO) as u64;
        if self.is_64bit() {
            lo | (self.u32(SB_FREE_BLOCKS_HI) as u64) << 32
        } else {
            lo
        }
    }

    pub fn set_free_blocks(&mut self, v: u64) {
        self.set_u32(SB_FREE_BLOCKS_LO, v as u32);
        if self.is_64bit() {
            self.set_u32(SB_FREE_BLOCKS_HI, (v >> 32) as u32);
        }
    }

    pub fn inodes_count(&self) -> u32 {
        self.u32(SB_INODES_COUNT)
    }

    pub fn free_inodes(&self) -> u32 {
        self.u32(SB_FREE_INODES)
    }

    pub fn set_free_inodes(&mut self, v: u32) {
        self.set_u32(SB_FREE_INODES, v);
    }

    pub fn first_data_block(&self) -> u32 {
        self.u32(SB_FIRST_DATA_BLOCK)
    }

    pub fn blocks_per_group(&self) -> u32 {
        self.u32(SB_BLOCKS_PER_GROUP)
    }

    pub fn inodes_per_group(&self) -> u32 {
        self.u32(SB_INODES_PER_GROUP)
    }

    pub fn first_ino(&self) -> u32 {
        if self.rev_level() == 0 {
            GOOD_OLD_FIRST_INO
        } else {
            self.u32(SB_FIRST_INO)
        }
    }

    pub fn inode_size(&self) -> u32 {
        if self.rev_level() == 0 {
            GOOD_OLD_INODE_SIZE as u32
        } else {
            self.u16(SB_INODE_SIZE) as u32
        }
    }

    pub fn desc_size(&self) -> u32 {
        if self.is_64bit() {
            self.u16(SB_DESC_SIZE) as u32
        } else {
            32
        }
    }

    pub fn uuid(&self) -> [u8; 16] {
        let mut u = [0u8; 16];
        u.copy_from_slice(&self.raw[SB_UUID..SB_UUID + 16]);
        u
    }

    /// Compute the superblock checksum.
    pub fn compute_csum(&self) -> u32 {
        crc32c(!0, &self.raw[..SB_CHECKSUM])
    }

    /// Store the superblock checksum.
    pub fn update_csum(&mut self) {
        let c = self.compute_csum();
        self.set_u32(SB_CHECKSUM, c);
    }
}

/// Whether the given group number is 0, 1, or a power of 3, 5, or 7.
fn is_sparse_group(g: u64) -> bool {
    if g <= 1 {
        return true;
    }
    for base in [3u64, 5, 7] {
        let mut p = base;
        while p < g {
            p *= base;
        }
        if p == g {
            return true;
        }
    }
    false
}

/// Whether group `g` carries a superblock backup.
pub fn group_has_super(sb: &Superblock, g: u64) -> bool {
    if g == 0 {
        return true;
    }
    if sb.has_compat(COMPAT_SPARSE_SUPER2) {
        return g == sb.u32(SB_BACKUP_BGS) as u64 || g == sb.u32(SB_BACKUP_BGS + 4) as u64;
    }
    if !sb.has_ro_compat(RO_COMPAT_SPARSE_SUPER) {
        return true;
    }
    is_sparse_group(g)
}
