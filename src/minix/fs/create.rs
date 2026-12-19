//! Minix 3 Directory and Node Creation Routines
//!
//! Directories are arrays of 64-byte [`DirEntry`] slots spread over the
//! directory's zones. A slot whose inode is 0 is free. The directory size is
//! the byte extent of the used slots, as in Minix itself.
//!
//! © Stephen Marz
//! 8 June 2026
use crate::fs::{FileSystem, FileType, InodeOperations, NewAttr};
use crate::minix::{
    MinixFileSystem, consts, consts::DIR_ENTRY_BYTES, direntry::DirEntry, inode::Inode,
};
use std::io::{self, Error, ErrorKind};

/// The location of a directory entry.
pub struct Slot {
    /// The zone holding the entry.
    pub zone: u64,
    /// Byte offset of the entry inside the zone.
    pub offset: usize,
    /// Byte offset of the entry inside the directory.
    pub logical: u64,
    pub inode: u64,
    pub name: String,
}

impl MinixFileSystem {
    /// Make sure `ino` is a directory.
    pub(crate) fn require_dir(&self, ino: u64) -> io::Result<()> {
        if !self.inode_ref(ino)?.is_dir() {
            return Err(Error::new(
                ErrorKind::NotADirectory,
                format!("inode {} is not a directory", ino),
            ));
        }
        Ok(())
    }

    /// Visit every slot (used and free) of a directory.
    pub(crate) fn dir_slots(&mut self, dir: u64) -> io::Result<Vec<Slot>> {
        self.require_dir(dir)?;
        let bsize = self.superblock.block_size as usize;
        let zones = self.zone_list(dir)?;
        let mut data = vec![0u8; bsize];
        let mut out = Vec::new();
        for (i, &zone) in zones.iter().enumerate() {
            self.read_zone(zone, &mut data)?;
            for off in (0..bsize).step_by(DIR_ENTRY_BYTES as usize) {
                let Some(d) = DirEntry::from_bytes(&data[off..]) else {
                    continue;
                };
                out.push(Slot {
                    zone,
                    offset: off,
                    logical: (i * bsize + off) as u64,
                    inode: d.inode as u64,
                    name: d.name(),
                });
            }
        }
        Ok(out)
    }

