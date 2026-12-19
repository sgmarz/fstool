//! MZFAT File System Driver
//!
//! MZFAT is a deliberately small FAT-style file system for teaching. The
//! format is specified in `MZFAT.adoc` at the root of the repository; this
//! driver follows the algorithms described there.
//!
//! An image is three regions, all measured in blocks:
//!
//! ```text
//! block 0          blocks 1 ..= fat_blocks      the rest
//! +------------+---------------------------+--------------------------+
//! | superblock |  FAT (one u32 per block)  |  data (files, dirs)      |
//! +------------+---------------------------+--------------------------+
//! ```
//!
//! MZFAT has no inodes: all metadata lives in the 64-byte directory entry.
//! fstool needs a number for every file, so this driver uses the location of
//! the entry: `ino = byte offset of the entry / 64`. The root's entry is
//! stored in the superblock at byte 64, so the root is inode 1.
//!
//! The FAT is loaded into memory when the image is opened and written back
//! by [`FileSystem::sync`]. Every other change goes through [`Image`], which
//! keeps it in memory until the image is saved.
//!
//! © Stephen Marz
//! 19 December 2026
mod disk;
mod mkfs;

use crate::{
    fs::{
        AllocationData, DirEntry, FileSystem, FileType, FsDriver, FsStats, InodeOperations, NewAttr,
    },
    image::Image,
};
use disk::{
    ENTRY_SIZE, Entry, FAT_END, FAT_FREE, NAME_MAX, ROOT_ENTRY_OFFSET, SYMLINK_MAX, Superblock,
    kind,
};
use std::{
    collections::HashMap,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    time::{SystemTime, UNIX_EPOCH},
};

/// The inode number of the root directory (its entry is at byte 64).
const ROOT_INO: u64 = ROOT_ENTRY_OFFSET / ENTRY_SIZE as u64;

/// The MZFAT driver plug-in.
pub struct MzfatDriver;

/// The single instance of the MZFAT driver, for the driver registry.
pub static DRIVER: MzfatDriver = MzfatDriver;

impl FsDriver for MzfatDriver {
    fn name(&self) -> &'static str {
        "mzfat"
    }

    fn description(&self) -> &'static str {
        "MZFAT teaching file system with UNIX file types (see MZFAT.adoc)"
    }

    fn fs_types(&self) -> &'static [&'static str] {
        &["mzfat"]
    }

    fn probe(&self, image: &mut File) -> io::Result<bool> {
        let mut header = [0u8; 64];
        image.seek(SeekFrom::Start(0))?;
        match image.read_exact(&mut header) {
            Ok(()) => Ok(Superblock::decode(&header).is_ok()),
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn open(&self, image: File, writable: bool) -> io::Result<Box<dyn FileSystem>> {
        Ok(Box::new(MzfatFileSystem::open(image, writable)?))
    }

    fn mkfs(&self, _fs_type: &str, image: &mut File, size: u64) -> io::Result<()> {
        mkfs::format(image, size)
    }
}

fn error(kind: io::ErrorKind, msg: impl Into<String>) -> io::Error {
    io::Error::new(kind, msg.into())
}

fn not_found(name: &str) -> io::Error {
    error(
        io::ErrorKind::NotFound,
        format!("{}: No such file or directory.", name),
    )
}

/// The current time as MZFAT stores it: seconds since 1970, unsigned 32 bits.
fn now() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs().min(u32::MAX as u64) as u32)
        .unwrap_or(0)
}

/// Check that `name` can be stored in a directory entry.
fn validate_name(name: &str) -> io::Result<()> {
    if name.is_empty() || name == "." || name == ".." {
        return Err(error(
            io::ErrorKind::InvalidInput,
            format!("{}: invalid file name.", name),
        ));
    }
    if name.contains('/') || name.contains('\0') {
        return Err(error(
            io::ErrorKind::InvalidInput,
            format!("{}: file names cannot contain '/' or NUL.", name),
        ));
    }
    if name.len() > NAME_MAX {
        return Err(error(
            io::ErrorKind::InvalidInput,
            format!(
                "{}: name too long (MZFAT names are at most {} bytes).",
                name, NAME_MAX
            ),
        ));
    }
    Ok(())
}

