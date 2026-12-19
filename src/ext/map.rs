//! Logical to Physical Block Maps
//!
//! A [`FileMap`] is the complete mapping of an inode's logical blocks,
//! independent of whether it is stored as an extent tree or as indirect
//! blocks. Modifications are made on the map and then written back with
//! [`ExtFs::store_map`], which rebuilds the on-disk mapping.
//!
//! © Stephen Marz
//! 19 December 2026
use super::{ExtFs, consts::*};
use std::io;

/// A contiguous run of logical blocks mapped to contiguous physical blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    pub lblk: u64,
    pub pblk: u64,
    pub len: u64,
    /// Allocated but not initialized (reads as zeros).
    pub uninit: bool,
}

/// The mapping of a file.
#[derive(Clone, Default, Debug)]
pub struct FileMap {
    /// Sorted, non-overlapping runs.
    pub runs: Vec<Run>,
    /// Mapping metadata blocks (indirect or extent tree blocks).
    pub meta: Vec<u64>,
}

impl FileMap {
    /// Sort and merge adjacent runs.
    pub fn normalize(&mut self) {
        self.runs.retain(|r| r.len > 0);
        self.runs.sort_by_key(|r| r.lblk);
        let mut out: Vec<Run> = Vec::with_capacity(self.runs.len());
        for r in self.runs.drain(..) {
            if let Some(last) = out.last_mut() {
                if last.lblk + last.len == r.lblk
                    && last.pblk + last.len == r.pblk
                    && last.uninit == r.uninit
                {
                    last.len += r.len;
                    continue;
                }
            }
            out.push(r);
        }
        self.runs = out;
    }

    /// Index of the run containing `l`, if any.
    fn find(&self, l: u64) -> Option<usize> {
        let idx = self.runs.partition_point(|r| r.lblk <= l);
        if idx == 0 {
            return None;
        }
        let r = &self.runs[idx - 1];
        if l < r.lblk + r.len {
            Some(idx - 1)
        } else {
            None
        }
    }

    /// Map logical block `l`: (physical block, uninit, blocks remaining in
    /// the run from `l`).
    pub fn lookup(&self, l: u64) -> Option<(u64, bool, u64)> {
        self.find(l).map(|i| {
            let r = &self.runs[i];
            (r.pblk + (l - r.lblk), r.uninit, r.lblk + r.len - l)
        })
    }

    /// The first mapped logical block at or after `l`.
    pub fn next_mapped(&self, l: u64) -> Option<u64> {
        if self.find(l).is_some() {
            return Some(l);
        }
        let idx = self.runs.partition_point(|r| r.lblk <= l);
        self.runs.get(idx).map(|r| r.lblk)
    }

    /// Total number of mapped data blocks.
    pub fn data_blocks(&self) -> u64 {
        self.runs.iter().map(|r| r.len).sum()
    }

    /// The physical block mapped right before logical block `l`, used as an
    /// allocation goal.
    pub fn goal_for(&self, l: u64) -> Option<u64> {
        let idx = self.runs.partition_point(|r| r.lblk <= l);
        if idx == 0 {
            return self
                .runs
                .first()
                .map(|r| r.pblk.saturating_sub(r.lblk - l.min(r.lblk)));
        }
        let r = &self.runs[idx - 1];
        let off = u64::min(l - r.lblk, r.len);
        Some(r.pblk + off)
    }

    /// Split runs so that `l` begins a run (if it is mapped).
    fn split_at(&mut self, l: u64) {
        if let Some(i) = self.find(l) {
            let r = self.runs[i];
            if r.lblk < l {
                let head = l - r.lblk;
                self.runs[i].len = head;
                self.runs.insert(
                    i + 1,
                    Run {
                        lblk: l,
                        pblk: r.pblk + head,
                        len: r.len - head,
                        uninit: r.uninit,
                    },
                );
            }
        }
    }

    /// Remove the mapping of every block at or after `l`, returning the
    /// physical ranges that were unmapped.
    pub fn remove_from(&mut self, l: u64) -> Vec<(u64, u64)> {
        self.split_at(l);
        let idx = self.runs.partition_point(|r| r.lblk < l);
        self.runs.drain(idx..).map(|r| (r.pblk, r.len)).collect()
    }

    /// Add a run for logical blocks that are currently unmapped.
    pub fn insert(&mut self, run: Run) {
        self.runs.push(run);
        self.normalize();
    }

    /// Mark logical blocks `[l, l + count)` as initialized.
    pub fn set_init(&mut self, l: u64, count: u64) {
        self.split_at(l);
        self.split_at(l + count);
        for r in self.runs.iter_mut() {
            if r.lblk >= l && r.lblk < l + count {
                r.uninit = false;
            }
        }
        self.normalize();
    }
}

