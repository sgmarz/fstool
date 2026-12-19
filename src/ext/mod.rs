//! Ext2/3/4 File System Driver
//!
//! A read/write driver for the Linux second, third, and fourth extended
//! file systems. All on-disk structures are kept as raw byte buffers and
//! all image I/O goes through [`Image`], so nothing reaches the image file
//! before [`FileSystem::sync`].
//!
//! Supported for reading: block sizes from 1 KiB to 64 KiB, revision 0 and
//! 1, 32/64-bit group descriptors, meta_bg, flex_bg, sparse_super(2),
//! block-mapped and extent-mapped files, inline data, linear and
//! htree-indexed directories. Writing is refused (the image is opened
//! read-only) for features the driver does not fully handle.
//!
//! © Stephen Marz
//! 19 December 2026
mod alloc;
mod blockmap;
mod consts;
mod csum;
mod dir;
mod extent;
mod file;
mod inode;
mod map;
mod mkfs;
mod namei;
mod superblock;

use crate::{
    fs::{
        AllocationData, DirEntry, FileSystem, FileType, FsDriver, FsStats, InodeOperations, NewAttr,
    },
    image::{Image, le},
};
use alloc::Bitmap;
use consts::*;
use csum::{crc16, crc32c};
pub use inode::Inode;
use map::FileMap;
use std::{
    collections::{BTreeSet, HashMap},
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    time::{SystemTime, UNIX_EPOCH},
};
use superblock::{Superblock, group_has_super};

/// The ext2/3/4 driver plug-in.
pub struct ExtDriver;

/// The driver instance registered with fstool.
pub static DRIVER: ExtDriver = ExtDriver;

/// Build an error of kind `InvalidData` describing image corruption.
fn corrupt(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

/// Seconds since the Unix epoch.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A small xorshift PRNG seeded from the clock, used for generations and
/// UUIDs.
struct Rng(u64);

impl Rng {
    fn new() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x1234_5678);
        let mut r = Self(nanos ^ 0x9E37_79B9_7F4A_7C15 ^ (std::process::id() as u64) << 32);
        r.next();
        r
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn fill(&mut self, buf: &mut [u8]) {
        for chunk in buf.chunks_mut(8) {
            let v = self.next().to_le_bytes();
            chunk.copy_from_slice(&v[..chunk.len()]);
        }
    }
}

/// An opened ext2/3/4 file system.
pub struct ExtFs {
    img: Image,
    sb: Superblock,
    sb_dirty: bool,
    /// The superblock features changed, so backups must be refreshed.
    features_changed: bool,
    /// All group descriptors, `desc_size` bytes each.
    gdt: Vec<u8>,
    gd_dirty: BTreeSet<u64>,
    block_bitmaps: HashMap<u64, Bitmap>,
    inode_bitmaps: HashMap<u64, Bitmap>,
    inodes: HashMap<u64, Inode>,
    maps: HashMap<u64, FileMap>,
    writable: bool,
    ro_reason: String,
    name: &'static str,
    rng: Rng,
    // Geometry
    bs: u64,
    blocks_count: u64,
    first_data_block: u64,
    blocks_per_group: u64,
    inodes_per_group: u64,
    inodes_count: u64,
    inode_size: usize,
    desc_size: usize,
    groups: u64,
    first_ino: u64,
    itable_blocks: u64,
    // Features
    metadata_csum: bool,
    gdt_csum: bool,
    csum_seed: u32,
    has_extents: bool,
    has_filetype: bool,
    dir_nlink: bool,
    huge_file: bool,
    is_64bit: bool,
}

impl FsDriver for ExtDriver {
    fn name(&self) -> &'static str {
        "ext"
    }

    fn description(&self) -> &'static str {
        "Linux ext2/ext3/ext4"
    }

    fn fs_types(&self) -> &'static [&'static str] {
        &["ext2", "ext3", "ext4"]
    }

    fn probe(&self, image: &mut File) -> io::Result<bool> {
        let len = image.seek(SeekFrom::End(0))?;
        if len < SB_OFFSET + SB_SIZE as u64 {
            return Ok(false);
        }
        let mut magic = [0u8; 2];
        image.seek(SeekFrom::Start(SB_OFFSET + SB_MAGIC as u64))?;
        image.read_exact(&mut magic)?;
        Ok(u16::from_le_bytes(magic) == EXT_MAGIC)
    }

    fn open(&self, image: File, writable: bool) -> io::Result<Box<dyn FileSystem>> {
        Ok(Box::new(ExtFs::open(image, writable)?))
    }

    fn mkfs(&self, fs_type: &str, image: &mut File, size: u64) -> io::Result<()> {
        mkfs::mkfs(fs_type, image, size)
    }
}