    /// Find the used slot called `name` in `dir`.
    pub(crate) fn find_slot(&mut self, dir: u64, name: &str) -> io::Result<Slot> {
        self.dir_slots(dir)?
            .into_iter()
            .find(|s| s.inode != 0 && s.name == name)
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::NotFound,
                    format!("{}: No such file or directory.", name),
                )
            })
    }

    /// Overwrite the entry at `slot` with (`inode`, `name`).
    fn write_slot(&mut self, slot: &Slot, inode: u64, name: &str) -> io::Result<()> {
        let bsize = self.superblock.block_size as usize;
        let mut data = vec![0u8; bsize];
        self.read_zone(slot.zone, &mut data)?;
        let entry = DirEntry::new(inode as u32, name);
        data[slot.offset..slot.offset + DIR_ENTRY_BYTES as usize].copy_from_slice(entry.as_bytes());
        self.write_zone(slot.zone, &data)
    }

    fn touch_dir(&mut self, dir: u64, time: u64) -> io::Result<()> {
        let inode = self.inode_mut_ref(dir)?;
        inode.mtime = time as u32;
        inode.ctime = time as u32;
        Ok(())
    }

    /// Add the entry (`name` → `inode`) to `dir`, growing the directory if no
    /// free slot is available.
    pub(crate) fn add_dentry(&mut self, dir: u64, name: &str, inode: u64) -> io::Result<()> {
        validate_name(name)?;
        let slots = self.dir_slots(dir)?;
        if slots.iter().any(|s| s.inode != 0 && s.name == name) {
            return Err(Error::new(
                ErrorKind::AlreadyExists,
                format!("{}: File exists.", name),
            ));
        }
        let entry_size = DIR_ENTRY_BYTES;
        if let Some(slot) = slots.iter().find(|s| s.inode == 0) {
            self.write_slot(slot, inode, name)?;
            let end = slot.logical + entry_size;
            let dinode = self.inode_mut_ref(dir)?;
            if (dinode.size as u64) < end {
                dinode.size = end as u32;
            }
            return Ok(());
        }
        // No free slot: append a zone. The directory's size is first set to
        // exactly cover its existing zones so truncate() appends after them.
        let bsize = self.superblock.block_size as u64;
        let extent = (slots.len() as u64 * entry_size).div_ceil(bsize) * bsize;
        self.inode_mut_ref(dir)?.size = extent as u32;
        self.truncate(dir, extent + entry_size)?;
        let entry = DirEntry::new(inode as u32, name);
        self.write_file(dir, extent, entry.as_bytes())?;
        Ok(())
    }

    /// Clear the entry called `name` in `dir` and return its inode number.
    pub(crate) fn remove_dentry(&mut self, dir: u64, name: &str) -> io::Result<u64> {
        let slot = self.find_slot(dir, name)?;
        self.write_slot(&slot, 0, "")?;
        Ok(slot.inode)
    }

    /// Point the `..` entry of directory `dir` at `parent`.
    pub(crate) fn set_dotdot(&mut self, dir: u64, parent: u64) -> io::Result<()> {
        let slot = self.find_slot(dir, "..")?;
        self.write_slot(&slot, parent, "..")
    }

    /// Allocate an inode and initialize it from `attr`.
    fn alloc_inode(&mut self, ftype: FileType, attr: &NewAttr) -> io::Result<u64> {
        let ino = match self.imap.take_next() {
            Some(i) if i > 0 => i as u64,
            _ => {
                return Err(Error::new(
                    ErrorKind::StorageFull,
                    "no inodes left to allocate",
                ));
            }
        };
        let type_bits: u16 = ftype.into();
        let time = attr.time as u32;
        let inode = self.inode_mut_ref(ino)?;
        *inode = Inode {
            mode: type_bits | (attr.mode & 0o7777),
            nlinks: 1,
            uid: attr.uid as u16,
            gid: attr.gid as u16,
            size: 0,
            atime: time,
            mtime: time,
            ctime: time,
            zones: [0; consts::NUM_ZONE_POINTERS],
        };
        Ok(ino)
    }

    /// Return an inode to the inode bitmap and clear it.
    pub(crate) fn free_inode(&mut self, ino: u64) -> io::Result<()> {
        *self.inode_mut_ref(ino)? = Inode::default();
        self.imap.clear(ino as usize)
    }

    pub(crate) fn create_node(
        &mut self,
        dir: u64,
        name: &str,
        ftype: FileType,
        attr: &NewAttr,
    ) -> io::Result<u64> {
        validate_name(name)?;
        self.require_dir(dir)?;
        if self.find_slot(dir, name).is_ok() {
            return Err(Error::new(
                ErrorKind::AlreadyExists,
                format!("{}: File exists.", name),
            ));
        }
        if ftype == FileType::Invalid {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!("invalid file type: {:?}", ftype),
            ));
        }
        let ino = self.alloc_inode(ftype, attr)?;
        if let Err(e) = self.init_node(ino, dir, ftype, attr) {
            let _ = self.free_all_zones(ino);
            let _ = self.free_inode(ino);
            return Err(e);
        }
        if let Err(e) = self.add_dentry(dir, name, ino) {
            let _ = self.free_all_zones(ino);
            let _ = self.free_inode(ino);
            return Err(e);
        }
        if ftype == FileType::Directory {
            // The new directory's ".." is a link to the parent.
            let parent = self.inode_mut_ref(dir)?;
            parent.nlinks = parent.nlinks.saturating_add(1);
        }
        self.touch_dir(dir, attr.time)?;
        Ok(ino)
    }

    /// Type-specific initialization of a freshly allocated inode.
    fn init_node(&mut self, ino: u64, dir: u64, ftype: FileType, attr: &NewAttr) -> io::Result<()> {
        match ftype {
            FileType::Directory => {
                // A directory starts with "." and "..", and has two links:
                // its entry in the parent and its own ".".
                let zone = self.alloc_zone()?;
                let bsize = self.superblock.block_size as usize;
                let mut data = vec![0u8; bsize];
                let dot = DirEntry::new(ino as u32, ".");
                let dotdot = DirEntry::new(dir as u32, "..");
                let n = DIR_ENTRY_BYTES as usize;
                data[..n].copy_from_slice(dot.as_bytes());
                data[n..2 * n].copy_from_slice(dotdot.as_bytes());
                self.write_zone(zone, &data)?;
                let inode = self.inode_mut_ref(ino)?;
                inode.zones[0] = zone as u32;
                inode.size = 2 * DIR_ENTRY_BYTES as u32;
                inode.nlinks = 2;
            }
            FileType::BlockDevice | FileType::CharacterDevice => {
                // Minix packs the device number into zone 0:
                // bits 15..8 = major, bits 7..0 = minor.
                self.inode_mut_ref(ino)?
                    .set_node(attr.rdev.0, attr.rdev.1);
            }
            _ => {}
        }
        Ok(())
    }

    pub(crate) fn do_unlink(&mut self, dir: u64, name: &str) -> io::Result<()> {
        if name == "." || name == ".." {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!("cannot remove '{}'", name),
            ));
        }
        let slot = self.find_slot(dir, name)?;
        let ino = slot.inode;
        let is_dir = self.inode_ref(ino)?.is_dir();
        if is_dir && !self.read_dir(ino)?.is_empty() {
            return Err(Error::new(
                ErrorKind::DirectoryNotEmpty,
                format!("{}: Directory not empty.", name),
            ));
        }
        self.write_slot(&slot, 0, "")?;
        let now = chrono::Local::now().timestamp() as u64;
        self.touch_dir(dir, now)?;

        let remaining = if is_dir {
            // The directory's ".." no longer links to the parent, and the
            // directory itself goes away regardless of its "." link.
            let parent = self.inode_mut_ref(dir)?;
            parent.nlinks = parent.nlinks.saturating_sub(1);
            0
        }
        else {
            let inode = self.inode_mut_ref(ino)?;
            inode.nlinks = inode.nlinks.saturating_sub(1);
            inode.ctime = now as u32;
            inode.nlinks
        };
        if remaining == 0 {
            let has_zones = {
                let inode = self.inode_ref(ino)?;
                inode.is_dir() || inode.is_regular() || inode.is_symlink()
            };
            if has_zones {
                self.free_all_zones(ino)?;
            }
            self.free_inode(ino)?;
        }
        Ok(())
    }

    pub(crate) fn do_link(&mut self, dir: u64, name: &str, ino: u64) -> io::Result<()> {
        if self.inode_ref(ino)?.is_dir() {
            return Err(Error::new(
                ErrorKind::IsADirectory,
                "hard links to directories are not allowed",
            ));
        }
        self.require_dir(dir)?;
        self.add_dentry(dir, name, ino)?;
        let now = chrono::Local::now().timestamp() as u32;
        let inode = self.inode_mut_ref(ino)?;
        inode.nlinks = inode.nlinks.saturating_add(1);
        inode.ctime = now;
        self.touch_dir(dir, now as u64)
    }

    pub(crate) fn do_rename(
        &mut self,
        src_dir: u64,
        src_name: &str,
        dst_dir: u64,
        dst_name: &str,
    ) -> io::Result<()> {
        if [src_name, dst_name].iter().any(|n| *n == "." || *n == "..") {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "cannot rename '.' or '..'",
            ));
        }
        self.require_dir(dst_dir)?;
        let ino = self.find_slot(src_dir, src_name)?.inode;
        if self.find_slot(dst_dir, dst_name).is_ok() {
            return Err(Error::new(
                ErrorKind::AlreadyExists,
                format!("{}: File exists.", dst_name),
            ));
        }
        let is_dir = self.inode_ref(ino)?.is_dir();
        if is_dir && self.is_ancestor(ino, dst_dir)? {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "cannot move a directory into itself",
            ));
        }
        self.add_dentry(dst_dir, dst_name, ino)?;
        self.remove_dentry(src_dir, src_name)?;
        let now = chrono::Local::now().timestamp() as u64;
        self.touch_dir(src_dir, now)?;
        self.touch_dir(dst_dir, now)?;
        if is_dir && src_dir != dst_dir {
            self.set_dotdot(ino, dst_dir)?;
            let old = self.inode_mut_ref(src_dir)?;
            old.nlinks = old.nlinks.saturating_sub(1);
            let new = self.inode_mut_ref(dst_dir)?;
            new.nlinks = new.nlinks.saturating_add(1);
        }
        Ok(())
    }

    /// Whether directory `ancestor` is `dir` or one of its ancestors.
    fn is_ancestor(&mut self, ancestor: u64, mut dir: u64) -> io::Result<bool> {
        let root = consts::ROOT_INODE;
        // Bound the walk so a corrupt ".." cycle cannot loop forever.
        for _ in 0..=self.superblock.num_inodes {
            if dir == ancestor {
                return Ok(true);
            }
            if dir == root {
                return Ok(false);
            }
            dir = self.find_slot(dir, "..")?.inode;
        }
        Ok(false)
    }
}

/// Make sure a name can be stored in a Minix directory entry.
fn validate_name(name: &str) -> io::Result<()> {
    if name.is_empty() || name.contains('/') || name.contains('\0') {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!("'{}': invalid file name", name),
        ));
    }
    if name.len() > consts::DIR_ENTRY_NAME_SIZE {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!(
                "filename {} is too long. Max length is {}",
                name,
                consts::DIR_ENTRY_NAME_SIZE
            ),
        ));
    }
    Ok(())
}
