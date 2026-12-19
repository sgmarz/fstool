//! File System Traits
//!
//! Every file system supported by fstool is a *plug-in* made of two parts:
//!
//! * An [`FsDriver`], a stateless, `'static` object that knows how to
//!   recognize (`probe`), open (`open`) and create (`mkfs`) one family of
//!   file systems. Drivers are listed in [`crate::registry`], which is the
//!   only place that needs to change to add a new file system.
//! * A [`FileSystem`], the live, opened instance returned by
//!   [`FsDriver::open`]. It is addressed purely by inode number and
//!   (directory inode, name) pairs; it knows nothing about absolute paths or
//!   where it is mounted. Path resolution and mount points are handled by
//!   [`crate::vfs::Vfs`].
//!
//! File systems without real inodes (e.g., FAT) synthesize stable inode
//! numbers and return an object implementing [`InodeOperations`].
//!
//! All modifications are expected to be buffered in memory until
//! [`FileSystem::sync`] is called. This is what lets the REPL offer
//! "save" and "discard changes" semantics.
//!
//! © Stephen Marz
//! 8 June 2026
pub use crate::filetype::FileType;
use std::{fs::File, io};

/// Taken/free counts of some allocatable resource (inodes or blocks).
#[derive(Debug, Clone, Copy, Default)]
pub struct AllocationData {
    pub taken: u64,
    pub free: u64,
}
impl AllocationData {
    pub const fn new(taken: u64, free: u64) -> Self {
        Self { taken, free }
    }

    pub fn total(&self) -> u64 {
        self.taken + self.free
    }
}

/// Usage information about an opened file system, used by `df`.
#[derive(Debug, Clone, Copy, Default)]
pub struct FsStats {
    /// The allocation unit in bytes (block, zone, or cluster size).
    pub block_size: u64,
    pub blocks: AllocationData,
    /// File systems without an inode table report 0/0 here.
    pub inodes: AllocationData,
}

/// One entry of a directory as returned by [`FileSystem::read_dir`].
#[derive(Debug, Clone)]
pub struct DirEntry {
    pub name: String,
    pub ino: u64,
    pub ftype: FileType,
}

/// The initial attributes of a newly created node.
///
/// Drivers apply what they can represent and silently ignore the rest
/// (e.g., FAT has no owner, so `uid`/`gid` are dropped).
#[derive(Debug, Clone, Copy)]
pub struct NewAttr {
    /// Permission bits (including set-uid, set-gid and sticky), without the
    /// file-type bits.
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    /// Seconds since the Unix epoch used for atime, mtime, and ctime.
    pub time: u64,
    /// (major, minor) for block and character devices; ignored otherwise.
    pub rdev: (u16, u16),
}

/// Metadata of a single file, directory, link, or node.
pub trait InodeOperations {
    fn get_file_type(&self) -> FileType;
    #[allow(dead_code)]
    fn set_file_type(&mut self, ft: FileType);
    fn get_mode(&self) -> u16;
    fn set_mode(&mut self, mode: u16);
    fn get_atime(&self) -> u64;
    fn set_atime(&mut self, atime: u64);
    fn get_mtime(&self) -> u64;
    fn set_mtime(&mut self, mtime: u64);
    fn get_ctime(&self) -> u64;
    fn set_ctime(&mut self, ctime: u64);
    fn get_uid(&self) -> u32;
    fn set_uid(&mut self, uid: u32);
    fn get_gid(&self) -> u32;
    fn set_gid(&mut self, gid: u32);
    fn get_nlinks(&self) -> u32;
    fn set_nlinks(&mut self, nlinks: u32);
    fn get_size(&self) -> u64;
    fn set_size(&mut self, size: u64);
    /// The block (or cluster) pointers as the driver wishes to display them in
    /// `stat`. The meaning is file system specific.
    fn get_blocks(&self) -> Vec<u64>;
    fn set_blocks(&mut self, blocks: &[u64]);
    fn get_node(&self) -> (u16, u16);
    fn set_node(&mut self, major: u16, minor: u16);
}

/// Bitmap-style allocation of inodes and blocks. This is an optional helper
/// trait that drivers may use internally; the REPL only uses [`FsStats`].
#[allow(dead_code)]
pub trait SuperblockOperations {
    fn get_block_size(&self) -> u64;
    fn get_num_blocks(&self) -> AllocationData;
    fn get_num_inodes(&self) -> AllocationData;
    fn allocate_inode(&mut self) -> io::Result<u64>;
    fn deallocate_inode(&mut self, inode_num: u64) -> io::Result<()>;
    fn allocate_block(&mut self) -> io::Result<u64>;
    fn deallocate_block(&mut self, block_num: u64) -> io::Result<()>;
}

/// Shorthand for the error returned by operations a file system cannot do.
pub fn unsupported<T>(what: &str) -> io::Result<T> {
    Err(io::Error::new(io::ErrorKind::Unsupported, what.to_string()))
}

/// An opened file system. See the module documentation for the contract.
pub trait FileSystem {
    /// The specific type of the file system, such as `minix`, `ext4`, or
    /// `fat16`.
    fn name(&self) -> &str;

