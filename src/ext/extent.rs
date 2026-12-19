//! Ext4 Extent Trees
//!
//! Reading extent trees of any depth into a [`FileMap`], and building a new,
//! densely packed tree from a list of runs.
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

/// Size of an extent header and of each entry.
const ENTRY: usize = 12;

impl ExtFs {
    /// Read the extent tree rooted in `iblock`.
    pub(super) fn read_extent_tree(&mut self, ino: u64, iblock: &[u8]) -> io::Result<FileMap> {
        let mut map = FileMap::default();
        let mut visited = HashSet::new();
        self.read_extent_node(ino, iblock, None, &mut map, &mut visited)?;
        map.normalize();
        Ok(map)
    }

    fn read_extent_node(
        &mut self,
        ino: u64,
        node: &[u8],
        expect_depth: Option<u16>,
        map: &mut FileMap,
        visited: &mut HashSet<u64>,
    ) -> io::Result<()> {
        if node.len() < ENTRY || le::u16_at(node, 0) != EXT_MAGIC_EXTENT {
            return Err(corrupt(format!(
                "ext: inode {} has a bad extent header",
                ino
            )));
        }
        let entries = le::u16_at(node, 2) as usize;
        let max = le::u16_at(node, 4) as usize;
        let depth = le::u16_at(node, 6);
        if entries > max || ENTRY + entries * ENTRY > node.len() || depth > EXT_MAX_DEPTH {
            return Err(corrupt(format!(
                "ext: inode {} has a corrupt extent node",
                ino
            )));
        }
        if let Some(d) = expect_depth {
            if d != depth {
                return Err(corrupt(format!(
                    "ext: inode {} has an inconsistent extent tree depth",
                    ino
                )));
            }
        }
        for i in 0..entries {
            let e = ENTRY + i * ENTRY;
            let lblk = le::u32_at(node, e) as u64;
            if depth == 0 {
                let raw_len = le::u16_at(node, e + 4) as u64;
                let (len, uninit) = if raw_len > EXT_INIT_MAX_LEN {
                    (raw_len - EXT_INIT_MAX_LEN, true)
                } else {
                    (raw_len, false)
                };
                let pblk = le::u32_at(node, e + 8) as u64 | (le::u16_at(node, e + 6) as u64) << 32;
                if len == 0 {
                    continue;
                }
                if pblk < self.first_data_block || pblk + len > self.blocks_count {
                    return Err(corrupt(format!(
                        "ext: inode {} maps blocks {}+{} outside the file system",
                        ino, pblk, len
                    )));
                }
                map.runs.push(Run {
                    lblk,
                    pblk,
                    len,
                    uninit,
                });
            } else {
                let leaf = le::u32_at(node, e + 4) as u64 | (le::u16_at(node, e + 8) as u64) << 32;
                if leaf < self.first_data_block || leaf >= self.blocks_count {
                    return Err(corrupt(format!(
                        "ext: inode {} has an extent node at invalid block {}",
                        ino, leaf
                    )));
                }
                if !visited.insert(leaf) {
                    return Err(corrupt(format!(
                        "ext: inode {} has a cyclic extent tree",
                        ino
                    )));
                }
                map.meta.push(leaf);
                let child = self.img.read_vec(leaf * self.bs, self.bs as usize)?;
                self.read_extent_node(ino, &child, Some(depth - 1), map, visited)?;
            }
        }
        Ok(())
    }

    /// Write an extent node block, with its checksum tail.
    fn write_extent_block(&mut self, ino: u64, blk: u64, mut buf: Vec<u8>) -> io::Result<()> {
        if self.metadata_csum {
            let max = le::u16_at(&buf, 4) as usize;
            let tail = ENTRY + max * ENTRY;
            if tail + 4 <= buf.len() {
                let c = self.inode_block_csum(ino, &buf[..tail])?;
                le::put_u32(&mut buf, tail, c);
            }
        }
        self.img.write_at(blk * self.bs, &buf)
    }