impl ExtFs {
    /// Take `count` blocks for mapping metadata, from `pool` first.
    pub(super) fn alloc_meta(
        &mut self,
        pool: &mut Vec<u64>,
        goal: u64,
        count: u64,
    ) -> io::Result<Vec<u64>> {
        let mut v = Vec::with_capacity(count as usize);
        while (v.len() as u64) < count {
            match pool.pop() {
                Some(b) => v.push(b),
                None => break,
            }
        }
        let missing = count - v.len() as u64;
        if missing > 0 {
            match self.alloc_blocks(goal, missing) {
                Ok(runs) => {
                    for (s, l) in runs {
                        v.extend(s..s + l);
                    }
                }
                Err(e) => {
                    pool.extend(v);
                    return Err(e);
                }
            }
        }
        Ok(v)
    }

    /// Whether the data of an inode lives in blocks described by `i_block`
    /// (as opposed to devices, fast symlinks, and inline data).
    pub(super) fn has_block_map(&mut self, ino: u64) -> io::Result<bool> {
        let bs = self.bs;
        let is_64 = self.is_64bit;
        let i = self.inode(ino)?;
        if i.has_flag(INLINE_DATA_FL) {
            return Ok(false);
        }
        if i.is_reg() || i.is_dir() {
            return Ok(true);
        }
        if i.is_symlink() {
            return Ok(!Self::is_fast_symlink_raw(i, bs, is_64));
        }
        Ok(false)
    }

    /// Whether `i` is a fast symlink (target stored in `i_block`).
    pub(super) fn is_fast_symlink_raw(i: &super::Inode, bs: u64, is_64: bool) -> bool {
        if !i.is_symlink() || i.has_flag(INLINE_DATA_FL) {
            return false;
        }
        let ea = if i.file_acl(is_64) != 0 { bs / 512 } else { 0 };
        i.sectors(bs).saturating_sub(ea) == 0 && i.size() < I_BLOCK_LEN as u64
    }

    /// The block map of inode `ino` (cached).
    pub(super) fn load_map(&mut self, ino: u64) -> io::Result<FileMap> {
        if let Some(m) = self.maps.get(&ino) {
            return Ok(m.clone());
        }
        let map = if !self.has_block_map(ino)? {
            FileMap::default()
        } else {
            let i = self.inode(ino)?;
            let ib = i.i_block().to_vec();
            if i.has_flag(EXTENTS_FL) {
                self.read_extent_tree(ino, &ib)?
            } else {
                self.read_block_map(&ib)?
            }
        };
        self.maps.insert(ino, map.clone());
        Ok(map)
    }

    /// Replace the mapping of `ino` by `map`: the old mapping metadata
    /// (`old_meta`) is freed and new metadata is built. `i_blocks` is
    /// recomputed. Data blocks are the caller's responsibility.
    pub(super) fn store_map(
        &mut self,
        ino: u64,
        old_meta: &[u64],
        mut map: FileMap,
    ) -> io::Result<()> {
        map.normalize();
        self.maps.remove(&ino);
        // The old metadata blocks are reused first (they are still marked
        // in use); whatever is left over is freed.
        let mut pool: Vec<u64> = old_meta.to_vec();
        pool.sort_unstable_by(|a, b| b.cmp(a));
        let goal = map
            .runs
            .first()
            .map(|r| r.pblk)
            .unwrap_or_else(|| self.inode_goal(ino));
        let use_extents = self.inode(ino)?.has_flag(EXTENTS_FL);
        let built = if use_extents {
            self.build_extent_tree(ino, &map.runs, goal, &mut pool)
        } else {
            self.build_block_map(&map.runs, goal, &mut pool)
        };
        // On failure nothing was written and the old mapping is still in
        // place, so its blocks must stay allocated.
        let (iblock, meta) = built?;
        for b in pool {
            self.free_blocks(b, 1)?;
        }
        map.meta = meta;
        let bs = self.bs;
        let is_64 = self.is_64bit;
        let huge = self.huge_file;
        let total = map.data_blocks() + map.meta.len() as u64;
        let i = self.inode_mut(ino)?;
        let acl = if i.file_acl(is_64) != 0 { 1 } else { 0 };
        let blocks = total + acl;
        let value = if huge && i.has_flag(HUGE_FILE_FL) {
            blocks
        } else {
            blocks * (bs / 512)
        };
        let limit = if huge {
            (1u64 << 48) - 1
        } else {
            u32::MAX as u64
        };
        if value > limit {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "file is too large for this file system",
            ));
        }
        i.set_i_block(&iblock);
        i.put_u32(I_BLOCKS_LO, value as u32);
        if huge {
            i.put_u16(I_BLOCKS_HI, (value >> 32) as u16);
        }
        self.maps.insert(ino, map);
        Ok(())
    }
}
