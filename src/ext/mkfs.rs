//! Ext2/3/4 File System Creation
//!
//! Writes the static metadata (superblock, group descriptors, bitmaps) of
//! a new file system and then uses the driver itself to create the root
//! directory, `lost+found`, and (for ext3/ext4) the journal.
//!
//! © Stephen Marz
//! 19 December 2026
use super::{
    ExtFs, Rng,
    consts::*,
    map::{FileMap, Run},
    now,
    superblock::{Superblock, group_has_super},
};
use crate::{
    filetype::FileType,
    fs::NewAttr,
    image::{Image, le},
};
use std::{fs::File, io};

/// Journal size in blocks for a file system of `blocks` blocks, as
/// e2fsprogs' `ext2fs_default_journal_size` picks it.
fn default_journal_blocks(blocks: u64) -> Option<u64> {
    let j = match blocks {
        b if b < 2048 => return None,
        b if b < 32768 => 1024,
        b if b < 256 * 1024 => 4096,
        b if b < 512 * 1024 => 8192,
        b if b < 4096 * 1024 => 16384,
        b if b < 8192 * 1024 => 32768,
        b if b < 16384 * 1024 => 65536,
        b if b < 32768 * 1024 => 131072,
        _ => 262144,
    };
    Some(j)
}

fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.into())
}