pub struct MzfatFileSystem {
    img: Image,
    writable: bool,
    sb: Superblock,
    /// The whole FAT, one entry per block of the volume.
    fat: Vec<u32>,
    fat_dirty: bool,
    /// Number of free data blocks.
    free_blocks: u32,
    /// Where the next block allocation starts looking.
    next_free: u32,
    /// Entries handed out by `get_inode` / `get_inode_mut`. The flag says the
    /// entry may have been modified and must be written back. The cache is
    /// emptied at the start of every other operation, so it never goes stale.
    handed_out: HashMap<u64, (Entry, bool)>,
}

impl MzfatFileSystem {
    pub fn open(file: File, writable: bool) -> io::Result<Self> {
        let mut img = Image::new(file)?;
        let mut header = [0u8; 64];
        img.read_at(0, &mut header)?;
        let sb = Superblock::decode(&header)?;
        let bs = sb.block_size as u64;
        if sb.total_blocks as u64 * bs > img.len() {
            return Err(error(
                io::ErrorKind::InvalidData,
                "MZFAT: the image is smaller than the file system",
            ));
        }

        // The FAT starts at block 1 and holds one u32 per block.
        let raw = img.read_vec(bs, sb.total_blocks as usize * 4)?;
        let fat: Vec<u32> = raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect();
        let free_blocks = (sb.data_start()..sb.total_blocks)
            .filter(|&b| fat[b as usize] == FAT_FREE)
            .count() as u32;

        let mut fs = Self {
            img,
            writable,
            sb,
            fat,
            fat_dirty: false,
            free_blocks,
            next_free: sb.data_start(),
            handed_out: HashMap::new(),
        };
        if !fs.read_entry(ROOT_INO)?.is_dir() {
            return Err(error(
                io::ErrorKind::InvalidData,
                "MZFAT: the root entry is not a directory",
            ));
        }
        Ok(fs)
    }

    fn bs(&self) -> u64 {
        self.sb.block_size as u64
    }

    fn block_offset(&self, block: u32) -> u64 {
        block as u64 * self.bs()
    }

    // ---------------------------------------------------------------------
    // Directory entries
    // ---------------------------------------------------------------------

    fn read_entry(&mut self, ino: u64) -> io::Result<Entry> {
        let mut b = [0u8; ENTRY_SIZE];
        self.img.read_at(ino * ENTRY_SIZE as u64, &mut b)?;
        Ok(Entry::decode(&b))
    }

    fn write_entry(&mut self, ino: u64, e: &Entry) -> io::Result<()> {
        self.img.write_at(ino * ENTRY_SIZE as u64, &e.encode())
    }

    fn clear_entry(&mut self, ino: u64) -> io::Result<()> {
        self.img
            .write_at(ino * ENTRY_SIZE as u64, &[0u8; ENTRY_SIZE])
    }

    /// Read an entry that must be in use (`ino` came from the REPL).
    fn load(&mut self, ino: u64) -> io::Result<Entry> {
        let valid_location = ino == ROOT_INO
            || (ino * ENTRY_SIZE as u64 >= self.block_offset(self.sb.data_start())
                && ino * (ENTRY_SIZE as u64) < self.block_offset(self.sb.total_blocks));
        if !valid_location {
            return Err(error(
                io::ErrorKind::NotFound,
                format!("MZFAT: inode {} does not exist", ino),
            ));
        }
        let e = self.read_entry(ino)?;
        if e.is_free() {
            return Err(error(
                io::ErrorKind::NotFound,
                format!("MZFAT: inode {} is not in use", ino),
            ));
        }
        Ok(e)
    }

    /// Read the entry of `dir`, which must be a directory.
    fn load_dir(&mut self, dir: u64) -> io::Result<Entry> {
        let e = self.load(dir)?;
        if !e.is_dir() {
            return Err(error(
                io::ErrorKind::NotADirectory,
                "Not a directory.",
            ));
        }
        Ok(e)
    }

    /// Write back the entries that `get_inode_mut` handed out.
    fn writeback(&mut self) -> io::Result<()> {
        let handed_out = std::mem::take(&mut self.handed_out);
        for (ino, (e, modified)) in handed_out {
            if modified {
                self.write_entry(ino, &e)?;
            }
        }
        Ok(())
    }

    /// Set a directory's modification and change times to now.
    fn touch(&mut self, ino: u64) -> io::Result<()> {
        let mut e = self.read_entry(ino)?;
        e.mtime = now();
        e.ctime = e.mtime;
        self.write_entry(ino, &e)
    }

