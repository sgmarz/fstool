//! Ext2/3/4 Block and Inode Allocation
//!
//! Bitmaps are loaded lazily per group and written back on sync. Groups
//! flagged BLOCK_UNINIT / INODE_UNINIT get synthesized bitmaps.
//!
//! © Stephen Marz
//! 19 December 2026
use super::{ExtFs, consts::*, corrupt, superblock::group_has_super};
use std::io;

/// A cached block or inode bitmap (one file system block).
pub struct Bitmap {
    pub data: Vec<u8>,
    pub dirty: bool,
}

impl Bitmap {
    pub fn test(&self, bit: u64) -> bool {
        self.data[(bit / 8) as usize] & (1 << (bit % 8)) != 0
    }

    pub fn set(&mut self, bit: u64) {
        self.data[(bit / 8) as usize] |= 1 << (bit % 8);
        self.dirty = true;
    }

    pub fn clear(&mut self, bit: u64) {
        self.data[(bit / 8) as usize] &= !(1 << (bit % 8));
        self.dirty = true;
    }
}

/// Set every bit from `from` to the end of `data`.
fn set_padding(data: &mut [u8], from: u64) {
    for bit in from..(data.len() as u64 * 8) {
        data[(bit / 8) as usize] |= 1 << (bit % 8);
    }
}

fn no_space() -> io::Error {
    io::Error::new(
        io::ErrorKind::StorageFull,
        "no space left on the file system",
    )
}

impl ExtFs {
    /// Number of group descriptor blocks (plus reserved GDT blocks) that
    /// follow a superblock copy in group `g`, without meta_bg.
    fn gdt_blocks_in_group(&self, g: u64) -> Vec<u64> {
        let mut v = Vec::new();
        if !group_has_super(&self.sb, g) && !self.sb.has_incompat(INCOMPAT_META_BG) {
            return v;
        }
        let start = self.group_first_block(g);
        let dpb = self.bs / self.desc_size as u64;
        let desc_blocks = self.groups.div_ceil(dpb);
        if group_has_super(&self.sb, g) {
            // Superblock
            v.push(start);
            let old_blocks = if self.sb.has_incompat(INCOMPAT_META_BG) {
                u64::min(self.sb.u32(SB_FIRST_META_BG) as u64, desc_blocks)
            } else {
                desc_blocks
            };
            let reserved = self.sb.u16(SB_RESERVED_GDT_BLOCKS) as u64;
            // With a 1 KiB block size the superblock is block 1, so the
            // descriptors follow at start + 1 in every case.
            for i in 0..old_blocks + reserved {
                v.push(start + 1 + i);
            }
        }
        if self.sb.has_incompat(INCOMPAT_META_BG) {
            let first_meta = self.sb.u32(SB_FIRST_META_BG) as u64;
            let mb = g / dpb;
            let idx = g % dpb;
            if mb >= first_meta && (idx == 0 || idx == 1 || idx == dpb - 1) {
                v.push(start + group_has_super(&self.sb, g) as u64);
            }
        }
        v
    }

    /// Build the block bitmap of a BLOCK_UNINIT group.
    fn synth_block_bitmap(&self, g: u64) -> Vec<u8> {
        let mut data = vec![0u8; self.bs as usize];
        let start = self.group_first_block(g);
        let len = self.group_len(g);
        let mark = |b: u64, data: &mut Vec<u8>| {
            if b >= start && b < start + len {
                let bit = b - start;
                data[(bit / 8) as usize] |= 1 << (bit % 8);
            }
        };
        for b in self.gdt_blocks_in_group(g) {
            mark(b, &mut data);
        }
        for other in 0..self.groups {
            mark(self.gd_block_bitmap(other), &mut data);
            mark(self.gd_inode_bitmap(other), &mut data);
            let it = self.gd_inode_table(other);
            if it + self.itable_blocks > start && it < start + len {
                for b in it..it + self.itable_blocks {
                    mark(b, &mut data);
                }
            }
        }
        set_padding(&mut data, len);
        data
    }

