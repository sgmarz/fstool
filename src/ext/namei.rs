//! Ext2/3/4 Namespace Operations
//!
//! Creating, linking, unlinking, and renaming, plus freeing inodes.
//!
//! © Stephen Marz
//! 19 December 2026
use super::{
    ExtFs,
    consts::*,
    dir::{check_name, ft_code},
    map::{FileMap, Run},
    now,
};
use crate::{
    filetype::FileType,
    fs::{InodeOperations, NewAttr},
    image::le,
};
use std::io;

impl ExtFs {
    /// Increment the link count of directory `dir` for a new subdirectory.
    fn inc_dir_links(&mut self, dir: u64) -> io::Result<()> {
        let dir_nlink = self.dir_nlink;
        let i = self.inode_mut(dir)?;
        let n = i.links() as u32;
        let new = if dir_nlink && (n == 1 || n + 1 > LINK_MAX) {
            1
        } else {
            n + 1
        };
        i.set_nlinks(new);
        Ok(())
    }

    /// Fail if `dir` cannot take another subdirectory.
    fn check_dir_link_room(&mut self, dir: u64) -> io::Result<()> {
        let n = self.inode(dir)?.links() as u32;
        if !self.dir_nlink && n >= LINK_MAX {
            return Err(io::Error::new(
                io::ErrorKind::TooManyLinks,
                "too many subdirectories",
            ));
        }
        Ok(())
    }

    /// Decrement the link count of `dir` after a subdirectory went away.
    fn dec_dir_links(&mut self, dir: u64) -> io::Result<()> {
        let n = self.inode(dir)?.links() as u32;
        let new = if n == 1 && self.dir_nlink {
            // The count had overflowed; recount.
            let mut subdirs = 0u32;
            for e in self.dir_entries(dir)? {
                if e.name != b"."
                    && e.name != b".."
                    && self.entry_ftype(e.ino, e.ftype) == FileType::Directory
                {
                    subdirs += 1;
                }
            }
            if subdirs + 2 > LINK_MAX {
                1
            } else {
                subdirs + 2
            }
        } else if n > 2 {
            n - 1
        } else {
            n
        };
        self.inode_mut(dir)?.set_nlinks(new);
        Ok(())
    }

    /// Set mtime and ctime of a directory to now.
    fn touch_dir(&mut self, dir: u64) -> io::Result<()> {
        let t = now();
        let i = self.inode_mut(dir)?;
        i.set_mtime(t);
        i.set_ctime(t);
        Ok(())
    }

    /// The `i_extra_isize` for new inodes.
    fn new_extra_isize(&self) -> u16 {
        let max = (self.inode_size - GOOD_OLD_INODE_SIZE) as u16;
        let want = self.sb.u16(SB_WANT_EXTRA_ISIZE);
        let v = if self.sb.has_ro_compat(RO_COMPAT_EXTRA_ISIZE) && want >= 4 {
            want
        } else {
            32
        };
        u16::min(v, max) & !3
    }

    /// Fill in a freshly claimed (zeroed) inode.
    pub(super) fn init_inode(
        &mut self,
        ino: u64,
        ftype: FileType,
        attr: &NewAttr,
    ) -> io::Result<()> {
        let generation = self.new_generation();
        let extra = if self.inode_size > GOOD_OLD_INODE_SIZE {
            self.new_extra_isize()
        } else {
            0
        };
        let extents = self.has_extents && matches!(ftype, FileType::Regular | FileType::Directory);
        let i = self.inode_mut(ino)?;
        if extra > 0 {
            i.put_u16(I_EXTRA_ISIZE, extra);
        }
        let bits: u16 = ftype.into();
        i.put_u16(I_MODE, bits | (attr.mode & 0o7777));
        i.set_uid(attr.uid);
        i.set_gid(attr.gid);
        i.set_atime(attr.time);
        i.set_mtime(attr.time);
        i.set_ctime(attr.time);
        i.set_crtime(attr.time);
        i.set_nlinks(if ftype == FileType::Directory { 2 } else { 1 });
        i.put_u32(I_GENERATION, generation);
        if extents {
            i.set_flags(EXTENTS_FL);
            let mut ib = [0u8; I_BLOCK_LEN];
            le::put_u16(&mut ib, 0, EXT_MAGIC_EXTENT);
            le::put_u16(&mut ib, 4, 4);
            i.set_i_block(&ib);
        }
        if matches!(ftype, FileType::BlockDevice | FileType::CharacterDevice) {
            i.set_node(attr.rdev.0, attr.rdev.1);
        }
        Ok(())
    }