    // ---------------------------------------------------------------------
    // The FAT
    // ---------------------------------------------------------------------

    /// The list of blocks starting at `first`. A `first` of 0 is an empty
    /// file.
    fn chain(&self, first: u32) -> io::Result<Vec<u32>> {
        let mut blocks = Vec::new();
        let mut b = first;
        if b == 0 {
            return Ok(blocks);
        }
        loop {
            if b < self.sb.data_start() || b >= self.sb.total_blocks {
                return Err(error(
                    io::ErrorKind::InvalidData,
                    format!("MZFAT: block chain points to invalid block {}", b),
                ));
            }
            if blocks.len() >= self.sb.total_blocks as usize {
                return Err(error(
                    io::ErrorKind::InvalidData,
                    "MZFAT: block chain contains a loop",
                ));
            }
            blocks.push(b);
            match self.fat[b as usize] {
                FAT_END => return Ok(blocks),
                next => b = next,
            }
        }
    }

    /// Allocate one zero-filled block and mark it as the end of a chain.
    fn alloc_block(&mut self) -> io::Result<u32> {
        let (start, end) = (self.sb.data_start(), self.sb.total_blocks);
        let found = (self.next_free..end)
            .chain(start..self.next_free)
            .find(|&b| self.fat[b as usize] == FAT_FREE);
        let Some(b) = found else {
            return Err(error(
                io::ErrorKind::StorageFull,
                "No space left on device.",
            ));
        };
        self.fat[b as usize] = FAT_END;
        self.fat_dirty = true;
        self.free_blocks -= 1;
        self.next_free = b + 1;
        let (off, bs) = (self.block_offset(b), self.bs());
        self.img.zero(off, bs)?;
        Ok(b)
    }

    /// Mark every block of the chain starting at `first` as free.
    fn free_chain(&mut self, first: u32) -> io::Result<()> {
        for b in self.chain(first)? {
            self.fat[b as usize] = FAT_FREE;
            self.free_blocks += 1;
        }
        self.fat_dirty = true;
        Ok(())
    }

    /// Grow or shrink the chain of `e` so that it holds `new_size` bytes,
    /// and set `e.size`. New blocks are zero-filled; when shrinking, the
    /// unused tail of the last block is zeroed so that bytes past the end of
    /// a file always read as zero. The caller writes `e` back.
    fn resize(&mut self, e: &mut Entry, new_size: u64) -> io::Result<()> {
        if new_size > u32::MAX as u64 {
            return Err(error(
                io::ErrorKind::FileTooLarge,
                "File too large (MZFAT files are at most 4 GiB - 1 bytes).",
            ));
        }
        let bs = self.bs();
        let need = new_size.div_ceil(bs) as usize;
        let mut chain = self.chain(e.first_block)?;

        if need > chain.len() {
            if (need - chain.len()) as u64 > self.free_blocks as u64 {
                return Err(error(
                    io::ErrorKind::StorageFull,
                    "No space left on device.",
                ));
            }
            while chain.len() < need {
                let b = self.alloc_block()?;
                match chain.last() {
                    Some(&last) => self.fat[last as usize] = b,
                    None => e.first_block = b,
                }
                chain.push(b);
            }
        }
        else if need < chain.len() {
            if need == 0 {
                self.free_chain(e.first_block)?;
                e.first_block = 0;
            }
            else {
                let last = chain[need - 1];
                let rest = self.fat[last as usize];
                self.fat[last as usize] = FAT_END;
                self.free_chain(rest)?;
            }
            chain.truncate(need);
        }

        if new_size < e.size as u64 && !new_size.is_multiple_of(bs) {
            let last = chain[need - 1];
            let used = new_size % bs;
            self.img.zero(self.block_offset(last) + used, bs - used)?;
        }
        e.size = new_size as u32;
        Ok(())
    }

    // ---------------------------------------------------------------------
    // File data
    // ---------------------------------------------------------------------

    /// Copy file data starting at `offset` into `buf` (which must fit in
    /// the file).
    fn read_data(&mut self, e: &Entry, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let bs = self.bs();
        let chain = self.chain(e.first_block)?;
        let mut done = 0;
        while done < buf.len() {
            let pos = offset + done as u64;
            let block = chain[(pos / bs) as usize];
            let within = pos % bs;
            let n = ((bs - within) as usize).min(buf.len() - done);
            let off = self.block_offset(block) + within;
            self.img.read_at(off, &mut buf[done..done + n])?;
            done += n;
        }
        Ok(())
    }