    /// Load the block bitmap of group `g`.
    pub(super) fn load_block_bitmap(&mut self, g: u64) -> io::Result<()> {
        if self.block_bitmaps.contains_key(&g) {
            return Ok(());
        }
        let data = if self.has_group_csum() && self.gd_flags(g) & BG_BLOCK_UNINIT != 0 {
            self.synth_block_bitmap(g)
        } else {
            let blk = self.gd_block_bitmap(g);
            let mut d = self.img.read_vec(blk * self.bs, self.bs as usize)?;
            // Never hand out blocks past the end of the file system.
            let len = self.group_len(g);
            set_padding(&mut d, len);
            d
        };
        self.block_bitmaps.insert(g, Bitmap { data, dirty: false });
        Ok(())
    }

    /// Load the inode bitmap of group `g`.
    pub(super) fn load_inode_bitmap(&mut self, g: u64) -> io::Result<()> {
        if self.inode_bitmaps.contains_key(&g) {
            return Ok(());
        }
        let data = if self.has_group_csum() && self.gd_flags(g) & BG_INODE_UNINIT != 0 {
            let mut d = vec![0u8; self.bs as usize];
            set_padding(&mut d, self.inodes_per_group);
            d
        } else {
            let blk = self.gd_inode_bitmap(g);
            self.img.read_vec(blk * self.bs, self.bs as usize)?
        };
        self.inode_bitmaps.insert(g, Bitmap { data, dirty: false });
        Ok(())
    }

    /// Find a free run of at least `min_len` blocks (at most `max_len`),
    /// searching from `goal` and wrapping around.
    fn find_free_run(
        &mut self,
        goal: u64,
        min_len: u64,
        max_len: u64,
    ) -> io::Result<Option<(u64, u64)>> {
        let goal = if goal < self.first_data_block || goal >= self.blocks_count {
            self.first_data_block
        } else {
            goal
        };
        let goal_g = (goal - self.first_data_block) / self.blocks_per_group;
        for step in 0..=self.groups {
            let g = (goal_g + step) % self.groups;
            if self.gd_free_blocks(g) < min_len.min(self.blocks_per_group) {
                continue;
            }
            self.load_block_bitmap(g)?;
            let len = self.group_len(g);
            let start_bit = if step == 0 {
                goal - self.group_first_block(g)
            } else {
                0
            };
            let bm = match self.block_bitmaps.get(&g) {
                Some(b) => b,
                None => continue,
            };
            let mut i = start_bit;
            while i < len {
                if i % 8 == 0 && bm.data[(i / 8) as usize] == 0xFF {
                    i += 8;
                    continue;
                }
                if bm.test(i) {
                    i += 1;
                    continue;
                }
                let mut j = i;
                while j < len && j - i < max_len && !bm.test(j) {
                    j += 1;
                }
                if j - i >= min_len || j - i == max_len {
                    return Ok(Some((self.group_first_block(g) + i, j - i)));
                }
                i = j;
            }
        }
        Ok(None)
    }

    /// Mark `len` blocks at `start` (within one group) as used.
    fn mark_blocks_used(&mut self, start: u64, len: u64) -> io::Result<()> {
        let g = (start - self.first_data_block) / self.blocks_per_group;
        let first = self.group_first_block(g);
        self.load_block_bitmap(g)?;
        let mut n = 0;
        if let Some(bm) = self.block_bitmaps.get_mut(&g) {
            for b in start..start + len {
                if !bm.test(b - first) {
                    bm.set(b - first);
                    n += 1;
                }
            }
            bm.dirty = true;
        }
        let flags = self.gd_flags(g);
        if flags & BG_BLOCK_UNINIT != 0 {
            self.set_gd_flags(g, flags & !BG_BLOCK_UNINIT);
        }
        let free = self.gd_free_blocks(g).saturating_sub(n);
        self.set_gd_free_blocks(g, free);
        self.add_free_blocks(-(n as i64));
        Ok(())
    }

