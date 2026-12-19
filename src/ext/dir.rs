//! Ext2/3/4 Directories
//!
//! Linear directory blocks (which is also how the leaves of htree-indexed
//! directories are read), inline-data directories, and the checksum tails
//! of `metadata_csum` file systems.
//!
//! © Stephen Marz
//! 19 December 2026
use super::{ExtFs, consts::*, corrupt};
use crate::{filetype::FileType, image::le};
use std::io;

/// A directory entry as located in a block.
#[derive(Clone, Debug)]
pub struct RawEntry {
    pub off: usize,
    pub ino: u32,
    pub rec_len: usize,
    pub name_len: usize,
    pub ftype: u8,
}

/// A decoded directory entry.
#[derive(Clone, Debug)]
pub struct DirRec {
    pub name: Vec<u8>,
    pub ino: u64,
    pub ftype: u8,
}

/// Decode an on-disk `rec_len`.
fn rec_len_from_disk(v: u16, bs: usize) -> usize {
    let v = v as usize;
    if v == 65535 || v == 0 {
        bs
    } else {
        (v & 65532) | ((v & 3) << 16)
    }
}

/// Encode a `rec_len` for disk.
fn rec_len_to_disk(len: usize, bs: usize) -> u16 {
    if len < 65536 {
        len as u16
    } else if len == bs && bs == 65536 {
        65535
    } else {
        ((len & 65532) | ((len >> 16) & 3)) as u16
    }
}

/// Space needed by an entry with a name of `name_len` bytes.
pub fn rec_needed(name_len: usize) -> usize {
    (8 + name_len + 3) & !3
}

/// Directory entry file type code of a [`FileType`].
pub fn ft_code(ft: FileType) -> u8 {
    match ft {
        FileType::Regular => FT_REG,
        FileType::Directory => FT_DIR,
        FileType::CharacterDevice => FT_CHRDEV,
        FileType::BlockDevice => FT_BLKDEV,
        FileType::Fifo => FT_FIFO,
        FileType::Socket => FT_SOCK,
        FileType::Symlink => FT_SYMLINK,
        FileType::Invalid => FT_UNKNOWN,
    }
}

/// Parse every entry (including empty ones) of a directory block.
pub fn parse_block(buf: &[u8], has_ft: bool) -> io::Result<Vec<RawEntry>> {
    let mut v = Vec::new();
    let mut off = 0usize;
    while off + 8 <= buf.len() {
        let ino = le::u32_at(buf, off);
        let rec_len = rec_len_from_disk(le::u16_at(buf, off + 4), buf.len());
        let (name_len, ftype) = if has_ft {
            (buf[off + 6] as usize, buf[off + 7])
        } else {
            (le::u16_at(buf, off + 6) as usize, 0)
        };
        if rec_len < 8
            || !rec_len.is_multiple_of(4)
            || off + rec_len > buf.len()
            || 8 + name_len > rec_len
        {
            return Err(corrupt(format!(
                "ext: corrupt directory entry at offset {}",
                off
            )));
        }
        v.push(RawEntry {
            off,
            ino,
            rec_len,
            name_len,
            ftype,
        });
        off += rec_len;
    }
    Ok(v)
}

/// Whether `e` is the metadata_csum tail of a block of `bs` bytes.
fn is_tail(e: &RawEntry, buf: &[u8], bs: usize) -> bool {
    e.off == bs - DIR_TAIL_SIZE
        && e.ino == 0
        && e.rec_len == DIR_TAIL_SIZE
        && buf[e.off + 6] == 0
        && buf[e.off + 7] == FT_DIR_CSUM
}