/// Create an ext2, ext3, or ext4 file system spanning `size` bytes.
pub fn mkfs(fs_type: &str, file: &mut File, size: u64) -> io::Result<()> {
    let (journal, ext4) = match fs_type {
        "ext2" => (false, false),
        "ext3" => (true, false),
        "ext4" => (true, true),
        _ => {
            return Err(invalid(format!(
                "ext: unknown file system type '{}'",
                fs_type
            )));
        }
    };
    let bs: u64 = if size < 256 << 20 { 1024 } else { 4096 };
    let fdb: u64 = if bs == 1024 { 1 } else { 0 };
    let bpg = bs * 8;
    let inode_size: u64 = 256;
    let desc_size: u64 = if ext4 { 64 } else { 32 };
    let mut blocks = size / bs;
    if blocks < 64 + fdb {
        return Err(invalid(format!(
            "ext: {} bytes is too small for a file system",
            size
        )));
    }
    if !ext4 && blocks > u32::MAX as u64 {
        blocks = u32::MAX as u64;
    }
    if blocks > (1u64 << 48) {
        return Err(invalid("ext: the file system would be too large"));
    }
    let ratio: u64 = if size < 512 << 20 { 8192 } else { 16384 };
    let ipb = bs / inode_size;
    let align = u64::max(8, ipb);
    let mut groups = (blocks - fdb).div_ceil(bpg);
    let mut ipg;
    loop {
        let total_inodes = u64::max(size / ratio, 16);
        ipg = total_inodes.div_ceil(groups).div_ceil(align) * align;
        ipg = ipg.clamp(align.max(16), bpg.min(65536 - align));
        let itable = ipg * inode_size / bs;
        let gdt_blocks = (groups * desc_size).div_ceil(bs);
        let last = groups - 1;
        let last_len = blocks - fdb - last * bpg;
        let sb_part = if group_has_super_raw(last) {
            1 + gdt_blocks
        } else {
            0
        };
        let overhead = sb_part + 2 + itable;
        if last_len < overhead + 50 {
            if groups == 1 {
                return Err(invalid(format!(
                    "ext: {} bytes is too small for a file system",
                    size
                )));
            }
            blocks = fdb + last * bpg;
            groups -= 1;
            continue;
        }
        break;
    }
    if groups * ipg > u32::MAX as u64 {
        ipg = (u32::MAX as u64 / groups) / align * align;
    }
    let itable_blocks = ipg * inode_size / bs;
    let gdt_blocks = (groups * desc_size).div_ceil(bs);
    let inodes = groups * ipg;
    let mut rng = Rng::new();
    let t = now();

    // Superblock
    let mut sb = Superblock::new(vec![0u8; SB_SIZE]);
    sb.set_u32(SB_INODES_COUNT, inodes as u32);
    sb.set_u32(SB_BLOCKS_COUNT_LO, blocks as u32);
    sb.set_u32(SB_BLOCKS_COUNT_HI, (blocks >> 32) as u32);
    let reserved = blocks / 20;
    sb.set_u32(SB_R_BLOCKS_COUNT_LO, reserved as u32);
    sb.set_u32(SB_R_BLOCKS_COUNT_HI, (reserved >> 32) as u32);
    sb.set_u32(SB_FIRST_DATA_BLOCK, fdb as u32);
    let log = bs.trailing_zeros() - 10;
    sb.set_u32(SB_LOG_BLOCK_SIZE, log);
    sb.set_u32(SB_LOG_CLUSTER_SIZE, log);
    sb.set_u32(SB_BLOCKS_PER_GROUP, bpg as u32);
    sb.set_u32(SB_CLUSTERS_PER_GROUP, bpg as u32);
    sb.set_u32(SB_INODES_PER_GROUP, ipg as u32);
    sb.set_u32(SB_WTIME, t as u32);
    sb.set_u16(SB_MAX_MNT_COUNT, 0xFFFF);
    sb.set_u16(SB_MAGIC, EXT_MAGIC);
    sb.set_u16(SB_STATE, 1);
    sb.set_u16(SB_ERRORS, 1);
    sb.set_u32(SB_LASTCHECK, t as u32);
    sb.set_u32(SB_REV_LEVEL, 1);
    sb.set_u32(SB_FIRST_INO, GOOD_OLD_FIRST_INO);
    sb.set_u16(SB_INODE_SIZE, inode_size as u16);
    let mut compat = COMPAT_EXT_ATTR | COMPAT_DIR_INDEX;
    let mut incompat = INCOMPAT_FILETYPE;
    let mut ro = RO_COMPAT_SPARSE_SUPER | RO_COMPAT_LARGE_FILE;
    let jblocks = if journal {
        default_journal_blocks(blocks)
    } else {
        None
    };
    if jblocks.is_some() {
        compat |= COMPAT_HAS_JOURNAL;
    }
    if ext4 {
        incompat |= INCOMPAT_EXTENTS | INCOMPAT_64BIT;
        ro |= RO_COMPAT_HUGE_FILE
            | RO_COMPAT_DIR_NLINK
            | RO_COMPAT_EXTRA_ISIZE
            | RO_COMPAT_METADATA_CSUM;
    }
    sb.set_u32(SB_FEATURE_COMPAT, compat);
    sb.set_u32(SB_FEATURE_INCOMPAT, incompat);
    sb.set_u32(SB_FEATURE_RO_COMPAT, ro);
    let mut uuid = [0u8; 16];
    rng.fill(&mut uuid);
    uuid[6] = (uuid[6] & 0x0F) | 0x40;
    uuid[8] = (uuid[8] & 0x3F) | 0x80;
    sb.raw[SB_UUID..SB_UUID + 16].copy_from_slice(&uuid);
    let mut seed = [0u8; 16];
    rng.fill(&mut seed);
    sb.raw[SB_HASH_SEED..SB_HASH_SEED + 16].copy_from_slice(&seed);
    sb.raw[SB_DEF_HASH_VERSION] = 1;
    if ext4 {
        sb.set_u16(SB_DESC_SIZE, desc_size as u16);
        sb.raw[SB_CHECKSUM_TYPE] = 1;
    }
    sb.set_u32(SB_DEFAULT_MOUNT_OPTS, 0x000C);
    sb.set_u32(SB_MKFS_TIME, t as u32);
    sb.set_u16(SB_MIN_EXTRA_ISIZE, 32);
    sb.set_u16(SB_WANT_EXTRA_ISIZE, 32);
    sb.set_u32(SB_FLAGS, 0x0001);

    // Groups
    let mut gdt = vec![0u8; (gdt_blocks * bs) as usize];
    let mut img = Image::new(file.try_clone()?)?;
    let mut free_blocks_total = 0u64;
    let mut free_inodes_total = 0u64;
    for g in 0..groups {
        let start = fdb + g * bpg;
        let len = u64::min(bpg, blocks - start);
        let mut pos = start;
        if group_has_super_raw(g) {
            pos += 1 + gdt_blocks;
        }
        let bb = pos;
        let ib = pos + 1;
        let it = pos + 2;
        let used = it + itable_blocks - start;
        if used >= len {
            return Err(invalid("ext: block group layout does not fit"));
        }
        let mut bmap = vec![0u8; bs as usize];
        for bit in (0..used).chain(len..bs * 8) {
            bmap[(bit / 8) as usize] |= 1 << (bit % 8);
        }
        let mut imap = vec![0u8; bs as usize];
        let reserved_inodes = if g == 0 {
            (GOOD_OLD_FIRST_INO - 1) as u64
        } else {
            0
        };
        for bit in (0..reserved_inodes).chain(ipg..bs * 8) {
            imap[(bit / 8) as usize] |= 1 << (bit % 8);
        }
        img.write_at(bb * bs, &bmap)?;
        img.write_at(ib * bs, &imap)?;
        let d = &mut gdt[(g * desc_size) as usize..((g + 1) * desc_size) as usize];
        le::put_u32(d, BG_BLOCK_BITMAP_LO, bb as u32);
        le::put_u32(d, BG_INODE_BITMAP_LO, ib as u32);
        le::put_u32(d, BG_INODE_TABLE_LO, it as u32);
        let fb = len - used;
        let fi = ipg - reserved_inodes;
        le::put_u16(d, BG_FREE_BLOCKS_LO, fb as u16);
        le::put_u16(d, BG_FREE_INODES_LO, fi as u16);
        if ext4 {
            le::put_u32(d, BG_BLOCK_BITMAP_HI, (bb >> 32) as u32);
            le::put_u32(d, BG_INODE_BITMAP_HI, (ib >> 32) as u32);
            le::put_u32(d, BG_INODE_TABLE_HI, (it >> 32) as u32);
            le::put_u16(d, BG_FREE_BLOCKS_HI, (fb >> 16) as u16);
            le::put_u16(d, BG_FREE_INODES_HI, (fi >> 16) as u16);
            let mut flags = BG_INODE_ZEROED;
            let unused = ipg - reserved_inodes;
            if g > 0 {
                flags |= BG_INODE_UNINIT;
            }
            le::put_u16(d, BG_FLAGS, flags);
            le::put_u16(d, BG_ITABLE_UNUSED_LO, unused as u16);
            le::put_u16(d, BG_ITABLE_UNUSED_HI, (unused >> 16) as u16);
        }
        free_blocks_total += fb;
        free_inodes_total += fi;
    }
    sb.set_free_blocks(free_blocks_total);
    sb.set_free_inodes(free_inodes_total as u32);
    if ext4 {
        sb.update_csum();
    }
    img.write_at(SB_OFFSET, &sb.raw)?;
    img.write_at((fdb + 1) * bs, &gdt)?;
    img.flush()?;
    drop(img);

    // Now let the driver finish the job.
    let mut fs = ExtFs::open(file.try_clone()?, true)?;
    if !fs.writable {
        return Err(io::Error::other(format!(
            "ext: mkfs produced an unwritable file system: {}",
            fs.ro_reason
        )));
    }
    for g in 0..groups {
        fs.load_block_bitmap(g)?;
        fs.load_inode_bitmap(g)?;
        if let Some(b) = fs.block_bitmaps.get_mut(&g) {
            b.dirty = true;
        }
        if let Some(b) = fs.inode_bitmaps.get_mut(&g) {
            b.dirty = true;
        }
        fs.gd_dirty.insert(g);
    }
    fs.sb_dirty = true;
    let root_attr = NewAttr {
        mode: 0o755,
        uid: 0,
        gid: 0,
        time: t,
        rdev: (0, 0),
    };
    // Root directory (inode 2 is already marked in the bitmap).
    fs.inodes.insert(
        ROOT_INO,
        super::Inode::new(vec![0u8; inode_size as usize], fs.huge_file),
    );
    fs.init_inode(ROOT_INO, FileType::Directory, &root_attr)?;
    fs.init_dir_block(ROOT_INO, ROOT_INO)?;
    let dirs = fs.gd_used_dirs(0) + 1;
    fs.set_gd_used_dirs(0, dirs);
    // lost+found
    let lpf = GOOD_OLD_FIRST_INO as u64;
    fs.claim_inode(lpf, true)?;
    let lpf_attr = NewAttr {
        mode: 0o700,
        ..root_attr
    };
    fs.init_inode(lpf, FileType::Directory, &lpf_attr)?;
    fs.init_dir_block(lpf, ROOT_INO)?;
    fs.dir_add(ROOT_INO, b"lost+found", lpf, FT_DIR)?;
    let links = fs.inode(ROOT_INO)?.links() + 1;
    fs.inode_mut(ROOT_INO)?.put_u16(I_LINKS, links);
    while fs.inode(lpf)?.size() < 16384 && fs.inode(lpf)?.size() / bs < 12 {
        fs.dir_append_empty(lpf)?;
    }
    // Journal
    if let Some(jb) = jblocks {
        create_journal(&mut fs, jb, &uuid, t)?;
    }
    fs.sync_all()?;
    write_backups(&mut fs, gdt_blocks)?;
    fs.img.flush()
}