    /// Whether this image can be modified by the driver. A driver may refuse
    /// to write to an image that uses features it does not understand; the
    /// image is then mounted read-only.
    fn is_writable(&self) -> bool {
        true
    }

    /// The inode number of the root directory.
    fn root_inode(&self) -> u64;

    /// Block/inode usage for `df`.
    fn stats(&mut self) -> io::Result<FsStats>;

    /// The size of a block as used by [`FileSystem::read_block`].
    fn block_size(&self) -> u64;

    /// Read a raw block, relative to the start of the file system.
    fn read_block(&mut self, block: u64, buf: &mut [u8]) -> io::Result<()>;

    // Inodes

    fn get_inode(&mut self, ino: u64) -> io::Result<&dyn InodeOperations>;
    /// Modifications made through the returned reference are persisted by
    /// [`FileSystem::sync`].
    fn get_inode_mut(&mut self, ino: u64) -> io::Result<&mut dyn InodeOperations>;

    // Directories

    /// List a directory, **excluding** the `.` and `..` entries.
    fn read_dir(&mut self, dir: u64) -> io::Result<Vec<DirEntry>>;

    /// Find `name` in `dir` and return its inode number, or an error of
    /// kind [`io::ErrorKind::NotFound`].
    fn lookup(&mut self, dir: u64, name: &str) -> io::Result<u64> {
        self.read_dir(dir)?
            .into_iter()
            .find(|e| e.name == name)
            .map(|e| e.ino)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("{}: No such file or directory.", name),
                )
            })
    }

    /// Create a new node called `name` inside `dir`. For directories, this
    /// also creates `.` and `..` (when the file system has them) and fixes
    /// the link counts. Fails with [`io::ErrorKind::AlreadyExists`] if the
    /// name is taken. Returns the new inode number.
    fn create(&mut self, dir: u64, name: &str, ftype: FileType, attr: &NewAttr) -> io::Result<u64>;

    /// Create a symbolic link `name` in `dir` pointing at `target`.
    fn symlink(&mut self, dir: u64, name: &str, target: &str, attr: &NewAttr) -> io::Result<u64> {
        let ino = self.create(dir, name, FileType::Symlink, attr)?;
        if let Err(e) = self.write_symlink(ino, target) {
            let _ = self.unlink(dir, name);
            return Err(e);
        }
        Ok(ino)
    }

    /// Add a hard link `name` in `dir` to the existing (non-directory) inode
    /// `ino`, incrementing its link count.
    fn link(&mut self, dir: u64, name: &str, ino: u64) -> io::Result<()>;

    /// Remove `name` from `dir`. The inode and its data are freed when the
    /// last link is removed. Directories must be empty, otherwise this fails
    /// with [`io::ErrorKind::DirectoryNotEmpty`].
    fn unlink(&mut self, dir: u64, name: &str) -> io::Result<()>;

    /// Move `src_dir/src_name` to `dst_dir/dst_name`. The destination must
    /// not exist. Moving a directory updates its `..` entry and the parents'
    /// link counts.
    fn rename(
        &mut self,
        src_dir: u64,
        src_name: &str,
        dst_dir: u64,
        dst_name: &str,
    ) -> io::Result<()>;

    // File data

    /// Read from `offset` into `buf`. Returns the number of bytes read,
    /// which is 0 at or past the end of the file.
    fn read_file(&mut self, ino: u64, offset: u64, buf: &mut [u8]) -> io::Result<u64>;

    /// Write `buf` at `offset`, growing the file if needed. Returns the
    /// number of bytes written.
    fn write_file(&mut self, ino: u64, offset: u64, buf: &[u8]) -> io::Result<u64>;

    /// Set the size of a file, allocating (zero-filled) or freeing blocks.
    fn truncate(&mut self, ino: u64, size: u64) -> io::Result<u64>;

    fn read_symlink(&mut self, ino: u64) -> io::Result<String>;
    fn write_symlink(&mut self, ino: u64, target: &str) -> io::Result<u64>;

    /// Write every buffered modification back to the image.
    fn sync(&mut self) -> io::Result<()>;
}

/// A file system plug-in. Implementations are registered in
/// [`crate::registry::DRIVERS`].
pub trait FsDriver: Sync {
    /// A short identifier of the driver, such as `ext`.
    fn name(&self) -> &'static str;

    /// A one-line, human readable description.
    fn description(&self) -> &'static str;

    /// The file system type names this driver answers to, for
    /// `--fs-type` and `mount -t`. The first entry is the default.
    fn fs_types(&self) -> &'static [&'static str];

    /// Whether the image contains a file system this driver can open.
    fn probe(&self, image: &mut File) -> io::Result<bool>;

    /// Open the file system on `image`. When `writable` is false, the
    /// driver must never write to the image.
    fn open(&self, image: File, writable: bool) -> io::Result<Box<dyn FileSystem>>;

    /// Create a new, empty file system of type `fs_type` (one of
    /// [`FsDriver::fs_types`]) that spans `size` bytes of `image`. The image
    /// has already been resized to `size` and filled with zeros.
    fn mkfs(&self, fs_type: &str, image: &mut File, size: u64) -> io::Result<()> {
        let _ = (image, size);
        unsupported(&format!(
            "{}: creating file systems is not supported",
            fs_type
        ))
    }
}