    /// Build an extent tree for `runs`. Returns the new `i_block` and the
    /// list of tree blocks.
    pub(super) fn build_extent_tree(
        &mut self,
        ino: u64,
        runs: &[Run],
        goal: u64,
        pool: &mut Vec<u64>,
    ) -> io::Result<([u8; I_BLOCK_LEN], Vec<u64>)> {
        // Split runs into extents of legal length.
        let mut exts: Vec<Run> = Vec::new();
        for r in runs {
            let max = if r.uninit {
                EXT_UNINIT_MAX_LEN
            } else {
                EXT_INIT_MAX_LEN
            };
            let mut off = 0;
            while off < r.len {
                let len = u64::min(max, r.len - off);
                if r.lblk + off + len > 1 << 32 {
                    return Err(io::Error::new(
                        io::ErrorKind::FileTooLarge,
                        "file is too large for an extent tree",
                    ));
                }
                exts.push(Run {
                    lblk: r.lblk + off,
                    pblk: r.pblk + off,
                    len,
                    uninit: r.uninit,
                });
                off += len;
            }
        }
        let per_block = (self.bs as usize - ENTRY) / ENTRY;
        let mut iblock = [0u8; I_BLOCK_LEN];
        le::put_u16(&mut iblock, 0, EXT_MAGIC_EXTENT);
        le::put_u16(&mut iblock, 4, 4);
        if exts.len() <= 4 {
            le::put_u16(&mut iblock, 2, exts.len() as u16);
            for (i, x) in exts.iter().enumerate() {
                put_extent(&mut iblock, ENTRY + i * ENTRY, x);
            }
            return Ok((iblock, Vec::new()));
        }
        // Count the tree blocks needed.
        let mut level_counts = Vec::new();
        let mut n = exts.len().div_ceil(per_block);
        level_counts.push(n);
        while n > 4 {
            n = n.div_ceil(per_block);
            level_counts.push(n);
        }
        let total: usize = level_counts.iter().sum();
        let blocks = self.alloc_meta(pool, goal, total as u64)?;
        let mut next = 0usize;
        // Leaves
        let mut nodes: Vec<(u64, u64)> = Vec::new(); // (first lblk, block)
        for chunk in exts.chunks(per_block) {
            let blk = blocks[next];
            next += 1;
            let mut buf = vec![0u8; self.bs as usize];
            put_header(&mut buf, chunk.len(), per_block, 0);
            for (i, x) in chunk.iter().enumerate() {
                put_extent(&mut buf, ENTRY + i * ENTRY, x);
            }
            self.write_extent_block(ino, blk, buf)?;
            nodes.push((chunk[0].lblk, blk));
        }
        let mut depth = 1u16;
        while nodes.len() > 4 {
            let mut upper = Vec::new();
            for chunk in nodes.chunks(per_block) {
                let blk = blocks[next];
                next += 1;
                let mut buf = vec![0u8; self.bs as usize];
                put_header(&mut buf, chunk.len(), per_block, depth);
                for (i, (l, b)) in chunk.iter().enumerate() {
                    put_index(&mut buf, ENTRY + i * ENTRY, *l, *b);
                }
                self.write_extent_block(ino, blk, buf)?;
                upper.push((chunk[0].0, blk));
            }
            nodes = upper;
            depth += 1;
        }
        le::put_u16(&mut iblock, 2, nodes.len() as u16);
        le::put_u16(&mut iblock, 6, depth);
        for (i, (l, b)) in nodes.iter().enumerate() {
            put_index(&mut iblock, ENTRY + i * ENTRY, *l, *b);
        }
        Ok((iblock, blocks))
    }
}

fn put_header(buf: &mut [u8], entries: usize, max: usize, depth: u16) {
    le::put_u16(buf, 0, EXT_MAGIC_EXTENT);
    le::put_u16(buf, 2, entries as u16);
    le::put_u16(buf, 4, max as u16);
    le::put_u16(buf, 6, depth);
    le::put_u32(buf, 8, 0);
}

fn put_extent(buf: &mut [u8], off: usize, x: &Run) {
    le::put_u32(buf, off, x.lblk as u32);
    let len = if x.uninit {
        x.len + EXT_INIT_MAX_LEN
    } else {
        x.len
    };
    le::put_u16(buf, off + 4, len as u16);
    le::put_u16(buf, off + 6, (x.pblk >> 32) as u16);
    le::put_u32(buf, off + 8, x.pblk as u32);
}

fn put_index(buf: &mut [u8], off: usize, lblk: u64, blk: u64) {
    le::put_u32(buf, off, lblk as u32);
    le::put_u32(buf, off + 4, blk as u32);
    le::put_u16(buf, off + 8, (blk >> 32) as u16);
    le::put_u16(buf, off + 10, 0);
}
