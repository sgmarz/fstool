//! FAT Nodes
//!
//! FAT has no inodes. [`FatNode`] is the in-memory stand-in for one
//! directory entry: it caches the fields of the 8.3 short entry, remembers
//! where that entry lives so it can be written back, and implements
//! [`InodeOperations`].
//!
//! © Stephen Marz
//! 19 December 2026
use super::dir::{ATTR_DIRECTORY, ATTR_READ_ONLY, SLOT};
use crate::{filetype::FileType, fs::InodeOperations, image::le};
use chrono::{Datelike, Local, NaiveDate, TimeZone, Timelike};

/// Convert a FAT date/time (local time) to seconds since the Unix epoch.
/// `tenth` is the creation time refinement in units of 10 ms (0-199).
/// Returns 0 for a zero or invalid date.
pub fn fat_to_unix(date: u16, time: u16, tenth: u8) -> u64 {
    if date == 0 {
        return 0;
    }
    let year = 1980 + (date >> 9) as i32;
    let month = ((date >> 5) & 0x0F) as u32;
    let day = (date & 0x1F) as u32;
    let hour = (time >> 11) as u32;
    let min = ((time >> 5) & 0x3F) as u32;
    let sec = ((time & 0x1F) * 2) as u32 + (tenth as u32 / 100).min(1);
    let Some(naive) = NaiveDate::from_ymd_opt(year, month, day)
        .and_then(|d| d.and_hms_opt(hour.min(23), min.min(59), sec.min(59)))
    else {
        return 0;
    };
    match Local.from_local_datetime(&naive).earliest() {
        Some(t) => t.timestamp().max(0) as u64,
        None => 0,
    }
}

/// Convert seconds since the Unix epoch to a FAT (date, time, tenth) triple
/// in local time, clamped to the representable range 1980-2107.
pub fn unix_to_fat(t: u64) -> (u16, u16, u8) {
    let Some(dt) = Local
        .timestamp_opt(t.min(i64::MAX as u64) as i64, 0)
        .single()
    else {
        return (0x21, 0, 0);
    };
    let year = dt.year();
    if year < 1980 {
        return (0x21, 0, 0); // 1980-01-01 00:00:00
    }
    if year > 2107 {
        return (0xFF9F, 0xBF7D, 0); // 2107-12-31 23:59:58
    }
    let date = (((year - 1980) as u16) << 9) | ((dt.month() as u16) << 5) | dt.day() as u16;
    let time = ((dt.hour() as u16) << 11) | ((dt.minute() as u16) << 5) | (dt.second() as u16 / 2);
    let tenth = ((dt.second() % 2) * 100) as u8;
    (date, time, tenth)
}

/// The in-memory representation of one file or directory.
#[derive(Debug, Clone)]
pub struct FatNode {
    /// Inode number of the containing directory (the root is its own
    /// parent).
    pub parent: u64,
    /// Byte offset of the 8.3 short entry in the image (0 for the root).
    pub entry_off: u64,
    /// Byte offsets of the LFN slots belonging to this entry.
    pub lfn_offs: Vec<u64>,
    pub attr: u8,
    pub first_cluster: u32,
    /// File size in bytes (always 0 on disk for directories).
    pub size: u32,
    pub crt_tenth: u8,
    pub crt_time: u16,
    pub crt_date: u16,
    pub acc_date: u16,
    pub wrt_time: u16,
    pub wrt_date: u16,
    /// The cluster chain starting at `first_cluster`.
    pub chain: Vec<u32>,
    /// Cluster size in bytes, used to report directory sizes.
    pub cluster_size: u64,
    /// Size of the fixed FAT12/16 root directory, 0 otherwise.
    pub fixed_bytes: u64,
    /// Whether the short entry on disk is out of date.
    pub dirty: bool,
}

impl FatNode {
    /// Build a node from the raw short entry `e`. `fat32` selects whether the
    /// high 16 bits of the first cluster are meaningful.
    pub fn from_entry(e: &[u8; SLOT], fat32: bool, cluster_size: u64) -> Self {
        let hi = if fat32 { le::u16_at(e, 20) as u32 } else { 0 };
        Self {
            parent: 0,
            entry_off: 0,
            lfn_offs: Vec::new(),
            attr: e[11],
            first_cluster: (hi << 16) | le::u16_at(e, 26) as u32,
            size: le::u32_at(e, 28),
            crt_tenth: e[13],
            crt_time: le::u16_at(e, 14),
            crt_date: le::u16_at(e, 16),
            acc_date: le::u16_at(e, 18),
            wrt_time: le::u16_at(e, 22),
            wrt_date: le::u16_at(e, 24),
            chain: Vec::new(),
            cluster_size,
            fixed_bytes: 0,
            dirty: false,
        }
    }

    /// Build a fresh short entry (name left blank) holding this node's
    /// fields.
    pub fn to_entry(&self) -> [u8; SLOT] {
        let mut e = [0u8; SLOT];
        e[0..11].fill(b' ');
        self.apply_to_entry(&mut e);
        e
    }