/// Write a directory entry header and name at `off`.
fn put_entry(
    buf: &mut [u8],
    off: usize,
    ino: u32,
    rec_len: usize,
    name: &[u8],
    ft: u8,
    has_ft: bool,
) {
    let bs = buf.len();
    le::put_u32(buf, off, ino);
    le::put_u16(buf, off + 4, rec_len_to_disk(rec_len, bs));
    if has_ft {
        buf[off + 6] = name.len() as u8;
        buf[off + 7] = ft;
    } else {
        le::put_u16(buf, off + 6, name.len() as u16);
    }
    buf[off + 8..off + 8 + name.len()].copy_from_slice(name);
    for b in &mut buf[off + 8 + name.len()..off + rec_needed(name.len()).min(rec_len)] {
        *b = 0;
    }
}

/// Validate a new entry name.
pub fn check_name(name: &str) -> io::Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("'{}': invalid file name", name),
        ));
    }
    if name.len() > 255 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidFilename,
            format!("'{}': file name too long", name),
        ));
    }
    Ok(())
}

impl ExtFs {
    /// Fail unless `dir` is a directory.
    pub(super) fn check_dir(&mut self, dir: u64) -> io::Result<()> {
        if self.inode(dir)?.is_dir() {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("inode {} is not a directory", dir),
            ))
        }
    }

    /// The (logical, physical) blocks of a directory.
    pub(super) fn dir_blocks(&mut self, dir: u64) -> io::Result<Vec<(u64, u64)>> {
        let size = self.inode(dir)?.size();
        let map = self.load_map(dir)?;
        let n = size.div_ceil(self.bs);
        let mut v = Vec::new();
        for r in &map.runs {
            if r.uninit {
                continue;
            }
            for k in 0..r.len {
                if r.lblk + k < n {
                    v.push((r.lblk + k, r.pblk + k));
                }
            }
        }
        Ok(v)
    }

    /// Read the inline-data `system.data` extended attribute of an inode.
    pub(super) fn inline_xattr_data(raw: &[u8]) -> Vec<u8> {
        if raw.len() <= GOOD_OLD_INODE_SIZE + 4 {
            return Vec::new();
        }
        let start = GOOD_OLD_INODE_SIZE + le::u16_at(raw, I_EXTRA_ISIZE) as usize;
        if start + 4 > raw.len() || le::u32_at(raw, start) != XATTR_MAGIC {
            return Vec::new();
        }
        let base = start + 4;
        let mut off = base;
        while off + 16 <= raw.len() && le::u32_at(raw, off) != 0 {
            let name_len = raw[off] as usize;
            let index = raw[off + 1];
            let value_offs = le::u16_at(raw, off + 2) as usize;
            let value_inum = le::u32_at(raw, off + 4);
            let value_size = le::u32_at(raw, off + 8) as usize;
            if off + 16 + name_len > raw.len() {
                break;
            }
            let name = &raw[off + 16..off + 16 + name_len];
            if index == 7 && name == b"data" && value_inum == 0 {
                let s = base + value_offs;
                if s + value_size <= raw.len() {
                    return raw[s..s + value_size].to_vec();
                }
                return Vec::new();
            }
            off += (16 + name_len + 3) & !3;
        }
        Vec::new()
    }

    /// Entries of an inline-data directory.
    fn inline_dir_entries(&mut self, dir: u64) -> io::Result<Vec<DirRec>> {
        let raw = self.inode(dir)?.raw.clone();
        let ib = &raw[I_BLOCK..I_BLOCK + I_BLOCK_LEN];
        let parent = le::u32_at(ib, 0) as u64;
        let mut out = vec![
            DirRec {
                name: b".".to_vec(),
                ino: dir,
                ftype: FT_DIR,
            },
            DirRec {
                name: b"..".to_vec(),
                ino: parent,
                ftype: FT_DIR,
            },
        ];
        let regions = [ib[4..].to_vec(), Self::inline_xattr_data(&raw)];
        for region in regions.iter() {
            if region.len() < 8 {
                continue;
            }
            for e in parse_block(region, self.has_filetype)? {
                if e.ino == 0 || e.name_len == 0 {
                    continue;
                }
                out.push(DirRec {
                    name: region[e.off + 8..e.off + 8 + e.name_len].to_vec(),
                    ino: e.ino as u64,
                    ftype: e.ftype,
                });
            }
        }
        Ok(out)
    }

    /// Every entry of a directory, including `.` and `..`.
    pub(super) fn dir_entries(&mut self, dir: u64) -> io::Result<Vec<DirRec>> {
        self.check_dir(dir)?;
        if self.inode(dir)?.has_flag(INLINE_DATA_FL) {
            return self.inline_dir_entries(dir);
        }
        let mut out = Vec::new();
        let bs = self.bs as usize;
        for (_, pblk) in self.dir_blocks(dir)? {
            let buf = self.img.read_vec(pblk * self.bs, bs)?;
            for e in parse_block(&buf, self.has_filetype)? {
                if e.ino == 0 || e.name_len == 0 {
                    continue;
                }
                if e.ino as u64 > self.inodes_count {
                    continue;
                }
                out.push(DirRec {
                    name: buf[e.off + 8..e.off + 8 + e.name_len].to_vec(),
                    ino: e.ino as u64,
                    ftype: e.ftype,
                });
            }
        }
        Ok(out)
    }

    /// Find `name` in `dir`.
    pub(super) fn dir_lookup(&mut self, dir: u64, name: &[u8]) -> io::Result<Option<u64>> {
        Ok(self
            .dir_entries(dir)?
            .into_iter()
            .find(|e| e.name == name)
            .map(|e| e.ino))
    }

    /// The [`FileType`] of a directory entry.
    pub(super) fn entry_ftype(&mut self, ino: u64, ft: u8) -> FileType {
        if self.has_filetype {
            match ft {
                FT_REG => return FileType::Regular,
                FT_DIR => return FileType::Directory,
                FT_CHRDEV => return FileType::CharacterDevice,
                FT_BLKDEV => return FileType::BlockDevice,
                FT_FIFO => return FileType::Fifo,
                FT_SOCK => return FileType::Socket,
                FT_SYMLINK => return FileType::Symlink,
                _ => {}
            }
        }
        match self.inode(ino) {
            Ok(i) => i.mode().into(),
            Err(_) => FileType::Invalid,
        }
    }

    /// Write a directory block, updating its checksum.
    pub(super) fn write_dir_block(
        &mut self,
        dir: u64,
        pblk: u64,
        buf: &mut [u8],
        dx_root: bool,
    ) -> io::Result<()> {
        let bs = self.bs as usize;
        if self.metadata_csum {
            if dx_root {
                // dx_root: "." (12 bytes), ".." header (12 bytes), then the
                // root info whose length byte is at offset 29.
                let count_offset = 24 + buf[29] as usize;
                self.set_dx_csum(dir, buf, count_offset)?;
            } else if le::u32_at(buf, bs - 12) == 0
                && le::u16_at(buf, bs - 8) as usize == DIR_TAIL_SIZE
                && buf[bs - 6] == 0
                && buf[bs - 5] == FT_DIR_CSUM
            {
                let c = self.inode_block_csum(dir, &buf[..bs - DIR_TAIL_SIZE])?;
                le::put_u32(buf, bs - 4, c);
            }
        }
        self.img.write_at(pblk * self.bs, buf)
    }

    /// Update the dx_tail checksum of an htree node whose count/limit is at
    /// `count_offset`.
    fn set_dx_csum(&mut self, dir: u64, buf: &mut [u8], count_offset: usize) -> io::Result<()> {
        let bs = self.bs as usize;
        if count_offset + 4 > bs {
            return Ok(());
        }
        let limit = le::u16_at(buf, count_offset) as usize;
        let count = le::u16_at(buf, count_offset + 2) as usize;
        let tail = count_offset + limit * 8;
        if count > limit || tail + 8 > bs {
            return Ok(());
        }
        let size = count_offset + count * 8;
        let mut data = buf[..size].to_vec();
        // dt_reserved, then dt_checksum taken as zero.
        data.extend_from_slice(&buf[tail..tail + 4]);
        data.extend_from_slice(&[0u8; 4]);
        let c = self.inode_block_csum(dir, &data)?;
        le::put_u32(buf, tail + 4, c);
        Ok(())
    }

    /// A fresh directory block holding `entries`, the last one extended to
    /// the end of the block (before the checksum tail).
    pub(super) fn format_dir_block(&self, entries: &[(&[u8], u32, u8)]) -> Vec<u8> {
        let bs = self.bs as usize;
        let mut buf = vec![0u8; bs];
        let end = if self.metadata_csum {
            bs - DIR_TAIL_SIZE
        } else {
            bs
        };
        let mut off = 0;
        if entries.is_empty() {
            put_entry(&mut buf, 0, 0, end, b"", 0, self.has_filetype);
        }
        for (i, (name, ino, ft)) in entries.iter().enumerate() {
            let rl = if i + 1 == entries.len() {
                end - off
            } else {
                rec_needed(name.len())
            };
            put_entry(&mut buf, off, *ino, rl, name, *ft, self.has_filetype);
            off += rl;
        }
        if self.metadata_csum {
            le::put_u32(&mut buf, end, 0);
            le::put_u16(&mut buf, end + 4, DIR_TAIL_SIZE as u16);
            buf[end + 6] = 0;
            buf[end + 7] = FT_DIR_CSUM;
        }
        buf
    }

    /// Fail if new entries cannot be added to `dir`.
    pub(super) fn check_dir_insertable(&mut self, dir: u64) -> io::Result<()> {
        self.check_dir(dir)?;
        let i = self.inode(dir)?;
        if i.has_flag(INDEX_FL) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "htree-indexed directories are read-only in fstool",
            ));
        }
        if i.has_flag(INLINE_DATA_FL) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "inline-data directories are read-only in fstool",
            ));
        }
        Ok(())
    }

    /// Add the entry `name` → `ino` to a linear directory.
    pub(super) fn dir_add(&mut self, dir: u64, name: &[u8], ino: u64, ft: u8) -> io::Result<()> {
        self.check_dir_insertable(dir)?;
        let bs = self.bs as usize;
        let needed = rec_needed(name.len());
        let ft = if self.has_filetype { ft } else { 0 };
        let blocks = self.dir_blocks(dir)?;
        for &(_, pblk) in &blocks {
            let mut buf = self.img.read_vec(pblk * self.bs, bs)?;
            let entries = parse_block(&buf, self.has_filetype)?;
            for e in entries {
                if is_tail(&e, &buf, bs) {
                    continue;
                }
                if e.ino == 0 {
                    if e.rec_len >= needed {
                        put_entry(
                            &mut buf,
                            e.off,
                            ino as u32,
                            e.rec_len,
                            name,
                            ft,
                            self.has_filetype,
                        );
                        return self.write_dir_block(dir, pblk, &mut buf, false);
                    }
                    continue;
                }
                let used = rec_needed(e.name_len);
                if e.rec_len >= used + needed {
                    let new_len = e.rec_len - used;
                    le::put_u16(&mut buf, e.off + 4, rec_len_to_disk(used, bs));
                    put_entry(
                        &mut buf,
                        e.off + used,
                        ino as u32,
                        new_len,
                        name,
                        ft,
                        self.has_filetype,
                    );
                    return self.write_dir_block(dir, pblk, &mut buf, false);
                }
            }
        }
        // No room: append a block.
        let size = self.inode(dir)?.size();
        let lblk = size.div_ceil(self.bs);
        let mut map = self.load_map(dir)?;
        let goal = map.goal_for(lblk).unwrap_or_else(|| self.inode_goal(dir));
        let pblk = self.alloc_block(goal)?;
        let mut buf = self.format_dir_block(&[(name, ino as u32, ft)]);
        let old_meta = map.meta.clone();
        map.insert(super::map::Run {
            lblk,
            pblk,
            len: 1,
            uninit: false,
        });
        if let Err(e) = self.store_map(dir, &old_meta, map) {
            let _ = self.free_blocks(pblk, 1);
            return Err(e);
        }
        let new_size = (lblk + 1) * self.bs;
        self.inode_mut(dir)?.put_size(new_size);
        self.write_dir_block(dir, pblk, &mut buf, false)
    }

    /// Append an empty block to a directory (used to size lost+found).
    pub(super) fn dir_append_empty(&mut self, dir: u64) -> io::Result<()> {
        let size = self.inode(dir)?.size();
        let lblk = size.div_ceil(self.bs);
        let mut map = self.load_map(dir)?;
        let goal = map.goal_for(lblk).unwrap_or_else(|| self.inode_goal(dir));
        let pblk = self.alloc_block(goal)?;
        let mut buf = self.format_dir_block(&[]);
        let old_meta = map.meta.clone();
        map.insert(super::map::Run {
            lblk,
            pblk,
            len: 1,
            uninit: false,
        });
        self.store_map(dir, &old_meta, map)?;
        let new_size = (lblk + 1) * self.bs;
        self.inode_mut(dir)?.put_size(new_size);
        self.write_dir_block(dir, pblk, &mut buf, false)
    }

    /// Remove `name` from `dir`, returning the inode it referred to.
    pub(super) fn dir_remove(&mut self, dir: u64, name: &[u8]) -> io::Result<u64> {
        self.check_dir(dir)?;
        if self.inode(dir)?.has_flag(INLINE_DATA_FL) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "inline-data directories are read-only in fstool",
            ));
        }
        let bs = self.bs as usize;
        for (_, pblk) in self.dir_blocks(dir)? {
            let mut buf = self.img.read_vec(pblk * self.bs, bs)?;
            let entries = parse_block(&buf, self.has_filetype)?;
            for (k, e) in entries.iter().enumerate() {
                if e.ino == 0 || &buf[e.off + 8..e.off + 8 + e.name_len] != name {
                    continue;
                }
                let ino = e.ino as u64;
                if k > 0 {
                    let prev = &entries[k - 1];
                    let merged = prev.rec_len + e.rec_len;
                    le::put_u16(&mut buf, prev.off + 4, rec_len_to_disk(merged, bs));
                } else {
                    le::put_u32(&mut buf, e.off, 0);
                }
                self.write_dir_block(dir, pblk, &mut buf, false)?;
                return Ok(ino);
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "{}: No such file or directory.",
                String::from_utf8_lossy(name)
            ),
        ))
    }

    /// Point the `..` entry of `dir` at `parent`.
    pub(super) fn dir_set_dotdot(&mut self, dir: u64, parent: u64) -> io::Result<()> {
        if self.inode(dir)?.has_flag(INLINE_DATA_FL) {
            let i = self.inode_mut(dir)?;
            i.put_u32(I_BLOCK, parent as u32);
            return Ok(());
        }
        let is_dx = self.inode(dir)?.has_flag(INDEX_FL);
        let bs = self.bs as usize;
        let blocks = self.dir_blocks(dir)?;
        let (_, pblk) = *blocks
            .iter()
            .find(|(l, _)| *l == 0)
            .ok_or_else(|| corrupt(format!("ext: directory {} has no first block", dir)))?;
        let mut buf = self.img.read_vec(pblk * self.bs, bs)?;
        let entries = parse_block(&buf, self.has_filetype)?;
        let dotdot = entries
            .iter()
            .find(|e| e.name_len == 2 && &buf[e.off + 8..e.off + 10] == b"..")
            .ok_or_else(|| corrupt(format!("ext: directory {} has no '..' entry", dir)))?
            .off;
        le::put_u32(&mut buf, dotdot, parent as u32);
        self.write_dir_block(dir, pblk, &mut buf, is_dx)
    }
}
