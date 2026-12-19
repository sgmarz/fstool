//! Mount Commands (mount, umount)
//!
//! Attach another file system image to a directory of the current hierarchy
//! and detach it again. Any supported file system type can be mounted on any
//! other.
//!
//! © Stephen Marz
//! 19 December 2026
use super::{Args, State, prompt_with};
use crate::{fs::FileSystem, registry};
use std::{
    io,
    path::{Path, PathBuf},
};

/// Print the mount table.
fn list_mounts(state: &mut State) {
    let ids = state.vfs().mount_ids();
    for id in ids {
        if let Ok(m) = state.vfs().mount(id) {
            println!(
                "{} on {} type {} ({}{})",
                m.source.display(),
                m.path,
                m.fs.name(),
                if m.writable { "rw" } else { "ro" },
                if m.dirty { ", unsaved changes" } else { "" }
            );
        }
    }
}

/// Open an image for mounting. If a writable open is refused by the host
/// (e.g., the image file is read-only), fall back to read-only.
fn open_for_mount(
    image: &Path,
    writable: bool,
    fs_type: Option<&str>,
) -> io::Result<(Box<dyn FileSystem>, bool)> {
    match registry::open_image(image, writable, fs_type) {
        Ok(fs) => Ok((fs, writable)),
        Err(e) if writable && e.kind() == io::ErrorKind::PermissionDenied => {
            println!(
                "{}: cannot open for writing ({}); mounting read-only.",
                image.display(),
                e
            );
            Ok((registry::open_image(image, false, fs_type)?, false))
        }
        Err(e) => Err(e),
    }
}

pub(super) fn do_mount(state: &mut State, args: Args) {
    const USAGE: &str = "Usage: mount [-r] [-t <type>] <image file> <directory>";
    if args.is_empty() {
        list_mounts(state);
        return;
    }

    let mut read_only = false;
    let mut fs_type: Option<&str> = None;
    let mut positional: Vec<&str> = vec![];
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "-r" | "--read-only" => read_only = true,
            "-w" | "--read-write" => read_only = false,
            "-t" | "--type" => {
                i += 1;
                match args.get(i) {
                    Some(t) => fs_type = Some(t),
                    None => {
                        println!("{}", USAGE);
                        return;
                    }
                }
            }
            other if other.starts_with('-') => {
                println!("mount: unknown option '{}'.", other);
                println!("{}", USAGE);
                return;
            }
            other => positional.push(other),
        }
        i += 1;
    }
    if positional.len() != 2 {
        println!("{}", USAGE);
        return;
    }
    if let Some(t) = fs_type
        && registry::find(t).is_none()
    {
        println!("mount: {}", registry::unknown_type(t));
        return;
    }
    let image = PathBuf::from(positional[0]);
    let target = match state.resolve(positional[1], true) {
        Ok(t) => t,
        Err(e) => {
            println!("mount: {}", e);
            return;
        }
    };

    let (fs, writable) = match open_for_mount(&image, !read_only, fs_type) {
        Ok(x) => x,
        Err(e) => {
            println!("mount: {}: {}", image.display(), e);
            return;
        }
    };
    let fs_name = fs.name().to_string();
    let driver_can_write = fs.is_writable();
    match state.vfs().mount_on(&target, fs, image.clone(), writable) {
        Ok(id) => {
            let rw = state.vfs().mount(id).map(|m| m.writable).unwrap_or(false);
            println!(
                "{}: mounted on {} type {} ({}).",
                image.display(),
                target.path,
                fs_name,
                if rw { "rw" } else { "ro" }
            );
            if writable && !driver_can_write {
                println!(
                    "   The {} driver cannot write to this image, so it is read-only.",
                    fs_name
                );
            }
        }
        Err(e) => println!("mount: {}", e),
    }
}

/// Find the mount named by `arg`: either its mount point or its image file.
fn find_mount(state: &mut State, arg: &str) -> io::Result<usize> {
    if let Ok(r) = state.resolve(arg, true)
        && let Some(id) = state.vfs().mount_at(r.node)
    {
        return Ok(id);
    }
    let wanted = Path::new(arg).canonicalize().ok();
    if let Some(wanted) = wanted {
        for id in state.vfs().mount_ids().into_iter().filter(|&id| id != 0) {
            let source = state.vfs().mount(id)?.source.clone();
            if source.canonicalize().ok().as_ref() == Some(&wanted) {
                return Ok(id);
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("{}: not mounted.", arg),
    ))
}

pub(super) fn do_umount(state: &mut State, args: Args) {
    const USAGE: &str = "Usage: umount [-s | -d] <mount point | image file>";
    let (flags, paths): (Vec<&str>, Vec<&str>) = args.iter().partition(|a| a.starts_with('-'));
    if paths.len() != 1 {
        println!("{}", USAGE);
        return;
    }
    let save = flags.iter().any(|f| f.contains('s'));
    let discard = flags.iter().any(|f| f.contains('d'));
    if save && discard {
        println!("umount: -s (save) and -d (discard) cannot be used together.");
        return;
    }

    let id = match find_mount(state, paths[0]) {
        Ok(id) => id,
        Err(e) => {
            println!("umount: {}", e);
            return;
        }
    };
    if id == 0 {
        println!("umount: the root file system cannot be unmounted.");
        return;
    }
    let (path, source, dirty) = match state.vfs().mount(id) {
        Ok(m) => (m.path.clone(), m.source.display().to_string(), m.dirty),
        Err(e) => {
            println!("umount: {}", e);
            return;
        }
    };

    // Like Unix, refuse to pull the file system out from under the current
    // directory.
    let cwd = format!("/{}", state.cwd.join("/"));
    if cwd == path || cwd.starts_with(&format!("{}/", path)) {
        println!(
            "umount: {}: Device or resource busy (the current directory is inside it).",
            path
        );
        return;
    }

    // Unsaved changes are saved or discarded first.
    if dirty {
        let do_save = if save {
            true
        }
        else if discard {
            false
        }
        else {
            prompt_with("save changes to", &source)
        };
        if do_save {
            if let Err(e) = state.vfs().sync(id) {
                println!("umount: {}: could not save: {}. Still mounted.", path, e);
                return;
            }
        }
        else {
            println!("{}: unsaved changes discarded.", path);
        }
    }

    match state.vfs().unmount(id) {
        Ok(_) => println!("{}: unmounted {}.", path, source),
        Err(e) => println!("umount: {}", e),
    }
}