    /// Give a new directory inode its first block with `.` and `..`.
    pub(super) fn init_dir_block(&mut self, ino: u64, parent: u64) -> io::Result<()> {
        let goal = self.inode_goal(ino);
        let blk = self.alloc_block(goal)?;
        let mut buf =
            self.format_dir_block(&[(b".", ino as u32, FT_DIR), (b"..", parent as u32, FT_DIR)]);
        let map = FileMap {
            runs: vec![Run {
                lblk: 0,
                pblk: blk,
                len: 1,
                uninit: false,
            }],
            meta: Vec::new(),
        };
        if let Err(e) = self.store_map(ino, &[], map) {
            let _ = self.free_blocks(blk, 1);
            return Err(e);
        }
        let bs = self.bs;
        self.inode_mut(ino)?.put_size(bs);
        self.write_dir_block(ino, blk, &mut buf, false)
    }

    pub(super) fn do_create(
        &mut self,
        dir: u64,
        name: &str,
        ftype: FileType,
        attr: &NewAttr,
    ) -> io::Result<u64> {
        self.check_writable()?;
        check_name(name)?;
        self.check_dir_insertable(dir)?;
        if ftype == FileType::Invalid {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid file type",
            ));
        }
        if self.dir_lookup(dir, name.as_bytes())?.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{}: File exists.", name),
            ));
        }
        let is_dir = ftype == FileType::Directory;
        if is_dir {
            self.check_dir_link_room(dir)?;
        }
        let ino = self.alloc_inode(dir, is_dir)?;
        let res = (|| {
            self.init_inode(ino, ftype, attr)?;
            if is_dir {
                self.init_dir_block(ino, dir)?;
            }
            self.dir_add(dir, name.as_bytes(), ino, ft_code(ftype))
        })();
        if let Err(e) = res {
            let _ = self.free_inode(ino);
            return Err(e);
        }
        if is_dir {
            self.inc_dir_links(dir)?;
        }
        self.touch_dir(dir)?;
        Ok(ino)
    }

    pub(super) fn do_link(&mut self, dir: u64, name: &str, ino: u64) -> io::Result<()> {
        self.check_writable()?;
        check_name(name)?;
        self.check_dir_insertable(dir)?;
        let i = self.inode(ino)?;
        if i.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                "hard links to directories are not allowed",
            ));
        }
        if i.links() == 0 {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("inode {} is not in use", ino),
            ));
        }
        if i.links() as u32 >= LINK_MAX {
            return Err(io::Error::new(
                io::ErrorKind::TooManyLinks,
                "too many links",
            ));
        }
        let ft = ft_code(i.get_file_type());
        if self.dir_lookup(dir, name.as_bytes())?.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{}: File exists.", name),
            ));
        }
        self.dir_add(dir, name.as_bytes(), ino, ft)?;
        let t = now();
        let i = self.inode_mut(ino)?;
        let n = i.links() as u32 + 1;
        i.set_nlinks(n);
        i.set_ctime(t);
        self.touch_dir(dir)
    }

    pub(super) fn do_unlink(&mut self, dir: u64, name: &str) -> io::Result<()> {
        self.check_writable()?;
        if name == "." || name == ".." {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("cannot remove '{}'", name),
            ));
        }
        self.check_dir(dir)?;
        let ino = self.dir_lookup(dir, name.as_bytes())?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("{}: No such file or directory.", name),
            )
        })?;
        let is_dir = self.inode(ino)?.is_dir();
        if is_dir {
            let has_children = self
                .dir_entries(ino)?
                .iter()
                .any(|e| e.name != b"." && e.name != b"..");
            if has_children {
                return Err(io::Error::new(
                    io::ErrorKind::DirectoryNotEmpty,
                    format!("{}: Directory not empty.", name),
                ));
            }
        }
        self.dir_remove(dir, name.as_bytes())?;
        if is_dir {
            self.free_inode(ino)?;
            self.dec_dir_links(dir)?;
        } else {
            let t = now();
            let i = self.inode_mut(ino)?;
            let n = (i.links() as u32).saturating_sub(1);
            i.set_nlinks(n);
            i.set_ctime(t);
            if n == 0 {
                self.free_inode(ino)?;
            }
        }
        self.touch_dir(dir)
    }

    /// Whether `ancestor` is `dir` or one of its parents.
    fn is_ancestor(&mut self, ancestor: u64, dir: u64) -> io::Result<bool> {
        let mut cur = dir;
        for _ in 0..4096 {
            if cur == ancestor {
                return Ok(true);
            }
            if cur == ROOT_INO {
                return Ok(false);
            }
            let parent = self.dir_lookup(cur, b"..")?.unwrap_or(ROOT_INO);
            if parent == cur {
                return Ok(false);
            }
            cur = parent;
        }
        Err(super::corrupt(
            "ext: directory hierarchy is too deep or cyclic",
        ))
    }

    pub(super) fn do_rename(
        &mut self,
        src_dir: u64,
        src_name: &str,
        dst_dir: u64,
        dst_name: &str,
    ) -> io::Result<()> {
        self.check_writable()?;
        if src_name == "." || src_name == ".." {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("cannot rename '{}'", src_name),
            ));
        }
        check_name(dst_name)?;
        self.check_dir(src_dir)?;
        self.check_dir_insertable(dst_dir)?;
        if self.inode(src_dir)?.has_flag(INLINE_DATA_FL) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "inline-data directories are read-only in fstool",
            ));
        }
        let ino = self
            .dir_lookup(src_dir, src_name.as_bytes())?
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("{}: No such file or directory.", src_name),
                )
            })?;
        if self.dir_lookup(dst_dir, dst_name.as_bytes())?.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{}: File exists.", dst_name),
            ));
        }
        let i = self.inode(ino)?;
        let is_dir = i.is_dir();
        let ft = ft_code(i.get_file_type());
        let moving_dir = is_dir && src_dir != dst_dir;
        if moving_dir {
            if self.is_ancestor(ino, dst_dir)? {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "cannot move a directory into itself",
                ));
            }
            self.check_dir_link_room(dst_dir)?;
        }
        self.dir_add(dst_dir, dst_name.as_bytes(), ino, ft)?;
        if let Err(e) = self.dir_remove(src_dir, src_name.as_bytes()) {
            let _ = self.dir_remove(dst_dir, dst_name.as_bytes());
            return Err(e);
        }
        if moving_dir {
            self.dir_set_dotdot(ino, dst_dir)?;
            self.inc_dir_links(dst_dir)?;
            self.dec_dir_links(src_dir)?;
        }
        let t = now();
        self.inode_mut(ino)?.set_ctime(t);
        self.touch_dir(src_dir)?;
        if dst_dir != src_dir {
            self.touch_dir(dst_dir)?;
        }
        Ok(())
    }

    /// Release an extended attribute block reference.
    fn release_xattr_block(&mut self, blk: u64) -> io::Result<()> {
        if blk < self.first_data_block || blk >= self.blocks_count {
            return Ok(());
        }
        let bs = self.bs as usize;
        let mut buf = self.img.read_vec(blk * self.bs, bs)?;
        if le::u32_at(&buf, 0) != XATTR_MAGIC {
            return Ok(());
        }
        let refs = le::u32_at(&buf, 4);
        if refs > 1 {
            le::put_u32(&mut buf, 4, refs - 1);
            if self.metadata_csum {
                le::put_u32(&mut buf, 0x10, 0);
                let c = super::crc32c(self.csum_seed, &blk.to_le_bytes());
                let c = super::crc32c(c, &buf);
                le::put_u32(&mut buf, 0x10, c);
            }
            self.img.write_at(blk * self.bs, &buf)
        } else {
            self.free_blocks(blk, 1)
        }
    }

    /// Free an inode whose last link is gone, along with its data.
    pub(super) fn free_inode(&mut self, ino: u64) -> io::Result<()> {
        let is_dir = self.inode(ino)?.is_dir();
        if self.has_block_map(ino)? {
            let map = self.load_map(ino)?;
            for r in &map.runs {
                self.free_blocks(r.pblk, r.len)?;
            }
            for &b in &map.meta {
                self.free_blocks(b, 1)?;
            }
        }
        self.maps.remove(&ino);
        let is_64 = self.is_64bit;
        let acl = self.inode(ino)?.file_acl(is_64);
        if acl != 0 {
            self.release_xattr_block(acl)?;
        }
        let t = now();
        let i = self.inode_mut(ino)?;
        i.set_nlinks(0);
        i.set_dtime(t);
        i.put_size(0);
        i.put_u32(I_BLOCKS_LO, 0);
        i.put_u16(I_BLOCKS_HI, 0);
        i.put_u32(I_FILE_ACL_LO, 0);
        i.put_u16(I_FILE_ACL_HI, 0);
        let mut ib = [0u8; I_BLOCK_LEN];
        if i.has_flag(EXTENTS_FL) {
            le::put_u16(&mut ib, 0, EXT_MAGIC_EXTENT);
            le::put_u16(&mut ib, 4, 4);
        }
        i.set_i_block(&ib);
        self.release_inode(ino, is_dir)
    }
}