    /// Copy `buf` into the file starting at `offset` (the chain must already
    /// be long enough).
    fn write_data(&mut self, e: &Entry, offset: u64, buf: &[u8]) -> io::Result<()> {
        let bs = self.bs();
        let chain = self.chain(e.first_block)?;
        let mut done = 0;
        while done < buf.len() {
            let pos = offset + done as u64;
            let block = chain[(pos / bs) as usize];
            let within = pos % bs;
            let n = ((bs - within) as usize).min(buf.len() - done);
            let off = self.block_offset(block) + within;
            self.img.write_at(off, &buf[done..done + n])?;
            done += n;
        }
        Ok(())
    }

    // ---------------------------------------------------------------------
    // Directories
    // ---------------------------------------------------------------------

    /// Every slot of a directory, used or free, with its inode number.
    fn slots(&mut self, dir: u64) -> io::Result<Vec<(u64, Entry)>> {
        let d = self.load_dir(dir)?;
        let bs = self.bs();
        let mut out = Vec::new();
        for block in self.chain(d.first_block)? {
            let start = self.block_offset(block);
            let data = self.img.read_vec(start, bs as usize)?;
            for (i, raw) in data.as_chunks::<ENTRY_SIZE>().0.iter().enumerate() {
                let ino = (start + (i * ENTRY_SIZE) as u64) / ENTRY_SIZE as u64;
                out.push((ino, Entry::decode(raw)));
            }
        }
        Ok(out)
    }

    /// Find `name` in `dir`.
    fn find(&mut self, dir: u64, name: &str) -> io::Result<Option<(u64, Entry)>> {
        Ok(self
            .slots(dir)?
            .into_iter()
            .find(|(_, e)| !e.is_free() && e.name == name.as_bytes()))
    }

    /// The inode number of a free slot in `dir`. If the directory is full,
    /// it grows by one (zeroed, so entirely free) block.
    fn free_slot(&mut self, dir: u64) -> io::Result<u64> {
        if let Some((ino, _)) = self.slots(dir)?.into_iter().find(|(_, e)| e.is_free()) {
            return Ok(ino);
        }
        let mut d = self.read_entry(dir)?;
        let new_size = d.size as u64 + self.bs();
        self.resize(&mut d, new_size)?;
        self.write_entry(dir, &d)?;
        let last = *self.chain(d.first_block)?.last().unwrap();
        Ok(self.block_offset(last) / ENTRY_SIZE as u64)
    }

    /// Whether `target` is the directory `top` or somewhere inside it.
    fn is_inside(&mut self, target: u64, top: u64) -> io::Result<bool> {
        let mut stack = vec![top];
        while let Some(d) = stack.pop() {
            if d == target {
                return Ok(true);
            }
            for (ino, e) in self.slots(d)? {
                if e.is_dir() {
                    stack.push(ino);
                }
            }
        }
        Ok(false)
    }

    /// Load an entry for the REPL, filling in the fields that are not on
    /// disk.
    fn load_for_repl(&mut self, ino: u64) -> io::Result<Entry> {
        self.writeback()?;
        let mut e = self.load(ino)?;
        e.chain = self.chain(e.first_block)?;
        e.nlinks = if e.is_dir() {
            2 + self.slots(ino)?.iter().filter(|(_, s)| s.is_dir()).count() as u32
        }
        else {
            1
        };
        Ok(e)
    }
}

impl FileSystem for MzfatFileSystem {
    fn name(&self) -> &str {
        "mzfat"
    }

    fn root_inode(&self) -> u64 {
        ROOT_INO
    }

    fn stats(&mut self) -> io::Result<FsStats> {
        let total = self.sb.total_blocks as u64;
        let free = self.free_blocks as u64;
        Ok(FsStats {
            block_size: self.bs(),
            blocks: AllocationData::new(total - free, free),
            inodes: AllocationData::default(),
        })
    }

    fn block_size(&self) -> u64 {
        self.bs()
    }

