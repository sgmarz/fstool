//! Ext2/3/4 On-Disk Constants
//!
//! © Stephen Marz
//! 19 December 2026

/// Byte offset of the primary superblock.
pub const SB_OFFSET: u64 = 1024;
/// Size of the superblock structure.
pub const SB_SIZE: usize = 1024;
/// Value of `s_magic`.
pub const EXT_MAGIC: u16 = 0xEF53;

// Superblock field offsets (relative to the start of the superblock).
pub const SB_INODES_COUNT: usize = 0x00;
pub const SB_BLOCKS_COUNT_LO: usize = 0x04;
pub const SB_R_BLOCKS_COUNT_LO: usize = 0x08;
pub const SB_FREE_BLOCKS_LO: usize = 0x0C;
pub const SB_FREE_INODES: usize = 0x10;
pub const SB_FIRST_DATA_BLOCK: usize = 0x14;
pub const SB_LOG_BLOCK_SIZE: usize = 0x18;
pub const SB_LOG_CLUSTER_SIZE: usize = 0x1C;
pub const SB_BLOCKS_PER_GROUP: usize = 0x20;
pub const SB_CLUSTERS_PER_GROUP: usize = 0x24;
pub const SB_INODES_PER_GROUP: usize = 0x28;
pub const SB_WTIME: usize = 0x30;
pub const SB_MAX_MNT_COUNT: usize = 0x36;
pub const SB_MAGIC: usize = 0x38;
pub const SB_STATE: usize = 0x3A;
pub const SB_ERRORS: usize = 0x3C;
pub const SB_LASTCHECK: usize = 0x40;
pub const SB_REV_LEVEL: usize = 0x4C;
pub const SB_FIRST_INO: usize = 0x54;
pub const SB_INODE_SIZE: usize = 0x58;
pub const SB_BLOCK_GROUP_NR: usize = 0x5A;
pub const SB_FEATURE_COMPAT: usize = 0x5C;
pub const SB_FEATURE_INCOMPAT: usize = 0x60;
pub const SB_FEATURE_RO_COMPAT: usize = 0x64;
pub const SB_UUID: usize = 0x68;
pub const SB_RESERVED_GDT_BLOCKS: usize = 0xCE;
pub const SB_JOURNAL_INUM: usize = 0xE0;
pub const SB_HASH_SEED: usize = 0xEC;
pub const SB_DEF_HASH_VERSION: usize = 0xFC;
pub const SB_JNL_BACKUP_TYPE: usize = 0xFD;
pub const SB_DESC_SIZE: usize = 0xFE;
pub const SB_DEFAULT_MOUNT_OPTS: usize = 0x100;
pub const SB_FIRST_META_BG: usize = 0x104;
pub const SB_MKFS_TIME: usize = 0x108;
pub const SB_JNL_BLOCKS: usize = 0x10C;
pub const SB_BLOCKS_COUNT_HI: usize = 0x150;
pub const SB_R_BLOCKS_COUNT_HI: usize = 0x154;
pub const SB_FREE_BLOCKS_HI: usize = 0x158;
pub const SB_MIN_EXTRA_ISIZE: usize = 0x15C;
pub const SB_WANT_EXTRA_ISIZE: usize = 0x15E;
pub const SB_FLAGS: usize = 0x160;
pub const SB_CHECKSUM_TYPE: usize = 0x175;
pub const SB_BACKUP_BGS: usize = 0x24C;
pub const SB_CHECKSUM_SEED: usize = 0x270;
pub const SB_CHECKSUM: usize = 0x3FC;

// Compatible features.
pub const COMPAT_HAS_JOURNAL: u32 = 0x0004;
pub const COMPAT_EXT_ATTR: u32 = 0x0008;
pub const COMPAT_DIR_INDEX: u32 = 0x0020;
pub const COMPAT_SPARSE_SUPER2: u32 = 0x0200;

// Read-only compatible features.
pub const RO_COMPAT_SPARSE_SUPER: u32 = 0x0001;
pub const RO_COMPAT_LARGE_FILE: u32 = 0x0002;
pub const RO_COMPAT_BTREE_DIR: u32 = 0x0004;
pub const RO_COMPAT_HUGE_FILE: u32 = 0x0008;
pub const RO_COMPAT_GDT_CSUM: u32 = 0x0010;
pub const RO_COMPAT_DIR_NLINK: u32 = 0x0020;
pub const RO_COMPAT_EXTRA_ISIZE: u32 = 0x0040;
pub const RO_COMPAT_HAS_SNAPSHOT: u32 = 0x0080;
pub const RO_COMPAT_QUOTA: u32 = 0x0100;
pub const RO_COMPAT_BIGALLOC: u32 = 0x0200;
pub const RO_COMPAT_METADATA_CSUM: u32 = 0x0400;
pub const RO_COMPAT_REPLICA: u32 = 0x0800;
pub const RO_COMPAT_READONLY: u32 = 0x1000;
pub const RO_COMPAT_PROJECT: u32 = 0x2000;
pub const RO_COMPAT_SHARED_BLOCKS: u32 = 0x4000;
pub const RO_COMPAT_VERITY: u32 = 0x8000;
pub const RO_COMPAT_ORPHAN_PRESENT: u32 = 0x10000;

