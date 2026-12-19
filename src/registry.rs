//! File System Driver Registry
//!
//! Every file system plug-in is listed in [`DRIVERS`]. Adding a new file
//! system means writing a module that implements [`FsDriver`] and adding its
//! driver to this list; nothing else in fstool needs to know about it.
//!
//! © Stephen Marz
//! 19 December 2026
use crate::fs::{FileSystem, FsDriver};
use std::{fs::File, io, path::Path};

/// All registered drivers, in probing order. Drivers that check a magic
/// number at a fixed location come before FAT, whose detection is
/// heuristic.
pub static DRIVERS: &[&dyn FsDriver] = &[
    &crate::ext::DRIVER,
    &crate::minix::DRIVER,
    &crate::exfat::DRIVER,
    &crate::fat::DRIVER,
    &crate::mzfat::DRIVER,
];

/// Find the driver that handles the file system type `fs_type` (for example
/// `ext4` or `fat32`). The comparison ignores case.
pub fn find(fs_type: &str) -> Option<&'static dyn FsDriver> {
    DRIVERS
        .iter()
        .copied()
        .find(|d| d.fs_types().iter().any(|t| t.eq_ignore_ascii_case(fs_type)))
}

/// Every file system type name accepted by [`find`].
pub fn all_types() -> Vec<&'static str> {
    DRIVERS
        .iter()
        .flat_map(|d| d.fs_types().iter().copied())
        .collect()
}

/// An error for an unknown file system type that lists the known ones.
pub fn unknown_type(fs_type: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "unknown file system type '{}'. Known types: {}",
            fs_type,
            all_types().join(", ")
        ),
    )
}

/// Ask each driver in turn whether it recognizes the image.
pub fn probe(image: &mut File) -> Option<&'static dyn FsDriver> {
    DRIVERS
        .iter()
        .copied()
        .find(|d| d.probe(image).unwrap_or(false))
}

/// Open the image at `path` and the file system on it. When `fs_type` is
/// given, that driver is used instead of probing.
pub fn open_image(
    path: &Path,
    writable: bool,
    fs_type: Option<&str>,
) -> io::Result<Box<dyn FileSystem>> {
    let mut file = File::options()
        .read(true)
        .write(writable)
        .truncate(false)
        .open(path)?;
    let driver = match fs_type {
        Some(t) => find(t).ok_or_else(|| unknown_type(t))?,
        None => {
            probe(&mut file).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "no suitable filesystem found")
            })?
        }
    };
    driver.open(file, writable)
}
