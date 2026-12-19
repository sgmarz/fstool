//! # MZFAT On-Disk Structures
//! ## Overview
//! Everything in this file is a direct translation of the tables in
//! `MZFAT.adoc`. All multi-byte numbers are little-endian. The structures are
//! decoded and encoded field by field (no `unsafe`, no packed structs), so
//! the byte offsets below can be compared one to one with the specification.
//! ## Authors
//! © Stephen Marz - 19 December 2026
use crate::{
    filetype::FileType,
    fs::InodeOperations,
    image::le::{put_u16, put_u32, u16_at, u32_at},
};
use std::io;

/// The first 8 bytes of every MZFAT image.
pub const SIGNATURE: [u8; 8] = *b"MZFAT\0\0\0";
/// The only version of the format.
pub const VERSION: u32 = 1;
/// Smallest and largest allowed block sizes (both powers of two).
pub const MIN_BLOCK_SIZE: u32 = 512;
pub const MAX_BLOCK_SIZE: u32 = 65536;
/// Block numbers at or above this value would collide with the special FAT
/// values, so a volume can have at most this many blocks.
pub const MAX_BLOCKS: u32 = 0xFFFF_FFF0;

/// FAT entry: the block is free.
pub const FAT_FREE: u32 = 0x0000_0000;
/// FAT entry: the block is the last block of its chain.
pub const FAT_END: u32 = 0xFFFF_FFFF;
/// FAT entry: the block holds the superblock or the FAT itself (or does not
/// exist) and must never be allocated.
pub const FAT_RESERVED: u32 = 0xFFFF_FFFE;

/// Size of one directory entry in bytes.
pub const ENTRY_SIZE: usize = 64;
/// Longest file name in bytes.
pub const NAME_MAX: usize = 32;
/// Byte offset of the root directory's entry inside the superblock.
pub const ROOT_ENTRY_OFFSET: u64 = 64;
/// Longest symbolic link target in bytes.
pub const SYMLINK_MAX: usize = 4095;

/// Values of the `type` field of a directory entry.
pub mod kind {
    pub const FREE: u8 = 0;
    pub const REGULAR: u8 = 1;
    pub const DIRECTORY: u8 = 2;
    pub const SYMLINK: u8 = 3;
    pub const CHAR_DEVICE: u8 = 4;
    pub const BLOCK_DEVICE: u8 = 5;
    pub const FIFO: u8 = 6;
    pub const SOCKET: u8 = 7;
}

fn corrupt(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("MZFAT: {}", msg))
}

/// The superblock (the first 64 bytes of block 0).
///
/// | Offset | Size | Field          |
/// |--------|------|----------------|
/// | 0      | 8    | signature      |
/// | 8      | 4    | version        |
/// | 12     | 4    | block_size     |
/// | 16     | 4    | total_blocks   |
/// | 20     | 4    | fat_blocks     |
/// | 24     | 40   | reserved (0)   |
#[derive(Debug, Clone, Copy)]
pub struct Superblock {
    pub block_size: u32,
    pub total_blocks: u32,
    pub fat_blocks: u32,
}

impl Superblock {
    /// The number of FAT blocks needed to hold one 4-byte entry for each of
    /// `total_blocks` blocks.
    pub fn fat_blocks_for(total_blocks: u32, block_size: u32) -> u32 {
        (total_blocks as u64 * 4).div_ceil(block_size as u64) as u32
    }

    /// The first block of the data area.
    pub fn data_start(&self) -> u32 {
        1 + self.fat_blocks
    }