    /// Allocate `count` blocks near `goal`, preferring contiguous runs.
    /// Returns the allocated (start, length) runs.
    pub(super) fn alloc_blocks(&mut self, goal: u64, count: u64) -> io::Result<Vec<(u64, u64)>> {
        if count == 0 {
            return Ok(Vec::new());
        }
        if self.sb.free_blocks() < count {
            return Err(no_space());
        }
        let mut runs = Vec::new();
        let mut remaining = count;
        let mut goal = goal;
        while remaining > 0 {
            let want = u64::min(remaining, 64);
            let found = match self.find_free_run(goal, want, remaining)? {
                Some(r) => Some(r),
                None => self.find_free_run(goal, 1, remaining)?,
            };
            let (start, len) = match found {
                Some(r) => r,
                None => {
                    for (s, l) in runs {
                        self.free_blocks(s, l)?;
                    }
                    return Err(no_space());
                }
            };
            self.mark_blocks_used(start, len)?;
            runs.push((start, len));
            remaining -= len;
            goal = start + len;
        }
        Ok(runs)
    }

    /// Allocate a single block near `goal`.
    pub(super) fn alloc_block(&mut self, goal: u64) -> io::Result<u64> {
        let runs = self.alloc_blocks(goal, 1)?;
        runs.first().map(|r| r.0).ok_or_else(no_space)
    }

    /// Free `len` blocks starting at `start`.
    pub(super) fn free_blocks(&mut self, start: u64, len: u64) -> io::Result<()> {
        let mut b = start;
        let end = start.saturating_add(len);
        if start < self.first_data_block || end > self.blocks_count {
            return Err(corrupt(format!(
                "ext: attempt to free invalid blocks {}+{}",
                start, len
            )));
        }
        while b < end {
            let g = (b - self.first_data_block) / self.blocks_per_group;
            let first = self.group_first_block(g);
            let stop = u64::min(end, first + self.blocks_per_group);
            self.load_block_bitmap(g)?;
            let mut n = 0;
            if let Some(bm) = self.block_bitmaps.get_mut(&g) {
                for x in b..stop {
                    if bm.test(x - first) {
                        bm.clear(x - first);
                        n += 1;
                    }
                }
            }
            let flags = self.gd_flags(g);
            if flags & BG_BLOCK_UNINIT != 0 {
                self.set_gd_flags(g, flags & !BG_BLOCK_UNINIT);
            }
            let free = self.gd_free_blocks(g) + n;
            self.set_gd_free_blocks(g, free);
            self.add_free_blocks(n as i64);
            b = stop;
        }
        Ok(())
    }

    /// Choose a group and allocate an inode in it. The new inode is zeroed
    /// in the cache.
    pub(super) fn alloc_inode(&mut self, parent: u64, is_dir: bool) -> io::Result<u64> {
        let pg = (parent.max(1) - 1) / self.inodes_per_group;
        let mut order: Vec<u64> = Vec::with_capacity(self.groups as usize);
        if is_dir {
            let avg = self.sb.free_inodes() as u64 / self.groups;
            let mut preferred = Vec::new();
            let mut rest = Vec::new();
            for step in 1..=self.groups {
                let g = (pg + step) % self.groups;
                if self.gd_free_inodes(g) > 0
                    && self.gd_free_inodes(g) >= avg
                    && self.gd_free_blocks(g) > 0
                {
                    preferred.push(g);
                } else {
                    rest.push(g);
                }
            }
            order.extend(preferred);
            order.extend(rest);
        } else {
            order.extend((0..self.groups).map(|s| (pg + s) % self.groups));
        }
        for g in order {
            if self.gd_free_inodes(g) == 0 {
                continue;
            }
            if let Some(ino) = self.alloc_inode_in_group(g, is_dir)? {
                return Ok(ino);
            }
        }
        Err(io::Error::new(
            io::ErrorKind::StorageFull,
            "no free inodes left on the file system",
        ))
    }