// Incompatible features.
pub const INCOMPAT_COMPRESSION: u32 = 0x0001;
pub const INCOMPAT_FILETYPE: u32 = 0x0002;
pub const INCOMPAT_RECOVER: u32 = 0x0004;
pub const INCOMPAT_JOURNAL_DEV: u32 = 0x0008;
pub const INCOMPAT_META_BG: u32 = 0x0010;
pub const INCOMPAT_EXTENTS: u32 = 0x0040;
pub const INCOMPAT_64BIT: u32 = 0x0080;
pub const INCOMPAT_MMP: u32 = 0x0100;
pub const INCOMPAT_FLEX_BG: u32 = 0x0200;
pub const INCOMPAT_EA_INODE: u32 = 0x0400;
pub const INCOMPAT_DIRDATA: u32 = 0x1000;
pub const INCOMPAT_CSUM_SEED: u32 = 0x2000;
pub const INCOMPAT_LARGEDIR: u32 = 0x4000;
pub const INCOMPAT_INLINE_DATA: u32 = 0x8000;
pub const INCOMPAT_ENCRYPT: u32 = 0x10000;
pub const INCOMPAT_CASEFOLD: u32 = 0x20000;

/// Incompatible features this driver can read.
pub const INCOMPAT_READ_SUPPORTED: u32 = INCOMPAT_FILETYPE
    | INCOMPAT_RECOVER
    | INCOMPAT_META_BG
    | INCOMPAT_EXTENTS
    | INCOMPAT_64BIT
    | INCOMPAT_MMP
    | INCOMPAT_FLEX_BG
    | INCOMPAT_EA_INODE
    | INCOMPAT_DIRDATA
    | INCOMPAT_CSUM_SEED
    | INCOMPAT_LARGEDIR
    | INCOMPAT_INLINE_DATA
    | INCOMPAT_ENCRYPT
    | INCOMPAT_CASEFOLD;

/// Incompatible features this driver can write.
pub const INCOMPAT_WRITE_SUPPORTED: u32 = INCOMPAT_FILETYPE
    | INCOMPAT_META_BG
    | INCOMPAT_EXTENTS
    | INCOMPAT_64BIT
    | INCOMPAT_FLEX_BG
    | INCOMPAT_CSUM_SEED
    | INCOMPAT_LARGEDIR
    | INCOMPAT_INLINE_DATA;

/// Read-only compatible features this driver can write.
pub const RO_COMPAT_WRITE_SUPPORTED: u32 = RO_COMPAT_SPARSE_SUPER
    | RO_COMPAT_LARGE_FILE
    | RO_COMPAT_BTREE_DIR
    | RO_COMPAT_HUGE_FILE
    | RO_COMPAT_GDT_CSUM
    | RO_COMPAT_DIR_NLINK
    | RO_COMPAT_EXTRA_ISIZE
    | RO_COMPAT_METADATA_CSUM
    | RO_COMPAT_PROJECT;

// Group descriptor field offsets.
pub const BG_BLOCK_BITMAP_LO: usize = 0x00;
pub const BG_INODE_BITMAP_LO: usize = 0x04;
pub const BG_INODE_TABLE_LO: usize = 0x08;
pub const BG_FREE_BLOCKS_LO: usize = 0x0C;
pub const BG_FREE_INODES_LO: usize = 0x0E;
pub const BG_USED_DIRS_LO: usize = 0x10;
pub const BG_FLAGS: usize = 0x12;
pub const BG_BLOCK_BITMAP_CSUM_LO: usize = 0x18;
pub const BG_INODE_BITMAP_CSUM_LO: usize = 0x1A;
pub const BG_ITABLE_UNUSED_LO: usize = 0x1C;
pub const BG_CHECKSUM: usize = 0x1E;
pub const BG_BLOCK_BITMAP_HI: usize = 0x20;
pub const BG_INODE_BITMAP_HI: usize = 0x24;
pub const BG_INODE_TABLE_HI: usize = 0x28;
pub const BG_FREE_BLOCKS_HI: usize = 0x2C;
pub const BG_FREE_INODES_HI: usize = 0x2E;
pub const BG_USED_DIRS_HI: usize = 0x30;
pub const BG_ITABLE_UNUSED_HI: usize = 0x32;
pub const BG_BLOCK_BITMAP_CSUM_HI: usize = 0x38;
pub const BG_INODE_BITMAP_CSUM_HI: usize = 0x3A;

