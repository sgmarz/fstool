//! Ext2/3/4 File Data
//!
//! Reading, writing, and truncating file data, and symbolic links.
//!
//! © Stephen Marz
//! 19 December 2026
use super::{
    ExtFs,
    consts::*,
    map::{FileMap, Run},
};
use crate::image::le;
use std::io;

fn unsupported_inline() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "modifying inline-data files is not supported by fstool",
    )
}

impl ExtFs {
    /// The bytes of an inline-data inode (up to its size).
    fn inline_data(&mut self, ino: u64) -> io::Result<Vec<u8>> {
        let i = self.inode(ino)?;
        let size = i.size() as usize;
        let mut data = i.i_block().to_vec();
        data.extend(Self::inline_xattr_data(&i.raw));
        data.truncate(size);
        Ok(data)
    }

    pub(super) fn do_read_file(
        &mut self,
        ino: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> io::Result<u64> {
        let bs = self.bs;
        let is_64 = self.is_64bit;
        let i = self.inode(ino)?;
        let size = i.size();
        if offset >= size || buf.is_empty() {
            return Ok(0);
        }
        let n = u64::min(buf.len() as u64, size - offset);
        let inline = i.has_flag(INLINE_DATA_FL);
        let fast = Self::is_fast_symlink_raw(i, bs, is_64);
        if inline || fast {
            let data = if inline {
                self.inline_data(ino)?
            } else {
                self.inode(ino)?.i_block().to_vec()
            };
            // A corrupt size may claim more than is stored; the rest reads
            // as zeros.
            let start = usize::min(offset as usize, data.len());
            let end = usize::min(start + n as usize, data.len());
            let got = end - start;
            buf[..got].copy_from_slice(&data[start..end]);
            for b in &mut buf[got..n as usize] {
                *b = 0;
            }
            return Ok(n);
        }
        if !self.has_block_map(ino)? {
            return Ok(0);
        }
        let map = self.load_map(ino)?;
        let end = offset + n;
        let mut pos = offset;
        while pos < end {
            let l = pos / bs;
            let within = pos % bs;
            let dst = (pos - offset) as usize;
            match map.lookup(l) {
                Some((p, uninit, rem)) => {
                    let chunk = u64::min(rem * bs - within, end - pos) as usize;
                    if uninit {
                        buf[dst..dst + chunk].fill(0);
                    } else {
                        self.img
                            .read_at(p * bs + within, &mut buf[dst..dst + chunk])?;
                    }
                    pos += chunk as u64;
                }
                None => {
                    let next = map.next_mapped(l).map(|x| x * bs).unwrap_or(end);
                    let stop = u64::min(next.max(pos + 1), end);
                    buf[dst..(stop - offset) as usize].fill(0);
                    pos = stop;
                }
            }
        }
        Ok(n)
    }

    /// Set LARGE_FILE when a file reaches 2 GiB.
    fn note_size(&mut self, size: u64) {
        if size >= 1 << 31 && !self.sb.has_ro_compat(RO_COMPAT_LARGE_FILE) {
            let f = self.sb.u32(SB_FEATURE_RO_COMPAT) | RO_COMPAT_LARGE_FILE;
            self.sb.set_u32(SB_FEATURE_RO_COMPAT, f);
            self.sb_dirty = true;
            self.features_changed = true;
        }
    }

    /// Largest file size representable by the inode's mapping.
    fn max_file_size(&mut self, ino: u64) -> io::Result<u64> {
        let bs = self.bs;
        if self.sb.rev_level() == 0 {
            // Revision 0 has no feature flags, so no LARGE_FILE either.
            return Ok((1u64 << 31) - 1);
        }
        if self.inode(ino)?.has_flag(EXTENTS_FL) {
            Ok((1u64 << 32) * bs - bs)
        } else {
            let p = bs / 4;
            let blocks = u64::min(12 + p + p * p + p * p * p, 1 << 32);
            Ok(blocks * bs)
        }
    }

    /// Zero bytes `[from, to)` of the file block `l` if it is mapped and
    /// initialized.
    fn zero_in_block(&mut self, map: &FileMap, l: u64, from: u64, to: u64) -> io::Result<()> {
        if from >= to {
            return Ok(());
        }
        if let Some((p, false, _)) = map.lookup(l) {
            self.img.zero(p * self.bs + from, to - from)?;
        }
        Ok(())
    }

    /// Write `data` at byte `offset` of the physical range that maps the
    /// logical blocks `[l, l + count)` starting at `p`. Partial edge blocks
    /// are zeroed first when `fresh`.
    fn write_run(
        &mut self,
        p: u64,
        l: u64,
        count: u64,
        offset: u64,
        data: &[u8],
        fresh: bool,
    ) -> io::Result<()> {
        let bs = self.bs;
        let end = offset + data.len() as u64;
        let start = u64::max(offset, l * bs);
        let stop = u64::min(end, (l + count) * bs);
        if fresh {
            if !start.is_multiple_of(bs) {
                self.img.zero(p * bs, bs)?;
            }
            if !stop.is_multiple_of(bs) && (stop / bs != start / bs || start.is_multiple_of(bs)) {
                self.img.zero((p + (stop / bs - l)) * bs, bs)?;
            }
        }
        if start < stop {
            let src = &data[(start - offset) as usize..(stop - offset) as usize];
            self.img.write_at(p * bs + (start - l * bs), src)?;
        }
        Ok(())
    }

    /// Store a modified map; if that fails, release the data blocks that
    /// were allocated for it.
    fn commit_map(
        &mut self,
        ino: u64,
        old_meta: &[u64],
        map: FileMap,
        fresh: &[(u64, u64)],
    ) -> io::Result<()> {
        if let Err(e) = self.store_map(ino, old_meta, map) {
            for &(p, len) in fresh {
                let _ = self.free_blocks(p, len);
            }
            return Err(e);
        }
        Ok(())
    }

    /// Write data into the blocks of `ino`, allocating as needed. Works for
    /// regular files and slow symlinks.
    fn write_data(&mut self, ino: u64, offset: u64, data: &[u8]) -> io::Result<u64> {
        if data.is_empty() {
            return Ok(0);
        }
        if self.inode(ino)?.has_flag(INLINE_DATA_FL) {
            return Err(unsupported_inline());
        }
        let bs = self.bs;
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::FileTooLarge, "file offset overflow"))?;
        if end > self.max_file_size(ino)? {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "file is too large for this file system",
            ));
        }
        let old_size = self.inode(ino)?.size();
        let mut map = self.load_map(ino)?;
        let old_meta = map.meta.clone();
        if offset > old_size && old_size % bs != 0 {
            let l = old_size / bs;
            self.zero_in_block(&map, l, old_size % bs, bs)?;
        }
        let mut changed = false;
        let mut fresh = Vec::new();
        let res = self.write_blocks(ino, &mut map, offset, data, &mut changed, &mut fresh);
        if changed {
            self.commit_map(ino, &old_meta, map, &fresh)?;
        }
        res?;
        if end > old_size {
            self.inode_mut(ino)?.put_size(end);
            self.note_size(end);
        }
        Ok(data.len() as u64)
    }

    fn write_blocks(
        &mut self,
        ino: u64,
        map: &mut FileMap,
        offset: u64,
        data: &[u8],
        changed: &mut bool,
        fresh: &mut Vec<(u64, u64)>,
    ) -> io::Result<()> {
        let bs = self.bs;
        let end = offset + data.len() as u64;
        let first = offset / bs;
        let last = (end - 1) / bs;
        let mut l = first;
        while l <= last {
            match map.lookup(l) {
                Some((p, uninit, rem)) => {
                    let count = u64::min(rem, last - l + 1);
                    self.write_run(p, l, count, offset, data, uninit)?;
                    if uninit {
                        map.set_init(l, count);
                        *changed = true;
                    }
                    l += count;
                }
                None => {
                    let next = map.next_mapped(l).unwrap_or(u64::MAX);
                    let count = u64::min(next, last + 1) - l;
                    let goal = map.goal_for(l).unwrap_or_else(|| self.inode_goal(ino));
                    let runs = self.alloc_blocks(goal, count)?;
                    let mut ll = l;
                    for (p, len) in runs {
                        map.insert(Run {
                            lblk: ll,
                            pblk: p,
                            len,
                            uninit: false,
                        });
                        fresh.push((p, len));
                        *changed = true;
                        self.write_run(p, ll, len, offset, data, true)?;
                        ll += len;
                    }
                    l += count;
                }
            }
        }
        Ok(())
    }

    pub(super) fn do_write_file(&mut self, ino: u64, offset: u64, buf: &[u8]) -> io::Result<u64> {
        self.check_writable()?;
        let i = self.inode(ino)?;
        if i.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                "cannot write to a directory",
            ));
        }
        if !i.is_reg() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "can only write data to regular files",
            ));
        }
        self.write_data(ino, offset, buf)
    }

    pub(super) fn do_truncate(&mut self, ino: u64, size: u64) -> io::Result<u64> {
        self.check_writable()?;
        let bs = self.bs;
        let i = self.inode(ino)?;
        if i.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                "cannot truncate a directory",
            ));
        }
        if !i.is_reg() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "can only truncate regular files",
            ));
        }
        let old = i.size();
        if i.has_flag(INLINE_DATA_FL) {
            if size == old {
                return Ok(size);
            }
            return Err(unsupported_inline());
        }
        let uses_extents = i.has_flag(EXTENTS_FL);
        if size > self.max_file_size(ino)? {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "file is too large for this file system",
            ));
        }
        let mut map = self.load_map(ino)?;
        let old_meta = map.meta.clone();
        if size < old {
            let keep = size.div_ceil(bs);
            let freed = map.remove_from(keep);
            if !freed.is_empty() {
                for (p, len) in freed {
                    self.free_blocks(p, len)?;
                }
                self.store_map(ino, &old_meta, map.clone())?;
            }
            if !size.is_multiple_of(bs) {
                self.zero_in_block(&map, size / bs, size % bs, bs)?;
            }
        } else if size > old {
            if old % bs != 0 {
                self.zero_in_block(&map, old / bs, old % bs, bs)?;
            }
            let first = old.div_ceil(bs);
            let stop = size.div_ceil(bs);
            let mut l = first;
            let mut changed = false;
            let mut fresh = Vec::new();
            let mut res = Ok(());
            while l < stop {
                if let Some((_, _, rem)) = map.lookup(l) {
                    l += rem;
                    continue;
                }
                let next = map.next_mapped(l).unwrap_or(u64::MAX);
                let count = u64::min(next, stop) - l;
                let goal = map.goal_for(l).unwrap_or_else(|| self.inode_goal(ino));
                let runs = match self.alloc_blocks(goal, count) {
                    Ok(r) => r,
                    Err(e) => {
                        res = Err(e);
                        break;
                    }
                };
                let mut ll = l;
                for (p, len) in runs {
                    if !uses_extents {
                        self.img.zero(p * bs, len * bs)?;
                    }
                    map.insert(Run {
                        lblk: ll,
                        pblk: p,
                        len,
                        uninit: uses_extents,
                    });
                    fresh.push((p, len));
                    changed = true;
                    ll += len;
                }
                l += count;
            }
            if changed {
                self.commit_map(ino, &old_meta, map, &fresh)?;
            }
            res?;
            self.note_size(size);
        }
        self.inode_mut(ino)?.put_size(size);
        Ok(size)
    }

    pub(super) fn do_read_symlink(&mut self, ino: u64) -> io::Result<String> {
        let i = self.inode(ino)?;
        if !i.is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("inode {} is not a symbolic link", ino),
            ));
        }
        let size = i.size();
        if size > 65536 {
            return Err(super::corrupt(format!(
                "ext: symbolic link {} is too long",
                ino
            )));
        }
        let mut buf = vec![0u8; size as usize];
        let n = self.do_read_file(ino, 0, &mut buf)? as usize;
        buf.truncate(n);
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }

    pub(super) fn do_write_symlink(&mut self, ino: u64, target: &str) -> io::Result<u64> {
        self.check_writable()?;
        let bs = self.bs;
        let is_64 = self.is_64bit;
        let i = self.inode(ino)?;
        if !i.is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("inode {} is not a symbolic link", ino),
            ));
        }
        if i.has_flag(INLINE_DATA_FL) {
            return Err(unsupported_inline());
        }
        let t = target.as_bytes();
        if t.is_empty() || t.len() as u64 >= bs {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("symbolic link target must be 1 to {} bytes long", bs - 1),
            ));
        }
        // Drop the old target.
        if self.has_block_map(ino)? {
            let map = self.load_map(ino)?;
            for r in &map.runs {
                self.free_blocks(r.pblk, r.len)?;
            }
            self.store_map(ino, &map.meta, FileMap::default())?;
        }
        self.maps.remove(&ino);
        let has_extents = self.has_extents;
        let i = self.inode_mut(ino)?;
        let acl = if i.file_acl(is_64) != 0 { bs / 512 } else { 0 };
        i.put_u32(I_BLOCKS_LO, acl as u32);
        i.put_u16(I_BLOCKS_HI, 0);
        let mut ib = [0u8; I_BLOCK_LEN];
        if t.len() < I_BLOCK_LEN {
            ib[..t.len()].copy_from_slice(t);
            let f = i.flags() & !EXTENTS_FL;
            i.set_flags(f);
            i.set_i_block(&ib);
            i.put_size(t.len() as u64);
            return Ok(t.len() as u64);
        }
        let mut f = i.flags() & !EXTENTS_FL;
        if has_extents {
            f |= EXTENTS_FL;
            le::put_u16(&mut ib, 0, EXT_MAGIC_EXTENT);
            le::put_u16(&mut ib, 4, 4);
        }
        i.set_flags(f);
        i.set_i_block(&ib);
        i.put_size(0);
        self.write_data(ino, 0, t)?;
        Ok(t.len() as u64)
    }
}