    /// Decode and validate the first 64 bytes of an image.
    pub fn decode(b: &[u8]) -> io::Result<Self> {
        if b.len() < 64 || b[0..8] != SIGNATURE {
            return Err(corrupt("bad signature, this is not an MZFAT file system"));
        }
        let version = u32_at(b, 8);
        if version != VERSION {
            return Err(corrupt(&format!("unsupported version {}", version)));
        }
        let sb = Self {
            block_size: u32_at(b, 12),
            total_blocks: u32_at(b, 16),
            fat_blocks: u32_at(b, 20),
        };
        if !sb.block_size.is_power_of_two()
            || !(MIN_BLOCK_SIZE..=MAX_BLOCK_SIZE).contains(&sb.block_size)
        {
            return Err(corrupt(&format!("invalid block size {}", sb.block_size)));
        }
        if sb.total_blocks > MAX_BLOCKS {
            return Err(corrupt("too many blocks"));
        }
        if sb.fat_blocks != Self::fat_blocks_for(sb.total_blocks, sb.block_size) {
            return Err(corrupt("fat_blocks does not match total_blocks"));
        }
        if sb.data_start() >= sb.total_blocks {
            return Err(corrupt("the volume has no data area"));
        }
        Ok(sb)
    }

    /// Encode into the first 64 bytes of `b`.
    pub fn encode(&self, b: &mut [u8]) {
        b[..64].fill(0);
        b[0..8].copy_from_slice(&SIGNATURE);
        put_u32(b, 8, VERSION);
        put_u32(b, 12, self.block_size);
        put_u32(b, 16, self.total_blocks);
        put_u32(b, 20, self.fat_blocks);
    }
}

/// A directory entry, which holds all the metadata of one file.
///
/// | Offset | Size | Field        |
/// |--------|------|--------------|
/// | 0      | 1    | type         |
/// | 1      | 1    | name_len     |
/// | 2      | 2    | mode         |
/// | 4      | 2    | uid          |
/// | 6      | 2    | gid          |
/// | 8      | 4    | first_block  |
/// | 12     | 4    | size         |
/// | 16     | 4    | atime        |
/// | 20     | 4    | mtime        |
/// | 24     | 4    | ctime        |
/// | 28     | 2    | major        |
/// | 30     | 2    | minor        |
/// | 32     | 32   | name         |
#[derive(Debug, Clone, Default)]
pub struct Entry {
    pub kind: u8,
    pub mode: u16,
    pub uid: u16,
    pub gid: u16,
    pub first_block: u32,
    pub size: u32,
    pub atime: u32,
    pub mtime: u32,
    pub ctime: u32,
    pub major: u16,
    pub minor: u16,
    pub name: Vec<u8>,
    // The fields below are not stored on disk. The driver fills them in
    // when it hands an entry to the REPL so that `stat` and `ls` can show
    // them.
    /// 1 for files, 2 + number of subdirectories for directories.
    pub nlinks: u32,
    /// The blocks of the file's chain.
    pub chain: Vec<u32>,
}

impl Entry {
    pub fn decode(b: &[u8]) -> Self {
        let len = (b[1] as usize).min(NAME_MAX);
        Self {
            kind: b[0],
            mode: u16_at(b, 2),
            uid: u16_at(b, 4),
            gid: u16_at(b, 6),
            first_block: u32_at(b, 8),
            size: u32_at(b, 12),
            atime: u32_at(b, 16),
            mtime: u32_at(b, 20),
            ctime: u32_at(b, 24),
            major: u16_at(b, 28),
            minor: u16_at(b, 30),
            name: b[32..32 + len].to_vec(),
            nlinks: 1,
            chain: Vec::new(),
        }
    }

    pub fn encode(&self) -> [u8; ENTRY_SIZE] {
        let mut b = [0u8; ENTRY_SIZE];
        let len = self.name.len().min(NAME_MAX);
        b[0] = self.kind;
        b[1] = len as u8;
        put_u16(&mut b, 2, self.mode);
        put_u16(&mut b, 4, self.uid);
        put_u16(&mut b, 6, self.gid);
        put_u32(&mut b, 8, self.first_block);
        put_u32(&mut b, 12, self.size);
        put_u32(&mut b, 16, self.atime);
        put_u32(&mut b, 20, self.mtime);
        put_u32(&mut b, 24, self.ctime);
        put_u16(&mut b, 28, self.major);
        put_u16(&mut b, 30, self.minor);
        b[32..32 + len].copy_from_slice(&self.name[..len]);
        b
    }