/// Group flag: inode bitmap and table are not initialized.
pub const BG_INODE_UNINIT: u16 = 0x0001;
/// Group flag: block bitmap is not initialized.
pub const BG_BLOCK_UNINIT: u16 = 0x0002;
/// Group flag: the inode table has been zeroed.
pub const BG_INODE_ZEROED: u16 = 0x0004;

// Inode field offsets.
pub const I_MODE: usize = 0x00;
pub const I_UID: usize = 0x02;
pub const I_SIZE_LO: usize = 0x04;
pub const I_ATIME: usize = 0x08;
pub const I_CTIME: usize = 0x0C;
pub const I_MTIME: usize = 0x10;
pub const I_DTIME: usize = 0x14;
pub const I_GID: usize = 0x18;
pub const I_LINKS: usize = 0x1A;
pub const I_BLOCKS_LO: usize = 0x1C;
pub const I_FLAGS: usize = 0x20;
pub const I_BLOCK: usize = 0x28;
pub const I_GENERATION: usize = 0x64;
pub const I_FILE_ACL_LO: usize = 0x68;
pub const I_SIZE_HIGH: usize = 0x6C;
pub const I_BLOCKS_HI: usize = 0x74;
pub const I_FILE_ACL_HI: usize = 0x76;
pub const I_UID_HI: usize = 0x78;
pub const I_GID_HI: usize = 0x7A;
pub const I_CHECKSUM_LO: usize = 0x7C;
pub const I_EXTRA_ISIZE: usize = 0x80;
pub const I_CHECKSUM_HI: usize = 0x82;
pub const I_CTIME_EXTRA: usize = 0x84;
pub const I_MTIME_EXTRA: usize = 0x88;
pub const I_ATIME_EXTRA: usize = 0x8C;
pub const I_CRTIME: usize = 0x90;
pub const I_CRTIME_EXTRA: usize = 0x94;
/// Size of the `i_block` array in bytes.
pub const I_BLOCK_LEN: usize = 60;
/// Size of a revision 0 inode.
pub const GOOD_OLD_INODE_SIZE: usize = 128;

// Inode flags.
pub const INDEX_FL: u32 = 0x0000_1000;
pub const HUGE_FILE_FL: u32 = 0x0004_0000;
pub const EXTENTS_FL: u32 = 0x0008_0000;
pub const INLINE_DATA_FL: u32 = 0x1000_0000;

// Reserved inode numbers.
pub const ROOT_INO: u64 = 2;
pub const JOURNAL_INO: u64 = 8;
pub const GOOD_OLD_FIRST_INO: u32 = 11;

/// Maximum link count of a file.
pub const LINK_MAX: u32 = 65000;

// Extent tree.
pub const EXT_MAGIC_EXTENT: u16 = 0xF30A;
/// Maximum length of an initialized extent.
pub const EXT_INIT_MAX_LEN: u64 = 32768;
/// Maximum length of an uninitialized extent.
pub const EXT_UNINIT_MAX_LEN: u64 = 32767;
/// Maximum depth of an extent tree accepted when reading.
pub const EXT_MAX_DEPTH: u16 = 5;

// Extended attribute blocks.
pub const XATTR_MAGIC: u32 = 0xEA02_0000;

// Directory entry file types.
pub const FT_UNKNOWN: u8 = 0;
pub const FT_REG: u8 = 1;
pub const FT_DIR: u8 = 2;
pub const FT_CHRDEV: u8 = 3;
pub const FT_BLKDEV: u8 = 4;
pub const FT_FIFO: u8 = 5;
pub const FT_SOCK: u8 = 6;
pub const FT_SYMLINK: u8 = 7;
/// File type of the metadata_csum directory block tail.
pub const FT_DIR_CSUM: u8 = 0xDE;
/// Size of the directory block checksum tail.
pub const DIR_TAIL_SIZE: usize = 12;

// Journal (jbd2) superblock.
pub const JBD2_MAGIC: u32 = 0xC03B_3998;
pub const JBD2_SUPERBLOCK_V2: u32 = 4;
