//! Ext2/3/4 Inodes
//!
//! An [`Inode`] is the raw on-disk inode (`s_inode_size` bytes) plus a
//! dirty flag. It implements [`InodeOperations`]; every setter marks the
//! inode dirty so that [`super::ExtFs::sync`] writes it back.
//!
//! © Stephen Marz
//! 19 December 2026
use super::consts::*;
use crate::{
    filetype::FileType,
    fs::InodeOperations,
    image::le,
    stat::{S_IFBLK, S_IFCHR, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG},
};

/// A cached inode.
#[derive(Clone)]
pub struct Inode {
    /// The raw on-disk inode.
    pub raw: Vec<u8>,
    /// Whether the inode must be written back on sync.
    pub dirty: bool,
    /// Whether the file system has the `huge_file` feature (`i_blocks_hi`).
    pub huge_file: bool,
}

/// Encode a time in seconds as the 32-bit base and the 2-bit epoch stored
/// in the `_extra` field.
fn encode_time(t: u64) -> (u32, u32) {
    let t = t as i64;
    let lo = t as i32;
    let epoch = ((t - lo as i64) >> 32) as u32 & 3;
    (lo as u32, epoch)
}

impl Inode {
    /// Wrap raw inode bytes.
    pub fn new(raw: Vec<u8>, huge_file: bool) -> Self {
        Self {
            raw,
            dirty: false,
            huge_file,
        }
    }

    pub fn u16(&self, off: usize) -> u16 {
        le::u16_at(&self.raw, off)
    }

    pub fn u32(&self, off: usize) -> u32 {
        le::u32_at(&self.raw, off)
    }

    pub fn put_u16(&mut self, off: usize, v: u16) {
        le::put_u16(&mut self.raw, off, v);
        self.dirty = true;
    }

    pub fn put_u32(&mut self, off: usize, v: u32) {
        le::put_u32(&mut self.raw, off, v);
        self.dirty = true;
    }

    /// The end of the inode fields that are present (128 + i_extra_isize).
    pub fn extra_end(&self) -> usize {
        if self.raw.len() <= GOOD_OLD_INODE_SIZE {
            return GOOD_OLD_INODE_SIZE;
        }
        let extra = self.u16(I_EXTRA_ISIZE) as usize;
        usize::min(GOOD_OLD_INODE_SIZE + extra, self.raw.len())
    }

    /// Whether the field at `off` of `len` bytes is inside the inode.
    pub fn has_field(&self, off: usize, len: usize) -> bool {
        off < GOOD_OLD_INODE_SIZE || off + len <= self.extra_end()
    }

    pub fn mode(&self) -> u16 {
        self.u16(I_MODE)
    }

    pub fn ftype_bits(&self) -> u16 {
        self.mode() & S_IFMT
    }

    pub fn is_dir(&self) -> bool {
        self.ftype_bits() == S_IFDIR
    }

    pub fn is_reg(&self) -> bool {
        self.ftype_bits() == S_IFREG
    }

    pub fn is_symlink(&self) -> bool {
        self.ftype_bits() == S_IFLNK
    }

    pub fn flags(&self) -> u32 {
        self.u32(I_FLAGS)
    }

    pub fn set_flags(&mut self, f: u32) {
        self.put_u32(I_FLAGS, f);
    }

    pub fn has_flag(&self, f: u32) -> bool {
        self.flags() & f != 0
    }

    pub fn links(&self) -> u16 {
        self.u16(I_LINKS)
    }

    pub fn size(&self) -> u64 {
        self.u32(I_SIZE_LO) as u64 | (self.u32(I_SIZE_HIGH) as u64) << 32
    }

    pub fn put_size(&mut self, size: u64) {
        self.put_u32(I_SIZE_LO, size as u32);
        self.put_u32(I_SIZE_HIGH, (size >> 32) as u32);
    }

    pub fn generation(&self) -> u32 {
        self.u32(I_GENERATION)
    }

    /// The extended attribute block, if any.
    pub fn file_acl(&self, is_64bit: bool) -> u64 {
        let lo = self.u32(I_FILE_ACL_LO) as u64;
        if is_64bit {
            lo | (self.u16(I_FILE_ACL_HI) as u64) << 32
        } else {
            lo
        }
    }

    /// `i_blocks` as stored (512-byte units, or fs blocks with HUGE_FILE_FL).
    pub fn blocks_raw(&self) -> u64 {
        let lo = self.u32(I_BLOCKS_LO) as u64;
        if self.huge_file {
            lo | (self.u16(I_BLOCKS_HI) as u64) << 32
        } else {
            lo
        }
    }

    /// `i_blocks` in 512-byte sectors.
    pub fn sectors(&self, block_size: u64) -> u64 {
        if self.huge_file && self.has_flag(HUGE_FILE_FL) {
            self.blocks_raw().saturating_mul(block_size / 512)
        } else {
            self.blocks_raw()
        }
    }

    /// The raw `i_block` area (60 bytes).
    pub fn i_block(&self) -> &[u8] {
        &self.raw[I_BLOCK..I_BLOCK + I_BLOCK_LEN]
    }

    pub fn set_i_block(&mut self, data: &[u8; I_BLOCK_LEN]) {
        self.raw[I_BLOCK..I_BLOCK + I_BLOCK_LEN].copy_from_slice(data);
        self.dirty = true;
    }

    fn get_time(&self, off: usize, extra_off: usize) -> u64 {
        let base = self.u32(off) as i32 as i64;
        let epoch = if self.has_field(extra_off, 4) {
            (self.u32(extra_off) & 3) as i64
        } else {
            0
        };
        let t = base + (epoch << 32);
        if t < 0 { 0 } else { t as u64 }
    }