    pub fn is_free(&self) -> bool {
        self.kind == kind::FREE
    }

    pub fn is_dir(&self) -> bool {
        self.kind == kind::DIRECTORY
    }

    pub fn name_string(&self) -> String {
        String::from_utf8_lossy(&self.name).into_owned()
    }
}

/// The `type` code of a file type, or `None` for types MZFAT cannot store.
pub fn kind_of(ft: FileType) -> Option<u8> {
    Some(match ft {
        FileType::Regular => kind::REGULAR,
        FileType::Directory => kind::DIRECTORY,
        FileType::Symlink => kind::SYMLINK,
        FileType::CharacterDevice => kind::CHAR_DEVICE,
        FileType::BlockDevice => kind::BLOCK_DEVICE,
        FileType::Fifo => kind::FIFO,
        FileType::Socket => kind::SOCKET,
        FileType::Invalid => return None,
    })
}

/// The file type of a `type` code.
pub fn file_type_of(kind: u8) -> FileType {
    match kind {
        kind::REGULAR => FileType::Regular,
        kind::DIRECTORY => FileType::Directory,
        kind::SYMLINK => FileType::Symlink,
        kind::CHAR_DEVICE => FileType::CharacterDevice,
        kind::BLOCK_DEVICE => FileType::BlockDevice,
        kind::FIFO => FileType::Fifo,
        kind::SOCKET => FileType::Socket,
        _ => FileType::Invalid,
    }
}

fn clamp32(v: u64) -> u32 {
    v.min(u32::MAX as u64) as u32
}

impl InodeOperations for Entry {
    fn get_file_type(&self) -> FileType {
        file_type_of(self.kind)
    }

    fn set_file_type(&mut self, ft: FileType) {
        if let Some(k) = kind_of(ft) {
            self.kind = k;
        }
    }

    fn get_mode(&self) -> u16 {
        self.mode & 0o7777
    }

    fn set_mode(&mut self, mode: u16) {
        self.mode = mode & 0o7777;
    }

    fn get_atime(&self) -> u64 {
        self.atime as u64
    }

    fn set_atime(&mut self, atime: u64) {
        self.atime = clamp32(atime);
    }

    fn get_mtime(&self) -> u64 {
        self.mtime as u64
    }

    fn set_mtime(&mut self, mtime: u64) {
        self.mtime = clamp32(mtime);
    }

    fn get_ctime(&self) -> u64 {
        self.ctime as u64
    }

    fn set_ctime(&mut self, ctime: u64) {
        self.ctime = clamp32(ctime);
    }

    fn get_uid(&self) -> u32 {
        self.uid as u32
    }

    /// MZFAT owners are 16 bits; larger values are clamped to 65535.
    fn set_uid(&mut self, uid: u32) {
        self.uid = uid.min(u16::MAX as u32) as u16;
    }

    fn get_gid(&self) -> u32 {
        self.gid as u32
    }

    fn set_gid(&mut self, gid: u32) {
        self.gid = gid.min(u16::MAX as u32) as u16;
    }

    fn get_nlinks(&self) -> u32 {
        self.nlinks
    }

    /// MZFAT has no link counts; ignored.
    fn set_nlinks(&mut self, _nlinks: u32) {}

    fn get_size(&self) -> u64 {
        self.size as u64
    }

    /// The size is managed by the driver (see `truncate`); ignored.
    fn set_size(&mut self, _size: u64) {}

    fn get_blocks(&self) -> Vec<u64> {
        self.chain.iter().map(|&b| b as u64).collect()
    }

    /// The block chain is managed by the driver; ignored.
    fn set_blocks(&mut self, _blocks: &[u64]) {}

    fn get_node(&self) -> (u16, u16) {
        (self.major, self.minor)
    }

    fn set_node(&mut self, major: u16, minor: u16) {
        self.major = major;
        self.minor = minor;
    }
}