    fn read_block(&mut self, block: u64, buf: &mut [u8]) -> io::Result<()> {
        if block >= self.sb.total_blocks as u64 {
            return Err(error(
                io::ErrorKind::InvalidInput,
                format!(
                    "block {} is outside the file system (0..{})",
                    block, self.sb.total_blocks
                ),
            ));
        }
        self.writeback()?;
        let n = buf.len().min(self.bs() as usize);
        self.img.read_at(block * self.bs(), &mut buf[..n])
    }

    fn get_inode(&mut self, ino: u64) -> io::Result<&dyn InodeOperations> {
        let e = self.load_for_repl(ino)?;
        let slot = self.handed_out.entry(ino).or_insert((e, false));
        Ok(&slot.0)
    }

    fn get_inode_mut(&mut self, ino: u64) -> io::Result<&mut dyn InodeOperations> {
        let e = self.load_for_repl(ino)?;
        let slot = self.handed_out.entry(ino).or_insert((e, true));
        Ok(&mut slot.0)
    }

    fn read_dir(&mut self, dir: u64) -> io::Result<Vec<DirEntry>> {
        self.writeback()?;
        Ok(self
            .slots(dir)?
            .into_iter()
            .filter(|(_, e)| !e.is_free())
            .map(|(ino, e)| DirEntry {
                name: e.name_string(),
                ino,
                ftype: disk::file_type_of(e.kind),
            })
            .collect())
    }

    fn lookup(&mut self, dir: u64, name: &str) -> io::Result<u64> {
        self.writeback()?;
        match self.find(dir, name)? {
            Some((ino, _)) => Ok(ino),
            None => Err(not_found(name)),
        }
    }

    fn create(&mut self, dir: u64, name: &str, ftype: FileType, attr: &NewAttr)
    -> io::Result<u64> {
        self.writeback()?;
        validate_name(name)?;
        if self.find(dir, name)?.is_some() {
            return Err(error(
                io::ErrorKind::AlreadyExists,
                format!("{}: File exists.", name),
            ));
        }
        let Some(k) = disk::kind_of(ftype) else {
            return Err(error(
                io::ErrorKind::InvalidInput,
                format!("{}: MZFAT cannot store this file type.", name),
            ));
        };
        if attr.uid > u16::MAX as u32 || attr.gid > u16::MAX as u32 {
            return Err(error(
                io::ErrorKind::InvalidInput,
                "MZFAT user and group ids are at most 65535.",
            ));
        }
        let time = attr.time.min(u32::MAX as u64) as u32;
        let is_device = matches!(ftype, FileType::CharacterDevice | FileType::BlockDevice);
        let (major, minor) = if is_device { attr.rdev } else { (0, 0) };
        let e = Entry {
            kind: k,
            mode: attr.mode & 0o7777,
            uid: attr.uid as u16,
            gid: attr.gid as u16,
            first_block: 0,
            size: 0,
            atime: time,
            mtime: time,
            ctime: time,
            major,
            minor,
            name: name.as_bytes().to_vec(),
            ..Default::default()
        };
        let ino = self.free_slot(dir)?;
        self.write_entry(ino, &e)?;
        self.touch(dir)?;
        Ok(ino)
    }

    fn link(&mut self, _dir: u64, _name: &str, _ino: u64) -> io::Result<()> {
        Err(error(
            io::ErrorKind::Unsupported,
            "MZFAT does not support hard links.",
        ))
    }

    fn unlink(&mut self, dir: u64, name: &str) -> io::Result<()> {
        self.writeback()?;
        let Some((ino, e)) = self.find(dir, name)? else {
            return Err(not_found(name));
        };
        if e.is_dir() && self.slots(ino)?.iter().any(|(_, s)| !s.is_free()) {
            return Err(error(
                io::ErrorKind::DirectoryNotEmpty,
                format!("{}: Directory not empty.", name),
            ));
        }
        self.free_chain(e.first_block)?;
        self.clear_entry(ino)?;
        self.touch(dir)
    }