impl ExtFs {
    /// Open the file system in `file`. With `writable` false, nothing is
    /// ever written to the image.
    pub fn open(file: File, writable: bool) -> io::Result<Self> {
        let mut img = Image::new(file)?;
        if img.len() < SB_OFFSET + SB_SIZE as u64 {
            return Err(corrupt(
                "image is too small to hold an ext2/3/4 file system",
            ));
        }
        let sb = Superblock::new(img.read_vec(SB_OFFSET, SB_SIZE)?);
        if sb.magic() != EXT_MAGIC {
            return Err(corrupt(
                "not an ext2/3/4 file system (bad superblock magic)",
            ));
        }
        let incompat = sb.incompat();
        let unknown = incompat & !INCOMPAT_READ_SUPPORTED;
        if unknown != 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("ext: unsupported incompatible features 0x{:x}", unknown),
            ));
        }
        if incompat & INCOMPAT_COMPRESSION != 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "ext: compressed file systems are not supported",
            ));
        }
        if incompat & INCOMPAT_JOURNAL_DEV != 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "ext: this image is an external journal device, not a file system",
            ));
        }
        let log = sb.log_block_size();
        if log > 6 {
            return Err(corrupt(format!("ext: invalid block size (log {})", log)));
        }
        let bs = 1024u64 << log;
        let blocks_count = sb.blocks_count();
        let first_data_block = sb.first_data_block() as u64;
        let bpg = sb.blocks_per_group() as u64;
        let ipg = sb.inodes_per_group() as u64;
        let inode_size = sb.inode_size() as usize;
        let desc_size = sb.desc_size() as usize;
        // With bigalloc, the bitmaps track clusters, so a group can span more
        // blocks than there are bits in a block.
        let cluster_shift = if sb.has_ro_compat(RO_COMPAT_BIGALLOC) {
            sb.u32(SB_LOG_CLUSTER_SIZE).saturating_sub(log).min(16)
        } else {
            0
        };
        if bpg == 0 || bpg > (bs * 8) << cluster_shift {
            return Err(corrupt(format!("ext: invalid blocks per group ({})", bpg)));
        }
        if ipg == 0 || ipg > bs * 8 {
            return Err(corrupt(format!("ext: invalid inodes per group ({})", ipg)));
        }
        if inode_size < GOOD_OLD_INODE_SIZE
            || !inode_size.is_power_of_two()
            || inode_size as u64 > bs
        {
            return Err(corrupt(format!("ext: invalid inode size ({})", inode_size)));
        }
        if desc_size < 32 || !desc_size.is_power_of_two() || desc_size as u64 > bs {
            return Err(corrupt(format!(
                "ext: invalid group descriptor size ({})",
                desc_size
            )));
        }
        if blocks_count <= first_data_block || first_data_block > 1 {
            return Err(corrupt("ext: invalid block count or first data block"));
        }
        let groups = (blocks_count - first_data_block).div_ceil(bpg);
        let inodes_count = sb.inodes_count() as u64;
        if inodes_count > groups * ipg || inodes_count == 0 {
            return Err(corrupt("ext: inode count does not match the group layout"));
        }
        let first_ino = sb.first_ino() as u64;
        if first_ino < 3 || first_ino > inodes_count {
            return Err(corrupt(format!("ext: invalid first inode ({})", first_ino)));
        }
        let metadata_csum = sb.has_ro_compat(RO_COMPAT_METADATA_CSUM);
        let csum_seed = if sb.has_incompat(INCOMPAT_CSUM_SEED) {
            sb.u32(SB_CHECKSUM_SEED)
        } else {
            crc32c(!0, &sb.uuid())
        };
        let ro_compat = sb.ro_compat();
        let mut fs = ExtFs {
            img,
            sb_dirty: false,
            features_changed: false,
            gdt: Vec::new(),
            gd_dirty: BTreeSet::new(),
            block_bitmaps: HashMap::new(),
            inode_bitmaps: HashMap::new(),
            inodes: HashMap::new(),
            maps: HashMap::new(),
            writable,
            ro_reason: String::new(),
            name: "ext2",
            rng: Rng::new(),
            bs,
            blocks_count,
            first_data_block,
            blocks_per_group: bpg,
            inodes_per_group: ipg,
            inodes_count,
            inode_size,
            desc_size,
            groups,
            first_ino,
            itable_blocks: (ipg * inode_size as u64).div_ceil(bs),
            metadata_csum,
            gdt_csum: !metadata_csum && ro_compat & RO_COMPAT_GDT_CSUM != 0,
            csum_seed,
            has_extents: incompat & INCOMPAT_EXTENTS != 0,
            has_filetype: incompat & INCOMPAT_FILETYPE != 0,
            dir_nlink: ro_compat & RO_COMPAT_DIR_NLINK != 0,
            huge_file: ro_compat & RO_COMPAT_HUGE_FILE != 0,
            is_64bit: incompat & INCOMPAT_64BIT != 0,
            sb,
        };
        fs.name = fs.detect_name();
        fs.load_gdt()?;
        if writable {
            if let Some(reason) = fs.write_blocker() {
                fs.writable = false;
                fs.ro_reason = reason;
            }
        } else {
            fs.ro_reason = "the image was opened read-only".to_string();
        }
        Ok(fs)
    }

    /// The specific type name: ext4, ext3, or ext2.
    fn detect_name(&self) -> &'static str {
        let ext4_incompat = INCOMPAT_EXTENTS
            | INCOMPAT_FLEX_BG
            | INCOMPAT_64BIT
            | INCOMPAT_META_BG
            | INCOMPAT_INLINE_DATA
            | INCOMPAT_CSUM_SEED
            | INCOMPAT_LARGEDIR
            | INCOMPAT_MMP
            | INCOMPAT_EA_INODE
            | INCOMPAT_ENCRYPT
            | INCOMPAT_CASEFOLD;
        let ext4_ro = RO_COMPAT_METADATA_CSUM
            | RO_COMPAT_HUGE_FILE
            | RO_COMPAT_DIR_NLINK
            | RO_COMPAT_EXTRA_ISIZE
            | RO_COMPAT_GDT_CSUM
            | RO_COMPAT_BIGALLOC
            | RO_COMPAT_QUOTA
            | RO_COMPAT_PROJECT
            | RO_COMPAT_VERITY;
        if self.sb.incompat() & ext4_incompat != 0 || self.sb.ro_compat() & ext4_ro != 0 {
            "ext4"
        } else if self.sb.has_compat(COMPAT_HAS_JOURNAL) {
            "ext3"
        } else {
            "ext2"
        }
    }

    /// If the image uses something the driver cannot safely modify, the
    /// reason why.
    fn write_blocker(&self) -> Option<String> {
        let incompat = self.sb.incompat();
        let ro = self.sb.ro_compat();
        if incompat & INCOMPAT_RECOVER != 0 {
            return Some(
                "the journal needs recovery (mount it with Linux or run e2fsck first)".into(),
            );
        }
        let names: [(u32, &str); 7] = [
            (INCOMPAT_MMP, "mmp"),
            (INCOMPAT_EA_INODE, "ea_inode"),
            (INCOMPAT_DIRDATA, "dirdata"),
            (INCOMPAT_ENCRYPT, "encrypt"),
            (INCOMPAT_CASEFOLD, "casefold"),
            (INCOMPAT_COMPRESSION, "compression"),
            (INCOMPAT_JOURNAL_DEV, "journal_dev"),
        ];
        for (bit, name) in names {
            if incompat & bit != 0 {
                return Some(format!("the file system uses the '{}' feature", name));
            }
        }
        if incompat & !INCOMPAT_WRITE_SUPPORTED != 0 {
            return Some(format!(
                "unsupported incompatible features 0x{:x}",
                incompat & !INCOMPAT_WRITE_SUPPORTED
            ));
        }
        let ro_names: [(u32, &str); 8] = [
            (RO_COMPAT_BIGALLOC, "bigalloc"),
            (RO_COMPAT_QUOTA, "quota"),
            (RO_COMPAT_VERITY, "verity"),
            (RO_COMPAT_READONLY, "readonly"),
            (RO_COMPAT_HAS_SNAPSHOT, "snapshot"),
            (RO_COMPAT_REPLICA, "replica"),
            (RO_COMPAT_SHARED_BLOCKS, "shared_blocks"),
            (RO_COMPAT_ORPHAN_PRESENT, "orphan_present"),
        ];
        for (bit, name) in ro_names {
            if ro & bit != 0 {
                return Some(format!("the file system uses the '{}' feature", name));
            }
        }
        if ro & !RO_COMPAT_WRITE_SUPPORTED != 0 {
            return Some(format!(
                "unsupported read-only compatible features 0x{:x}",
                ro & !RO_COMPAT_WRITE_SUPPORTED
            ));
        }
        if self.sb.u32(SB_LOG_CLUSTER_SIZE) != self.sb.log_block_size() && self.sb.rev_level() > 0 {
            return Some("the cluster size differs from the block size".into());
        }
        if self.sb.u32(SB_CLUSTERS_PER_GROUP) != self.sb.blocks_per_group()
            && self.sb.rev_level() > 0
        {
            return Some("the cluster count per group differs from the block count".into());
        }
        if self.metadata_csum && self.sb.compute_csum() != self.sb.u32(SB_CHECKSUM) {
            return Some("the superblock checksum does not match".into());
        }
        if self.metadata_csum && self.sb.raw[SB_CHECKSUM_TYPE] != 1 {
            return Some("unknown metadata checksum type".into());
        }
        None
    }

    /// Fail with `PermissionDenied` when the file system is read-only.
    fn check_writable(&self) -> io::Result<()> {
        if self.writable {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("read-only file system: {}", self.ro_reason),
            ))
        }
    }

    // Group descriptors

    /// Block number of group descriptor block `i` (primary copy).
    fn gdt_block(&self, i: u64) -> u64 {
        let dpb = self.bs / self.desc_size as u64;
        // With 1 KiB blocks and first_data_block 0 (bigalloc), the
        // superblock is in block 1 and the descriptors start at block 2.
        let zero_adjust = (self.bs == 1024 && self.first_data_block == 0) as u64;
        if !self.sb.has_incompat(INCOMPAT_META_BG) || i < self.sb.u32(SB_FIRST_META_BG) as u64 {
            return self.first_data_block + 1 + zero_adjust + i;
        }
        let g = dpb * i;
        let has_super = group_has_super(&self.sb, g) as u64;
        let adjust = if i == 0 { zero_adjust } else { 0 };
        self.group_first_block(g) + has_super + adjust
    }

    fn load_gdt(&mut self) -> io::Result<()> {
        let dpb = self.bs / self.desc_size as u64;
        let nblocks = self.groups.div_ceil(dpb);
        let mut gdt = Vec::with_capacity((nblocks * self.bs) as usize);
        for i in 0..nblocks {
            let blk = self.gdt_block(i);
            if blk >= self.blocks_count {
                return Err(corrupt(format!(
                    "ext: group descriptor block {} is out of range",
                    blk
                )));
            }
            let data = self.img.read_vec(blk * self.bs, self.bs as usize)?;
            gdt.extend_from_slice(&data);
        }
        gdt.truncate(self.groups as usize * self.desc_size);
        self.gdt = gdt;
        for g in 0..self.groups {
            let bb = self.gd_block_bitmap(g);
            let ib = self.gd_inode_bitmap(g);
            let it = self.gd_inode_table(g);
            if bb >= self.blocks_count
                || ib >= self.blocks_count
                || it.saturating_add(self.itable_blocks) > self.blocks_count
            {
                return Err(corrupt(format!(
                    "ext: group {} has bitmaps or inode table outside the file system",
                    g
                )));
            }
        }
        Ok(())
    }

    fn gd(&self, g: u64) -> &[u8] {
        let off = g as usize * self.desc_size;
        &self.gdt[off..off + self.desc_size]
    }

    fn gd_mut(&mut self, g: u64) -> &mut [u8] {
        self.gd_dirty.insert(g);
        let off = g as usize * self.desc_size;
        &mut self.gdt[off..off + self.desc_size]
    }

    fn gd_u32_pair(&self, g: u64, lo: usize, hi: usize) -> u64 {
        let d = self.gd(g);
        let v = le::u32_at(d, lo) as u64;
        if self.desc_size >= 64 {
            v | (le::u32_at(d, hi) as u64) << 32
        } else {
            v
        }
    }

    fn gd_u16_pair(&self, g: u64, lo: usize, hi: usize) -> u64 {
        let d = self.gd(g);
        let v = le::u16_at(d, lo) as u64;
        if self.desc_size >= 64 {
            v | (le::u16_at(d, hi) as u64) << 16
        } else {
            v
        }
    }

    fn set_gd_u16_pair(&mut self, g: u64, lo: usize, hi: usize, v: u64) {
        let big = self.desc_size >= 64;
        let d = self.gd_mut(g);
        le::put_u16(d, lo, v as u16);
        if big {
            le::put_u16(d, hi, (v >> 16) as u16);
        }
    }

    fn gd_block_bitmap(&self, g: u64) -> u64 {
        self.gd_u32_pair(g, BG_BLOCK_BITMAP_LO, BG_BLOCK_BITMAP_HI)
    }

    fn gd_inode_bitmap(&self, g: u64) -> u64 {
        self.gd_u32_pair(g, BG_INODE_BITMAP_LO, BG_INODE_BITMAP_HI)
    }

    fn gd_inode_table(&self, g: u64) -> u64 {
        self.gd_u32_pair(g, BG_INODE_TABLE_LO, BG_INODE_TABLE_HI)
    }

    fn gd_free_blocks(&self, g: u64) -> u64 {
        self.gd_u16_pair(g, BG_FREE_BLOCKS_LO, BG_FREE_BLOCKS_HI)
    }

    fn set_gd_free_blocks(&mut self, g: u64, v: u64) {
        self.set_gd_u16_pair(g, BG_FREE_BLOCKS_LO, BG_FREE_BLOCKS_HI, v);
    }

    fn gd_free_inodes(&self, g: u64) -> u64 {
        self.gd_u16_pair(g, BG_FREE_INODES_LO, BG_FREE_INODES_HI)
    }

    fn set_gd_free_inodes(&mut self, g: u64, v: u64) {
        self.set_gd_u16_pair(g, BG_FREE_INODES_LO, BG_FREE_INODES_HI, v);
    }

    fn gd_used_dirs(&self, g: u64) -> u64 {
        self.gd_u16_pair(g, BG_USED_DIRS_LO, BG_USED_DIRS_HI)
    }

    fn set_gd_used_dirs(&mut self, g: u64, v: u64) {
        self.set_gd_u16_pair(g, BG_USED_DIRS_LO, BG_USED_DIRS_HI, v);
    }

    fn gd_itable_unused(&self, g: u64) -> u64 {
        self.gd_u16_pair(g, BG_ITABLE_UNUSED_LO, BG_ITABLE_UNUSED_HI)
    }

    fn set_gd_itable_unused(&mut self, g: u64, v: u64) {
        self.set_gd_u16_pair(g, BG_ITABLE_UNUSED_LO, BG_ITABLE_UNUSED_HI, v);
    }

    fn gd_flags(&self, g: u64) -> u16 {
        le::u16_at(self.gd(g), BG_FLAGS)
    }

    fn set_gd_flags(&mut self, g: u64, f: u16) {
        le::put_u16(self.gd_mut(g), BG_FLAGS, f);
    }

    /// Whether the group descriptors carry uninit flags and checksums.
    fn has_group_csum(&self) -> bool {
        self.metadata_csum || self.gdt_csum
    }

    /// Compute the checksum of group descriptor `g`.
    fn gd_csum(&self, g: u64) -> u16 {
        let mut d = self.gd(g).to_vec();
        le::put_u16(&mut d, BG_CHECKSUM, 0);
        let gle = (g as u32).to_le_bytes();
        if self.metadata_csum {
            let c = crc32c(self.csum_seed, &gle);
            (crc32c(c, &d) & 0xFFFF) as u16
        } else {
            let c = crc16(!0, &self.sb.uuid());
            let c = crc16(c, &gle);
            let c = crc16(c, &d[..BG_CHECKSUM]);
            if d.len() > BG_CHECKSUM + 2 {
                crc16(c, &d[BG_CHECKSUM + 2..])
            } else {
                c
            }
        }
    }

    /// First block of group `g`.
    fn group_first_block(&self, g: u64) -> u64 {
        self.first_data_block + g * self.blocks_per_group
    }

    /// Number of blocks in group `g`.
    fn group_len(&self, g: u64) -> u64 {
        let start = self.group_first_block(g);
        u64::min(
            self.blocks_per_group,
            self.blocks_count.saturating_sub(start),
        )
    }

    // Inodes

    fn check_ino(&self, ino: u64) -> io::Result<()> {
        if ino == 0 || ino > self.inodes_count {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("inode {} is out of range (1..={})", ino, self.inodes_count),
            ))
        } else {
            Ok(())
        }
    }

    /// Byte offset of inode `ino` in the image.
    fn inode_offset(&self, ino: u64) -> u64 {
        let g = (ino - 1) / self.inodes_per_group;
        let idx = (ino - 1) % self.inodes_per_group;
        self.gd_inode_table(g) * self.bs + idx * self.inode_size as u64
    }

    /// Load `ino` into the cache.
    fn load_inode(&mut self, ino: u64) -> io::Result<()> {
        self.check_ino(ino)?;
        if self.inodes.contains_key(&ino) {
            return Ok(());
        }
        let g = (ino - 1) / self.inodes_per_group;
        let idx = (ino - 1) % self.inodes_per_group;
        let uninit = self.has_group_csum()
            && (self.gd_flags(g) & BG_INODE_UNINIT != 0
                || idx
                    >= self
                        .inodes_per_group
                        .saturating_sub(self.gd_itable_unused(g)));
        let raw = if uninit {
            vec![0u8; self.inode_size]
        } else {
            self.img.read_vec(self.inode_offset(ino), self.inode_size)?
        };
        self.inodes.insert(ino, Inode::new(raw, self.huge_file));
        Ok(())
    }

    /// The cached inode `ino`.
    fn inode(&mut self, ino: u64) -> io::Result<&Inode> {
        self.load_inode(ino)?;
        self.inodes
            .get(&ino)
            .ok_or_else(|| corrupt("inode cache miss"))
    }

    /// The cached inode `ino`, for modification (marked dirty).
    fn inode_mut(&mut self, ino: u64) -> io::Result<&mut Inode> {
        self.load_inode(ino)?;
        let i = self
            .inodes
            .get_mut(&ino)
            .ok_or_else(|| corrupt("inode cache miss"))?;
        i.dirty = true;
        Ok(i)
    }

    /// Compute the checksum of an inode.
    fn inode_csum(&self, ino: u64, raw: &[u8]) -> u32 {
        let mut r = raw.to_vec();
        let has_hi = r.len() > GOOD_OLD_INODE_SIZE
            && le::u16_at(&r, I_EXTRA_ISIZE) as usize >= I_CHECKSUM_HI + 2 - GOOD_OLD_INODE_SIZE;
        le::put_u16(&mut r, I_CHECKSUM_LO, 0);
        if has_hi {
            le::put_u16(&mut r, I_CHECKSUM_HI, 0);
        }
        let c = crc32c(self.csum_seed, &(ino as u32).to_le_bytes());
        let c = crc32c(c, &r[I_GENERATION..I_GENERATION + 4]);
        let c = crc32c(c, &r);
        if has_hi { c } else { c & 0xFFFF }
    }

    /// Store the checksum of an inode into its raw bytes.
    fn set_inode_csum(&self, ino: u64, raw: &mut [u8]) {
        let c = self.inode_csum(ino, raw);
        le::put_u16(raw, I_CHECKSUM_LO, c as u16);
        if raw.len() > GOOD_OLD_INODE_SIZE
            && le::u16_at(raw, I_EXTRA_ISIZE) as usize >= I_CHECKSUM_HI + 2 - GOOD_OLD_INODE_SIZE
        {
            le::put_u16(raw, I_CHECKSUM_HI, (c >> 16) as u16);
        }
    }

    /// The checksum stored at the end of metadata blocks owned by an inode
    /// (directory leaves, extent blocks): crc32c(seed, ino, gen, data).
    fn inode_block_csum(&mut self, ino: u64, data: &[u8]) -> io::Result<u32> {
        let generation = self.inode(ino)?.generation();
        let c = crc32c(self.csum_seed, &(ino as u32).to_le_bytes());
        let c = crc32c(c, &generation.to_le_bytes());
        Ok(crc32c(c, data))
    }

    // Superblock counters

    fn add_free_blocks(&mut self, delta: i64) {
        let v = (self.sb.free_blocks() as i64 + delta).max(0) as u64;
        self.sb.set_free_blocks(v);
        self.sb_dirty = true;
    }

    fn add_free_inodes(&mut self, delta: i64) {
        let v = (self.sb.free_inodes() as i64 + delta).max(0) as u32;
        self.sb.set_free_inodes(v);
        self.sb_dirty = true;
    }

    /// Write every dirty structure to the image and flush it.
    fn sync_all(&mut self) -> io::Result<()> {
        if !self.writable {
            return Ok(());
        }
        // Inodes
        let mut dirty: Vec<u64> = self
            .inodes
            .iter()
            .filter(|(_, i)| i.dirty)
            .map(|(n, _)| *n)
            .collect();
        dirty.sort_unstable();
        for ino in dirty {
            let mut raw = match self.inodes.get(&ino) {
                Some(i) => i.raw.clone(),
                None => continue,
            };
            if self.metadata_csum {
                self.set_inode_csum(ino, &mut raw);
            }
            let off = self.inode_offset(ino);
            self.img.write_at(off, &raw)?;
            if let Some(i) = self.inodes.get_mut(&ino) {
                i.raw = raw;
                i.dirty = false;
            }
        }
        // Bitmaps
        let mut bgs: Vec<u64> = self
            .block_bitmaps
            .iter()
            .filter(|(_, b)| b.dirty)
            .map(|(g, _)| *g)
            .collect();
        bgs.sort_unstable();
        for g in bgs {
            let data = match self.block_bitmaps.get_mut(&g) {
                Some(b) => {
                    b.dirty = false;
                    b.data.clone()
                }
                None => continue,
            };
            let blk = self.gd_block_bitmap(g);
            self.img.write_at(blk * self.bs, &data)?;
            if self.metadata_csum {
                let c = crc32c(
                    self.csum_seed,
                    &data[..(self.blocks_per_group / 8) as usize],
                );
                let big = self.desc_size >= BG_BLOCK_BITMAP_CSUM_HI + 2;
                let d = self.gd_mut(g);
                le::put_u16(d, BG_BLOCK_BITMAP_CSUM_LO, c as u16);
                if big {
                    le::put_u16(d, BG_BLOCK_BITMAP_CSUM_HI, (c >> 16) as u16);
                }
            }
        }
        let mut igs: Vec<u64> = self
            .inode_bitmaps
            .iter()
            .filter(|(_, b)| b.dirty)
            .map(|(g, _)| *g)
            .collect();
        igs.sort_unstable();
        for g in igs {
            let data = match self.inode_bitmaps.get_mut(&g) {
                Some(b) => {
                    b.dirty = false;
                    b.data.clone()
                }
                None => continue,
            };
            let blk = self.gd_inode_bitmap(g);
            self.img.write_at(blk * self.bs, &data)?;
            if self.metadata_csum {
                let c = crc32c(
                    self.csum_seed,
                    &data[..(self.inodes_per_group / 8) as usize],
                );
                let big = self.desc_size >= BG_INODE_BITMAP_CSUM_HI + 2;
                let d = self.gd_mut(g);
                le::put_u16(d, BG_INODE_BITMAP_CSUM_LO, c as u16);
                if big {
                    le::put_u16(d, BG_INODE_BITMAP_CSUM_HI, (c >> 16) as u16);
                }
            }
        }
        // Group descriptors
        let dirty_groups = std::mem::take(&mut self.gd_dirty);
        let dpb = self.bs / self.desc_size as u64;
        for g in dirty_groups {
            if self.has_group_csum() {
                let c = self.gd_csum(g);
                let off = g as usize * self.desc_size;
                le::put_u16(&mut self.gdt[off..], BG_CHECKSUM, c);
            }
            let blk = self.gdt_block(g / dpb);
            let off = blk * self.bs + (g % dpb) * self.desc_size as u64;
            let d = self.gd(g).to_vec();
            self.img.write_at(off, &d)?;
        }
        // Superblock
        if self.sb_dirty {
            self.sb.set_u32(SB_WTIME, now() as u32);
            if self.metadata_csum {
                self.sb.update_csum();
            }
            let raw = self.sb.raw.clone();
            self.img.write_at(SB_OFFSET, &raw)?;
            if self.features_changed {
                self.write_backup_superblocks()?;
                self.features_changed = false;
            }
            self.sb_dirty = false;
        }
        self.img.flush()
    }

    /// Refresh the backup superblocks (after a feature flag changed).
    fn write_backup_superblocks(&mut self) -> io::Result<()> {
        for g in 1..self.groups {
            if !group_has_super(&self.sb, g) {
                continue;
            }
            let mut copy = self.sb.clone();
            copy.set_u16(SB_BLOCK_GROUP_NR, g as u16);
            if self.metadata_csum {
                copy.update_csum();
            }
            let off = self.group_first_block(g) * self.bs;
            self.img.write_at(off, &copy.raw)?;
        }
        Ok(())
    }

    /// Generate a new inode generation number.
    fn new_generation(&mut self) -> u32 {
        self.rng.next() as u32
    }
}