    /// Copy this node's fields (everything except the name and NT flags)
    /// into the raw short entry `e`.
    pub fn apply_to_entry(&self, e: &mut [u8; SLOT]) {
        e[11] = self.attr;
        e[13] = self.crt_tenth;
        le::put_u16(e, 14, self.crt_time);
        le::put_u16(e, 16, self.crt_date);
        le::put_u16(e, 18, self.acc_date);
        le::put_u16(e, 20, (self.first_cluster >> 16) as u16);
        le::put_u16(e, 22, self.wrt_time);
        le::put_u16(e, 24, self.wrt_date);
        le::put_u16(e, 26, self.first_cluster as u16);
        le::put_u32(e, 28, if self.is_dir() { 0 } else { self.size });
    }

    pub fn is_dir(&self) -> bool {
        self.attr & ATTR_DIRECTORY != 0
    }

    /// Set every timestamp to `t` (seconds since the Unix epoch).
    pub fn set_all_times(&mut self, t: u64) {
        let (d, tm, tenth) = unix_to_fat(t);
        self.crt_date = d;
        self.crt_time = tm;
        self.crt_tenth = tenth;
        self.wrt_date = d;
        self.wrt_time = tm;
        self.acc_date = d;
    }

    /// Set the modification time (and access date) to `t`.
    pub fn touch(&mut self, t: u64) {
        let (d, tm, _) = unix_to_fat(t);
        self.wrt_date = d;
        self.wrt_time = tm;
        self.acc_date = d;
        self.dirty = true;
    }
}

impl InodeOperations for FatNode {
    fn get_file_type(&self) -> FileType {
        if self.is_dir() {
            FileType::Directory
        } else {
            FileType::Regular
        }
    }

    /// FAT cannot change the type of an existing entry; ignored.
    fn set_file_type(&mut self, _ft: FileType) {}

    fn get_mode(&self) -> u16 {
        let mode = if self.is_dir() { 0o755 } else { 0o644 };
        if self.attr & ATTR_READ_ONLY != 0 {
            mode & !0o222
        } else {
            mode
        }
    }

    fn set_mode(&mut self, mode: u16) {
        if mode & 0o222 != 0 {
            self.attr &= !ATTR_READ_ONLY;
        } else {
            self.attr |= ATTR_READ_ONLY;
        }
        self.dirty = true;
    }

    fn get_atime(&self) -> u64 {
        fat_to_unix(self.acc_date, 0, 0)
    }

    fn set_atime(&mut self, atime: u64) {
        self.acc_date = unix_to_fat(atime).0;
        self.dirty = true;
    }

    fn get_mtime(&self) -> u64 {
        fat_to_unix(self.wrt_date, self.wrt_time, 0)
    }

    fn set_mtime(&mut self, mtime: u64) {
        let (d, t, _) = unix_to_fat(mtime);
        self.wrt_date = d;
        self.wrt_time = t;
        self.dirty = true;
    }

    fn get_ctime(&self) -> u64 {
        fat_to_unix(self.crt_date, self.crt_time, self.crt_tenth)
    }

    fn set_ctime(&mut self, ctime: u64) {
        let (d, t, tenth) = unix_to_fat(ctime);
        self.crt_date = d;
        self.crt_time = t;
        self.crt_tenth = tenth;
        self.dirty = true;
    }

    fn get_uid(&self) -> u32 {
        0
    }

    /// FAT has no owners; ignored.
    fn set_uid(&mut self, _uid: u32) {}

    fn get_gid(&self) -> u32 {
        0
    }

    /// FAT has no owners; ignored.
    fn set_gid(&mut self, _gid: u32) {}

    fn get_nlinks(&self) -> u32 {
        if self.is_dir() { 2 } else { 1 }
    }

    /// FAT has no link counts; ignored.
    fn set_nlinks(&mut self, _nlinks: u32) {}

    fn get_size(&self) -> u64 {
        if !self.is_dir() {
            self.size as u64
        } else if self.fixed_bytes != 0 {
            self.fixed_bytes
        } else {
            self.chain.len() as u64 * self.cluster_size
        }
    }

    /// Sets the recorded size only; use `FileSystem::truncate` to change
    /// the allocation.
    fn set_size(&mut self, size: u64) {
        if !self.is_dir() {
            self.size = size.min(u32::MAX as u64) as u32;
            self.dirty = true;
        }
    }

    fn get_blocks(&self) -> Vec<u64> {
        self.chain.iter().map(|&c| c as u64).collect()
    }

    /// The cluster chain is managed by the driver; ignored.
    fn set_blocks(&mut self, _blocks: &[u64]) {}

    fn get_node(&self) -> (u16, u16) {
        (0, 0)
    }

    /// FAT has no device nodes; ignored.
    fn set_node(&mut self, _major: u16, _minor: u16) {}
}