/// `group_has_super` for the sparse_super layout used by mkfs.
fn group_has_super_raw(g: u64) -> bool {
    let mut sb = Superblock::new(vec![0u8; SB_SIZE]);
    sb.set_u32(SB_REV_LEVEL, 1);
    sb.set_u32(SB_FEATURE_RO_COMPAT, RO_COMPAT_SPARSE_SUPER);
    group_has_super(&sb, g)
}

/// Create the internal journal in inode 8.
fn create_journal(fs: &mut ExtFs, jblocks: u64, uuid: &[u8; 16], t: u64) -> io::Result<()> {
    let bs = fs.bs;
    let attr = NewAttr {
        mode: 0o600,
        uid: 0,
        gid: 0,
        time: t,
        rdev: (0, 0),
    };
    fs.inodes.insert(
        JOURNAL_INO,
        super::Inode::new(vec![0u8; fs.inode_size], fs.huge_file),
    );
    fs.init_inode(JOURNAL_INO, FileType::Regular, &attr)?;
    let mid = fs.groups / 2;
    let goal = fs.group_first_block(mid);
    let runs = fs.alloc_blocks(goal, jblocks)?;
    let mut map = FileMap::default();
    let mut l = 0;
    for (p, len) in &runs {
        map.runs.push(Run {
            lblk: l,
            pblk: *p,
            len: *len,
            uninit: false,
        });
        l += len;
    }
    let first = runs.first().map(|r| r.0).unwrap_or(0);
    fs.store_map(JOURNAL_INO, &[], map)?;
    fs.inode_mut(JOURNAL_INO)?.put_size(jblocks * bs);
    // jbd2 superblock (big endian)
    let mut jsb = vec![0u8; bs as usize];
    let be = |b: &mut [u8], off: usize, v: u32| b[off..off + 4].copy_from_slice(&v.to_be_bytes());
    be(&mut jsb, 0x00, JBD2_MAGIC);
    be(&mut jsb, 0x04, JBD2_SUPERBLOCK_V2);
    be(&mut jsb, 0x08, 0);
    be(&mut jsb, 0x0C, bs as u32);
    be(&mut jsb, 0x10, jblocks as u32);
    be(&mut jsb, 0x14, 1);
    be(&mut jsb, 0x18, 1);
    be(&mut jsb, 0x1C, 0);
    jsb[0x30..0x40].copy_from_slice(uuid);
    be(&mut jsb, 0x40, 1);
    jsb[0x100..0x110].copy_from_slice(uuid);
    fs.img.write_at(first * bs, &jsb)?;
    // Superblock backup of the journal inode's block map.
    let (ib, size) = {
        let i = fs.inode(JOURNAL_INO)?;
        (i.i_block().to_vec(), i.size())
    };
    for k in 0..15 {
        let v = le::u32_at(&ib, k * 4);
        fs.sb.set_u32(SB_JNL_BLOCKS + k * 4, v);
    }
    fs.sb.set_u32(SB_JNL_BLOCKS + 15 * 4, (size >> 32) as u32);
    fs.sb.set_u32(SB_JNL_BLOCKS + 16 * 4, size as u32);
    fs.sb.raw[SB_JNL_BACKUP_TYPE] = 1;
    fs.sb.set_u32(SB_JOURNAL_INUM, JOURNAL_INO as u32);
    fs.sb_dirty = true;
    Ok(())
}

/// Copy the superblock and the group descriptors to the backup groups.
fn write_backups(fs: &mut ExtFs, gdt_blocks: u64) -> io::Result<()> {
    let bs = fs.bs;
    let gdt = fs
        .img
        .read_vec((fs.first_data_block + 1) * bs, (gdt_blocks * bs) as usize)?;
    for g in 1..fs.groups {
        if !group_has_super(&fs.sb, g) {
            continue;
        }
        let start = fs.group_first_block(g);
        let mut copy = fs.sb.clone();
        copy.set_u16(SB_BLOCK_GROUP_NR, g as u16);
        if fs.metadata_csum {
            copy.update_csum();
        }
        fs.img.write_at(start * bs, &copy.raw)?;
        fs.img.write_at((start + 1) * bs, &gdt)?;
    }
    Ok(())
}