    fn put_time(&mut self, off: usize, extra_off: usize, t: u64) {
        let (lo, epoch) = encode_time(t);
        self.put_u32(off, lo);
        if self.has_field(extra_off, 4) {
            self.put_u32(extra_off, epoch);
        }
    }

    /// Set the creation time if the inode has room for it.
    pub fn set_crtime(&mut self, t: u64) {
        if self.has_field(I_CRTIME_EXTRA, 4) {
            self.put_time(I_CRTIME, I_CRTIME_EXTRA, t);
        }
    }

    pub fn set_dtime(&mut self, t: u64) {
        self.put_u32(I_DTIME, t as u32);
    }
}

impl InodeOperations for Inode {
    fn get_file_type(&self) -> FileType {
        self.mode().into()
    }

    fn set_file_type(&mut self, ft: FileType) {
        let bits: u16 = ft.into();
        let mode = (self.mode() & !S_IFMT) | bits;
        self.put_u16(I_MODE, mode);
    }

    fn get_mode(&self) -> u16 {
        self.mode() & !S_IFMT
    }

    fn set_mode(&mut self, mode: u16) {
        let mode = (self.mode() & S_IFMT) | (mode & !S_IFMT);
        self.put_u16(I_MODE, mode);
    }

    fn get_atime(&self) -> u64 {
        self.get_time(I_ATIME, I_ATIME_EXTRA)
    }

    fn set_atime(&mut self, atime: u64) {
        self.put_time(I_ATIME, I_ATIME_EXTRA, atime);
    }

    fn get_mtime(&self) -> u64 {
        self.get_time(I_MTIME, I_MTIME_EXTRA)
    }

    fn set_mtime(&mut self, mtime: u64) {
        self.put_time(I_MTIME, I_MTIME_EXTRA, mtime);
    }

    fn get_ctime(&self) -> u64 {
        self.get_time(I_CTIME, I_CTIME_EXTRA)
    }

    fn set_ctime(&mut self, ctime: u64) {
        self.put_time(I_CTIME, I_CTIME_EXTRA, ctime);
    }

    fn get_uid(&self) -> u32 {
        self.u16(I_UID) as u32 | (self.u16(I_UID_HI) as u32) << 16
    }

    fn set_uid(&mut self, uid: u32) {
        self.put_u16(I_UID, uid as u16);
        self.put_u16(I_UID_HI, (uid >> 16) as u16);
    }

    fn get_gid(&self) -> u32 {
        self.u16(I_GID) as u32 | (self.u16(I_GID_HI) as u32) << 16
    }

    fn set_gid(&mut self, gid: u32) {
        self.put_u16(I_GID, gid as u16);
        self.put_u16(I_GID_HI, (gid >> 16) as u16);
    }

    fn get_nlinks(&self) -> u32 {
        self.links() as u32
    }

    fn set_nlinks(&mut self, nlinks: u32) {
        self.put_u16(I_LINKS, u32::min(nlinks, u16::MAX as u32) as u16);
    }

    fn get_size(&self) -> u64 {
        self.size()
    }

    /// Sets the raw size field only; use `FileSystem::truncate` to change
    /// the allocated data.
    fn set_size(&mut self, size: u64) {
        self.put_size(size);
    }

    /// Block-mapped inodes show the 15 `i_block` pointers; extent-mapped
    /// inodes show the blocks referenced by the root node of the tree.
    fn get_blocks(&self) -> Vec<u64> {
        let ib = self.i_block();
        let ft = self.ftype_bits();
        if ft == S_IFCHR || ft == S_IFBLK || self.has_flag(INLINE_DATA_FL) {
            return Vec::new();
        }
        if self.has_flag(EXTENTS_FL) {
            if le::u16_at(ib, 0) != EXT_MAGIC_EXTENT {
                return Vec::new();
            }
            let entries = usize::min(le::u16_at(ib, 2) as usize, 4);
            let depth = le::u16_at(ib, 6);
            let mut v = Vec::with_capacity(entries);
            for i in 0..entries {
                let e = 12 + i * 12;
                if depth == 0 {
                    v.push(le::u32_at(ib, e + 8) as u64 | (le::u16_at(ib, e + 6) as u64) << 32);
                } else {
                    v.push(le::u32_at(ib, e + 4) as u64 | (le::u16_at(ib, e + 8) as u64) << 32);
                }
            }
            return v;
        }
        if self.is_symlink() && self.size() < I_BLOCK_LEN as u64 && self.blocks_raw() == 0 {
            return Vec::new();
        }
        (0..15).map(|i| le::u32_at(ib, i * 4) as u64).collect()
    }

    /// Block pointers are managed by the driver; this is a no-op.
    fn set_blocks(&mut self, _blocks: &[u64]) {}

    fn get_node(&self) -> (u16, u16) {
        let ib = self.i_block();
        let old = le::u32_at(ib, 0);
        if old != 0 {
            (((old >> 8) & 0xFF) as u16, (old & 0xFF) as u16)
        } else {
            let new = le::u32_at(ib, 4);
            (
                ((new & 0xFFF00) >> 8) as u16,
                ((new & 0xFF) | ((new >> 12) & 0xFFF00)) as u16,
            )
        }
    }

    fn set_node(&mut self, major: u16, minor: u16) {
        let (major, minor) = (major as u32, minor as u32);
        let mut ib = [0u8; I_BLOCK_LEN];
        if major < 256 && minor < 256 {
            le::put_u32(&mut ib, 0, (major << 8) | minor);
        } else {
            le::put_u32(
                &mut ib,
                4,
                (minor & 0xFF) | (major << 8) | ((minor & !0xFF) << 12),
            );
        }
        self.set_i_block(&ib);
    }
}
