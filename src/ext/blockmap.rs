//! Ext2/3 Indirect Block Maps
//!
//! Reading and building the classic 12 direct + single/double/triple
//! indirect block mapping.
//!
//! © Stephen Marz
//! 19 December 2026
use super::{
    ExtFs,
    consts::*,
    corrupt,
    map::{FileMap, Run},
};
use crate::image::le;
use std::{collections::HashSet, io};

/// Number of direct block pointers.
const NDIR: u64 = 12;

impl ExtFs {
    /// Read the indirect block map rooted in `iblock`.
    pub(super) fn read_block_map(&mut self, iblock: &[u8]) -> io::Result<FileMap> {
        let mut map = FileMap::default();
        let mut visited = HashSet::new();
        let p = self.bs / 4;
        for i in 0..NDIR {
            let b = le::u32_at(iblock, (i * 4) as usize) as u64;
            if b != 0 {
                self.check_data_block(b)?;
                map.runs.push(Run {
                    lblk: i,
                    pblk: b,
                    len: 1,
                    uninit: false,
                });
            }
        }
        let mut base = NDIR;
        let mut span = p;
        for level in 1..=3u32 {
            let b = le::u32_at(iblock, ((NDIR as u32 + level - 1) * 4) as usize) as u64;
            if b != 0 {
                self.read_indirect(b, level, base, &mut map, &mut visited)?;
            }
            base += span;
            span = span.saturating_mul(p);
        }
        map.normalize();
        Ok(map)
    }

    fn check_data_block(&self, b: u64) -> io::Result<()> {
        if b < self.first_data_block || b >= self.blocks_count {
            Err(corrupt(format!(
                "ext: block pointer {} is outside the file system",
                b
            )))
        } else {
            Ok(())
        }
    }

    fn read_indirect(
        &mut self,
        blk: u64,
        level: u32,
        base: u64,
        map: &mut FileMap,
        visited: &mut HashSet<u64>,
    ) -> io::Result<()> {
        self.check_data_block(blk)?;
        if !visited.insert(blk) {
            return Err(corrupt(format!(
                "ext: indirect block {} is referenced twice",
                blk
            )));
        }
        map.meta.push(blk);
        let p = self.bs / 4;
        let child_span = p.pow(level - 1);
        let data = self.img.read_vec(blk * self.bs, self.bs as usize)?;
        for i in 0..p {
            let b = le::u32_at(&data, (i * 4) as usize) as u64;
            if b == 0 {
                continue;
            }
            let lblk = base + i * child_span;
            if level == 1 {
                self.check_data_block(b)?;
                map.runs.push(Run {
                    lblk,
                    pblk: b,
                    len: 1,
                    uninit: false,
                });
            } else {
                self.read_indirect(b, level - 1, lblk, map, visited)?;
            }
        }
        Ok(())
    }

    /// Build an indirect block map for `runs`. Returns `i_block` and the
    /// indirect blocks.
    pub(super) fn build_block_map(
        &mut self,
        runs: &[Run],
        goal: u64,
        pool: &mut Vec<u64>,
    ) -> io::Result<([u8; I_BLOCK_LEN], Vec<u64>)> {
        let p = self.bs / 4;
        let limit = NDIR + p + p * p + p * p * p;
        let mut iblock = [0u8; I_BLOCK_LEN];
        let mut meta = Vec::new();
        // Expand to (lblk, pblk) pairs per region.
        let mut regions: [Vec<(u64, u64)>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        let bases = [NDIR, NDIR + p, NDIR + p + p * p];
        for r in runs {
            if r.lblk + r.len > limit || r.pblk + r.len > 1 << 32 {
                return Err(io::Error::new(
                    io::ErrorKind::FileTooLarge,
                    "file is too large for an indirect block map",
                ));
            }
            for k in 0..r.len {
                let l = r.lblk + k;
                let b = r.pblk + k;
                if l < NDIR {
                    le::put_u32(&mut iblock, (l * 4) as usize, b as u32);
                } else {
                    let region = if l < bases[1] {
                        0
                    } else if l < bases[2] {
                        1
                    } else {
                        2
                    };
                    regions[region].push((l - bases[region], b));
                }
            }
        }
        // Count and allocate every indirect block before writing anything,
        // so that a failure leaves the old mapping intact.
        let mut needed = 0u64;
        for (idx, pairs) in regions.iter().enumerate() {
            if pairs.is_empty() {
                continue;
            }
            needed += 1;
            for lvl in 1..=idx as u32 {
                let span = p.pow(lvl);
                let mut last = u64::MAX;
                for &(l, _) in pairs {
                    if l / span != last {
                        last = l / span;
                        needed += 1;
                    }
                }
            }
        }
        let mut blocks = self.alloc_meta(pool, goal, needed)?;
        blocks.reverse();
        for (idx, pairs) in regions.iter().enumerate() {
            if pairs.is_empty() {
                continue;
            }
            let blk = self.build_indirect(pairs, idx as u32 + 1, &mut blocks, &mut meta)?;
            le::put_u32(&mut iblock, ((NDIR as usize) + idx) * 4, blk as u32);
        }
        Ok((iblock, meta))
    }

    /// Build one indirect block of the given level holding `pairs`
    /// (relative logical block, physical block). Returns its block number.
    fn build_indirect(
        &mut self,
        pairs: &[(u64, u64)],
        level: u32,
        blocks: &mut Vec<u64>,
        meta: &mut Vec<u64>,
    ) -> io::Result<u64> {
        let p = self.bs / 4;
        let span = p.pow(level - 1);
        let blk = blocks
            .pop()
            .ok_or_else(|| corrupt("ext: indirect block count mismatch"))?;
        meta.push(blk);
        let mut buf = vec![0u8; self.bs as usize];
        if level == 1 {
            for &(l, b) in pairs {
                le::put_u32(&mut buf, (l * 4) as usize, b as u32);
            }
        } else {
            let mut i = 0;
            while i < pairs.len() {
                let slot = pairs[i].0 / span;
                let mut j = i;
                let mut sub = Vec::new();
                while j < pairs.len() && pairs[j].0 / span == slot {
                    sub.push((pairs[j].0 % span, pairs[j].1));
                    j += 1;
                }
                let child = self.build_indirect(&sub, level - 1, blocks, meta)?;
                le::put_u32(&mut buf, (slot * 4) as usize, child as u32);
                i = j;
            }
        }
        self.img.write_at(blk * self.bs, &buf)?;
        Ok(blk)
    }
}