impl FileSystem for ExtFs {
    fn name(&self) -> &str {
        self.name
    }

    fn is_writable(&self) -> bool {
        self.writable
    }

    fn root_inode(&self) -> u64 {
        ROOT_INO
    }

    fn stats(&mut self) -> io::Result<FsStats> {
        let free_blocks = u64::min(self.sb.free_blocks(), self.blocks_count);
        let free_inodes = u64::min(self.sb.free_inodes() as u64, self.inodes_count);
        Ok(FsStats {
            block_size: self.bs,
            blocks: AllocationData::new(self.blocks_count - free_blocks, free_blocks),
            inodes: AllocationData::new(self.inodes_count - free_inodes, free_inodes),
        })
    }

    fn block_size(&self) -> u64 {
        self.bs
    }

    fn read_block(&mut self, block: u64, buf: &mut [u8]) -> io::Result<()> {
        if block >= self.blocks_count {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("block {} is beyond the end of the file system", block),
            ));
        }
        let n = usize::min(buf.len(), self.bs as usize);
        self.img.read_at(block * self.bs, &mut buf[..n])
    }

    fn get_inode(&mut self, ino: u64) -> io::Result<&dyn InodeOperations> {
        Ok(self.inode(ino)? as &dyn InodeOperations)
    }

    fn get_inode_mut(&mut self, ino: u64) -> io::Result<&mut dyn InodeOperations> {
        self.check_writable()?;
        self.load_inode(ino)?;
        let i = self
            .inodes
            .get_mut(&ino)
            .ok_or_else(|| corrupt("inode cache miss"))?;
        Ok(i as &mut dyn InodeOperations)
    }

    fn read_dir(&mut self, dir: u64) -> io::Result<Vec<DirEntry>> {
        let entries = self.dir_entries(dir)?;
        let mut out = Vec::with_capacity(entries.len());
        for e in entries {
            if e.name == b"." || e.name == b".." {
                continue;
            }
            let ftype = self.entry_ftype(e.ino, e.ftype);
            out.push(DirEntry {
                name: String::from_utf8_lossy(&e.name).into_owned(),
                ino: e.ino,
                ftype,
            });
        }
        Ok(out)
    }

    fn lookup(&mut self, dir: u64, name: &str) -> io::Result<u64> {
        self.dir_lookup(dir, name.as_bytes())?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("{}: No such file or directory.", name),
            )
        })
    }

    fn create(&mut self, dir: u64, name: &str, ftype: FileType, attr: &NewAttr) -> io::Result<u64> {
        self.do_create(dir, name, ftype, attr)
    }

    fn link(&mut self, dir: u64, name: &str, ino: u64) -> io::Result<()> {
        self.do_link(dir, name, ino)
    }

    fn unlink(&mut self, dir: u64, name: &str) -> io::Result<()> {
        self.do_unlink(dir, name)
    }

    fn rename(
        &mut self,
        src_dir: u64,
        src_name: &str,
        dst_dir: u64,
        dst_name: &str,
    ) -> io::Result<()> {
        self.do_rename(src_dir, src_name, dst_dir, dst_name)
    }

    fn read_file(&mut self, ino: u64, offset: u64, buf: &mut [u8]) -> io::Result<u64> {
        self.do_read_file(ino, offset, buf)
    }

    fn write_file(&mut self, ino: u64, offset: u64, buf: &[u8]) -> io::Result<u64> {
        self.do_write_file(ino, offset, buf)
    }

    fn truncate(&mut self, ino: u64, size: u64) -> io::Result<u64> {
        self.do_truncate(ino, size)
    }

    fn read_symlink(&mut self, ino: u64) -> io::Result<String> {
        self.do_read_symlink(ino)
    }

    fn write_symlink(&mut self, ino: u64, target: &str) -> io::Result<u64> {
        self.do_write_symlink(ino, target)
    }

    fn sync(&mut self) -> io::Result<()> {
        self.sync_all()
    }
}