    fn rename(&mut self, src_dir: u64, src_name: &str, dst_dir: u64, dst_name: &str)
    -> io::Result<()> {
        self.writeback()?;
        validate_name(dst_name)?;
        let Some((ino, mut e)) = self.find(src_dir, src_name)? else {
            return Err(not_found(src_name));
        };
        if self.find(dst_dir, dst_name)?.is_some() {
            return Err(error(
                io::ErrorKind::AlreadyExists,
                format!("{}: File exists.", dst_name),
            ));
        }
        if e.is_dir() && self.is_inside(dst_dir, ino)? {
            return Err(error(
                io::ErrorKind::InvalidInput,
                format!("{}: cannot move a directory inside itself.", src_name),
            ));
        }
        e.name = dst_name.as_bytes().to_vec();
        e.ctime = now();
        if src_dir == dst_dir {
            // Same directory: just rewrite the name in place.
            self.write_entry(ino, &e)?;
        }
        else {
            // Different directory: copy the entry to a free slot of the
            // destination, then free the old slot. The data blocks do not
            // move.
            let new_ino = self.free_slot(dst_dir)?;
            self.write_entry(new_ino, &e)?;
            self.clear_entry(ino)?;
            self.touch(dst_dir)?;
        }
        self.touch(src_dir)
    }

    fn read_file(&mut self, ino: u64, offset: u64, buf: &mut [u8]) -> io::Result<u64> {
        self.writeback()?;
        let e = self.load(ino)?;
        if e.is_dir() {
            return Err(error(io::ErrorKind::IsADirectory, "Is a directory."));
        }
        let size = e.size as u64;
        if offset >= size {
            return Ok(0);
        }
        let n = (buf.len() as u64).min(size - offset) as usize;
        self.read_data(&e, offset, &mut buf[..n])?;
        Ok(n as u64)
    }

    fn write_file(&mut self, ino: u64, offset: u64, buf: &[u8]) -> io::Result<u64> {
        self.writeback()?;
        let mut e = self.load(ino)?;
        if e.kind != kind::REGULAR {
            return Err(error(
                io::ErrorKind::InvalidInput,
                "Only regular files can be written.",
            ));
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let end = offset + buf.len() as u64;
        if end > e.size as u64 {
            self.resize(&mut e, end)?;
        }
        self.write_data(&e, offset, buf)?;
        e.mtime = now();
        e.ctime = e.mtime;
        self.write_entry(ino, &e)?;
        Ok(buf.len() as u64)
    }

    fn truncate(&mut self, ino: u64, size: u64) -> io::Result<u64> {
        self.writeback()?;
        let mut e = self.load(ino)?;
        if e.kind != kind::REGULAR {
            return Err(error(
                io::ErrorKind::InvalidInput,
                "Only regular files can be truncated.",
            ));
        }
        self.resize(&mut e, size)?;
        e.mtime = now();
        e.ctime = e.mtime;
        self.write_entry(ino, &e)?;
        Ok(size)
    }

    fn read_symlink(&mut self, ino: u64) -> io::Result<String> {
        self.writeback()?;
        let e = self.load(ino)?;
        if e.kind != kind::SYMLINK {
            return Err(error(io::ErrorKind::InvalidInput, "Not a symbolic link."));
        }
        let len = (e.size as usize).min(SYMLINK_MAX);
        let mut target = vec![0u8; len];
        self.read_data(&e, 0, &mut target)?;
        Ok(String::from_utf8_lossy(&target).into_owned())
    }

    fn write_symlink(&mut self, ino: u64, target: &str) -> io::Result<u64> {
        self.writeback()?;
        let mut e = self.load(ino)?;
        if e.kind != kind::SYMLINK {
            return Err(error(io::ErrorKind::InvalidInput, "Not a symbolic link."));
        }
        if target.is_empty() || target.len() > SYMLINK_MAX {
            return Err(error(
                io::ErrorKind::InvalidInput,
                format!(
                    "symbolic link targets must be 1 to {} bytes long",
                    SYMLINK_MAX
                ),
            ));
        }
        self.resize(&mut e, 0)?;
        self.resize(&mut e, target.len() as u64)?;
        self.write_data(&e, 0, target.as_bytes())?;
        e.mtime = now();
        e.ctime = e.mtime;
        self.write_entry(ino, &e)?;
        Ok(target.len() as u64)
    }

    fn sync(&mut self) -> io::Result<()> {
        self.writeback()?;
        if !self.writable {
            return Ok(());
        }
        if self.fat_dirty {
            let raw: Vec<u8> = self.fat.iter().flat_map(|v| v.to_le_bytes()).collect();
            let off = self.bs();
            self.img.write_at(off, &raw)?;
            self.fat_dirty = false;
        }
        self.img.flush()
    }
}