    /// Allocate the first free inode of group `g`.
    fn alloc_inode_in_group(&mut self, g: u64, is_dir: bool) -> io::Result<Option<u64>> {
        self.load_inode_bitmap(g)?;
        let ipg = self.inodes_per_group;
        let mut found = None;
        if let Some(bm) = self.inode_bitmaps.get(&g) {
            for idx in 0..ipg {
                let ino = g * ipg + idx + 1;
                if ino > self.inodes_count {
                    break;
                }
                if ino < self.first_ino || bm.test(idx) {
                    continue;
                }
                found = Some(idx);
                break;
            }
        }
        let idx = match found {
            Some(i) => i,
            None => return Ok(None),
        };
        let ino = g * ipg + idx + 1;
        self.claim_inode(ino, is_dir)?;
        Ok(Some(ino))
    }

    /// Mark inode `ino` as used, fix the counters and zero it.
    pub(super) fn claim_inode(&mut self, ino: u64, is_dir: bool) -> io::Result<()> {
        let ipg = self.inodes_per_group;
        let g = (ino - 1) / ipg;
        let idx = (ino - 1) % ipg;
        self.load_inode_bitmap(g)?;
        if let Some(bm) = self.inode_bitmaps.get_mut(&g) {
            bm.set(idx);
        }
        let flags = self.gd_flags(g);
        if self.has_group_csum() {
            let unused = self.gd_itable_unused(g).min(ipg);
            let first_unused = ipg - unused;
            if idx >= first_unused {
                if flags & BG_INODE_ZEROED == 0 || flags & BG_INODE_UNINIT != 0 {
                    // Inodes up to this one become "in range" for e2fsck;
                    // make sure they are clean.
                    let table = self.gd_inode_table(g);
                    let from = table * self.bs + first_unused * self.inode_size as u64;
                    let len = (idx + 1 - first_unused) * self.inode_size as u64;
                    self.img.zero(from, len)?;
                }
                self.set_gd_itable_unused(g, ipg - idx - 1);
            }
            if flags & BG_INODE_UNINIT != 0 {
                self.set_gd_flags(g, flags & !BG_INODE_UNINIT);
            }
        }
        let free = self.gd_free_inodes(g).saturating_sub(1);
        self.set_gd_free_inodes(g, free);
        if is_dir {
            let d = self.gd_used_dirs(g) + 1;
            self.set_gd_used_dirs(g, d);
        }
        self.add_free_inodes(-1);
        let raw = vec![0u8; self.inode_size];
        let mut inode = super::Inode::new(raw, self.huge_file);
        inode.dirty = true;
        self.inodes.insert(ino, inode);
        self.maps.remove(&ino);
        Ok(())
    }

    /// Clear the bitmap bit of `ino` and fix the counters.
    pub(super) fn release_inode(&mut self, ino: u64, is_dir: bool) -> io::Result<()> {
        let ipg = self.inodes_per_group;
        let g = (ino - 1) / ipg;
        let idx = (ino - 1) % ipg;
        self.load_inode_bitmap(g)?;
        let was_set = match self.inode_bitmaps.get_mut(&g) {
            Some(bm) => {
                let s = bm.test(idx);
                bm.clear(idx);
                s
            }
            None => false,
        };
        if !was_set {
            return Ok(());
        }
        let free = self.gd_free_inodes(g) + 1;
        self.set_gd_free_inodes(g, free);
        if is_dir {
            let d = self.gd_used_dirs(g).saturating_sub(1);
            self.set_gd_used_dirs(g, d);
        }
        self.add_free_inodes(1);
        Ok(())
    }

    /// A good place for the data of inode `ino`: the start of its group.
    pub(super) fn inode_goal(&self, ino: u64) -> u64 {
        let g = (ino.max(1) - 1) / self.inodes_per_group;
        let g = g.min(self.groups - 1);
        self.group_first_block(g)
    }
}
