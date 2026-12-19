//! Transfer Commands (e.g., put, get, cp, mv, save)
//!
//! © Stephen Marz
//! 8 June 2026
use super::{Args, State, prompt_overwrite, rm::rm_tree};
use crate::{
    fs::{FileType, NewAttr},
    path::{fname_from_path, join_path},
    repl::prompt_with,
    vfs::{Node, Resolved},
};
use chrono::Local;
use std::{
    fs::File,
    io::{self, Read, Write},
    path::Path,
};

const BUFFER_SIZE: usize = 1 << 20;

pub(super) fn do_get(state: &mut State, args: Args) {
    if args.is_empty() {
        println!("Usage: get -[fv] <remote path> [local path]");
        return;
    }
    let (flags, path): (Vec<&str>, Vec<&str>) = args.iter().partition(|x| x.starts_with('-'));
    let force = flags.iter().any(|x| x.contains('f'));
    let verbose = flags.iter().any(|x| x.contains('v'));

    if path.is_empty() {
        println!("Usage: get -[fv] <remote path> [local path]");
        return;
    }

    // Only regular files can be downloaded.
    let Some((remote, size)) = super::cat::open_regular(state, path[0]) else {
        return;
    };
    let local = if path.len() == 1 {
        // There is only one argument, remote is local, but just the filename part.
        fname_from_path(&remote.path).to_string()
    } else {
        // There are two arguments, so take the second as the download filename part.
        path[1].to_string()
    };

    // Now, try to open the local file depending on the flag given to the command.
    let mut fl = if force {
        match File::create(&local) {
            Ok(fl) => fl,
            Err(e) => {
                println!("{}: {}.", local, e);
                return;
            }
        }
    } else {
        // Force is not specified, ask the user if you want to overwrite the local file.
        match File::options().write(true).create_new(true).open(&local) {
            Ok(fl) => fl,
            Err(_) => {
                if !prompt_with("overwrite", &local) {
                    return;
                }
                match File::create(&local) {
                    Ok(fl) => fl,
                    Err(e) => {
                        println!("{}: {}.", local, e);
                        return;
                    }
                }
            }
        }
    };
    let mut buffer = vec![0u8; usize::min(size as usize, BUFFER_SIZE).max(1)];
    let mut offset = 0u64;
    while offset < size {
        let n = match state.vfs().read_file(remote.node, offset, &mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                println!("{}: I/O Error: {}", remote.path, e);
                return;
            }
        };
        if let Err(e) = fl.write_all(&buffer[..n as usize]) {
            println!("{}: {}.", local, e);
            return;
        }
        offset += n;
    }
    if verbose {
        println!("{}: Downloaded {} bytes to {}.", path[0], offset, local);
    }
}

/// Write the whole local file `fl` into `node`, starting at offset 0.
fn upload(state: &mut State, fl: &mut File, node: Node) -> io::Result<u64> {
    let mut buffer = vec![0u8; BUFFER_SIZE];
    let mut offset = 0u64;
    loop {
        let n = fl.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        state.vfs().write_file(node, offset, &buffer[..n])?;
        offset += n as u64;
    }
    Ok(offset)
}

pub(super) fn do_put(state: &mut State, args: Args) {
    let (flag_args, path_args): (Vec<&str>, Vec<&str>) =
        args.iter().partition(|x| x.starts_with('-'));

    if path_args.is_empty() {
        println!("Usage: put -[fv] <local path> [remote path]");
        return;
    }

    let force = flag_args.iter().any(|x| x.contains('f'));
    let verbose = flag_args.iter().any(|x| x.contains('v'));

    let local = path_args[0];
    let local_name = Path::new(local)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| local.to_string());
    // If no remote argument is given, use the local file's basename placed
    // into the current working directory.
    let remote_arg = path_args.get(1).copied().unwrap_or(&local_name).to_string();

    // Work out the destination directory and name:
    //   a) The destination is an existing directory - put the file inside it.
    //   b) Otherwise, the destination names the file itself.
    let (dir, name) = match state.resolve(&remote_arg, true) {
        Ok(r) if r.ftype == FileType::Directory => (r, local_name.clone()),
        _ => match state.resolve_parent(&remote_arg) {
            Ok(x) => x,
            Err(e) => {
                println!("{}: {}", remote_arg, e);
                return;
            }
        },
    };
    let remote = join_path(&dir.path, &name);

    // Open and measure the local file BEFORE doing any on-disk mutations, so
    // nothing is created on the image if the local file is unreadable.
    let mut fl = match File::open(local) {
        Ok(f) => f,
        Err(e) => {
            println!("{}: {}", local, e);
            return;
        }
    };
    let flsize = match fl.metadata() {
        Ok(m) if m.is_file() => m.len(),
        Ok(_) => {
            println!("{}: Not a regular file.", local);
            return;
        }
        Err(e) => {
            println!("{}: {}", local, e);
            return;
        }
    };

    // An existing destination file is overwritten in place, keeping its
    // inode, permissions, and other links.
    let existing = match state.vfs().lookup(dir.node, &name) {
        Ok(node) => {
            if !force && !prompt_overwrite(&remote) {
                return;
            }
            match state.vfs().ftype(node) {
                Ok(FileType::Regular) => {}
                Ok(_) => {
                    println!("{}: Not a regular file.", remote);
                    return;
                }
                Err(e) => {
                    println!("{}: {}", remote, e);
                    return;
                }
            }
            Some(node)
        }
        Err(_) => None,
    };

    // Verify there is enough free space.
    let free = state.vfs().fs(dir.node.mount).and_then(|fs| fs.stats());
    if let Ok(stats) = free {
        if existing.is_none() && stats.inodes.total() > 0 && stats.inodes.free == 0 {
            println!("put: no free inodes.");
            return;
        }
        let bsize = u64::max(stats.block_size, 1);
        let need_blocks = flsize.div_ceil(bsize);
        let have_blocks = stats.blocks.free
            + existing
                .and_then(|n| {
                    state
                        .vfs()
                        .inode(n)
                        .ok()
                        .map(|i| i.get_size().div_ceil(bsize))
                })
                .unwrap_or(0);
        if have_blocks < need_blocks {
            println!(
                "{}: file too large. Need {} blocks, only {} free.",
                remote, need_blocks, have_blocks
            );
            return;
        }
    }

    let created = existing.is_none();
    let node = match existing {
        Some(node) => {
            if let Err(e) = state.vfs().truncate(node, 0) {
                println!("{}: {}", remote, e);
                return;
            }
            node
        }
        None => {
            let attr = state.attr(state.file_umask());
            match state
                .vfs()
                .create(dir.node, &name, FileType::Regular, &attr)
            {
                Ok(n) => n,
                Err(e) => {
                    println!("{}: {}", remote, e);
                    return;
                }
            }
        }
    };

    match upload(state, &mut fl, node) {
        Ok(_) => {
            let now = Local::now().timestamp() as u64;
            if let Ok(inode) = state.vfs().inode_mut(node) {
                inode.set_mtime(now);
                inode.set_ctime(now);
            }
        }
        Err(e) => {
            println!("{}: {}", remote, e);
            // Best-effort cleanup of a file we created.
            if created {
                let _ = state.vfs().unlink(dir.node, &name);
            }
            return;
        }
    }
    if verbose {
        println!("{} -> {} ({} bytes).", local, remote, flsize);
    }
}

/// The destination of a `cp` or `mv`.
struct Destination {
    /// The directory that will hold the result.
    dir: Resolved,
    /// The name of the result in `dir`.
    name: String,
    /// What currently has that name, if anything.
    existing: Option<(Node, FileType)>,
}

impl Destination {
    fn path(&self) -> String {
        join_path(&self.dir.path, &self.name)
    }
}

/// Compute the effective destination for `cp` / `mv`.
///
/// POSIX rules:
/// * If `dst` resolves to an **existing directory**, the source is placed
///   *inside* it under its own name.
/// * Otherwise `dst` names the result itself; its parent must exist.
fn resolve_dst(state: &mut State, src: &Resolved, dst: &str) -> io::Result<Destination> {
    let (dir, name) = match state.resolve(dst, true) {
        Ok(r) if r.ftype == FileType::Directory => (r, src.name.clone()),
        _ => state.resolve_parent(dst)?,
    };
    let existing = match state.vfs().lookup(dir.node, &name) {
        Ok(node) => Some((node, state.vfs().ftype(node)?)),
        Err(_) => None,
    };
    Ok(Destination {
        dir,
        name,
        existing,
    })
}

/// Copy `src` (at `src_path`) to the new entry `dst_dir/dst_name`. The
/// source and destination may be on different mounts.
fn cp_item(
    state: &mut State,
    src: Node,
    src_path: &str,
    dst_dir: Node,
    dst_name: &str,
    recursive: bool,
    verbose: bool,
) -> io::Result<()> {
    let (ftype, size, mode, uid, gid, rdev) = {
        let inode = state.vfs().inode(src)?;
        (
            inode.get_file_type(),
            inode.get_size(),
            inode.get_mode(),
            inode.get_uid(),
            inode.get_gid(),
            inode.get_node(),
        )
    };
    let attr = NewAttr {
        mode,
        uid,
        gid,
        time: Local::now().timestamp() as u64,
        rdev,
    };

    match ftype {
        FileType::Directory => {
            if !recursive {
                return Err(io::Error::new(
                    io::ErrorKind::IsADirectory,
                    format!("omitting directory '{}'", src_path),
                ));
            }
            let children = state.vfs().read_dir(src)?;
            let new_dir = state
                .vfs()
                .create(dst_dir, dst_name, FileType::Directory, &attr)?;
            if verbose {
                println!("'{}' -> '{}'", src_path, dst_name);
            }
            for child in children {
                let child_src = join_path(src_path, &child.name);
                cp_item(
                    state,
                    child.node,
                    &child_src,
                    new_dir,
                    &child.name,
                    recursive,
                    verbose,
                )?;
            }
        }
        FileType::Regular => {
            let new_file = state
                .vfs()
                .create(dst_dir, dst_name, FileType::Regular, &attr)?;
            let mut buf = vec![0u8; usize::min(size as usize, BUFFER_SIZE).max(1)];
            let mut offset = 0u64;
            while offset < size {
                let n = state.vfs().read_file(src, offset, &mut buf)?;
                if n == 0 {
                    break;
                }
                state
                    .vfs()
                    .write_file(new_file, offset, &buf[..n as usize])?;
                offset += n;
            }
            if verbose {
                println!("'{}' -> '{}'", src_path, dst_name);
            }
        }
        FileType::Symlink => {
            let target = state.vfs().read_symlink(src)?;
            state.vfs().symlink(dst_dir, dst_name, &target, &attr)?;
            if verbose {
                println!("'{}' -> '{}'", src_path, dst_name);
            }
        }
        FileType::BlockDevice | FileType::CharacterDevice | FileType::Fifo | FileType::Socket => {
            state.vfs().create(dst_dir, dst_name, ftype, &attr)?;
            if verbose {
                println!("'{}' -> '{}'", src_path, dst_name);
            }
        }
        FileType::Invalid => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("cannot copy '{}': invalid file type", src_path),
            ));
        }
    }

    Ok(())
}

pub(super) fn do_cp(state: &mut State, args: Args) {
    let (flag_args, path_args): (Vec<_>, Vec<_>) = args.iter().partition(|a| a.starts_with('-'));
    if path_args.len() < 2 {
        println!("Usage: cp [-rRiv] <from> <to>");
        return;
    }

    let recursive = flag_args
        .iter()
        .any(|f: &&str| f.contains('r') || f.contains('R'));
    let interactive = flag_args.iter().any(|f: &&str| f.contains('i'));
    let verbose = flag_args.iter().any(|f: &&str| f.contains('v'));
    let src_arg = path_args[0];
    let dst_arg = path_args[1];

    // Resolve source — must already exist.
    let src = match state.resolve(src_arg, true) {
        Ok(p) => p,
        Err(e) => {
            println!("cp: {}", e);
            return;
        }
    };
    if src.path == "/" {
        println!("cp: cannot copy the root directory.");
        return;
    }

    let dst = match resolve_dst(state, &src, dst_arg) {
        Ok(d) => d,
        Err(e) => {
            println!("cp: {}", e);
            return;
        }
    };
    let dst_path = dst.path();

    // Sanity guards.
    if dst.existing.is_some_and(|(n, _)| n == src.node) {
        println!("cp: '{}' and '{}' are the same file.", src_arg, dst_arg);
        return;
    }
    if dst_path.starts_with(&format!("{}/", src.path)) {
        println!(
            "cp: cannot copy '{}' into its own subdirectory '{}'.",
            src_arg, dst_arg
        );
        return;
    }

    // An existing destination is replaced, unless it is a directory.
    if let Some((_, ftype)) = dst.existing {
        if ftype == FileType::Directory {
            println!("cp: cannot overwrite directory '{}'.", dst_path);
            return;
        }
        if interactive && !prompt_overwrite(&dst_path) {
            return;
        }
        if let Err(e) = state.vfs().unlink(dst.dir.node, &dst.name) {
            println!("cp: cannot overwrite '{}': {}", dst_path, e);
            return;
        }
    }

    if let Err(e) = cp_item(
        state,
        src.node,
        &src.path,
        dst.dir.node,
        &dst.name,
        recursive,
        verbose,
    ) {
        println!("cp: {}", e);
    }
}

pub(super) fn do_mv(state: &mut State, args: Args) {
    let (flag_args, path_args): (Vec<_>, Vec<_>) = args.iter().partition(|a| a.starts_with('-'));
    if path_args.len() < 2 {
        println!("Usage: mv [-if] <from> <to>");
        return;
    }

    let interactive = flag_args.iter().any(|f: &&str| f.contains('i'));
    let force = flag_args.iter().any(|f: &&str| f.contains('f'));
    let src_arg = path_args[0];
    let dst_arg = path_args[1];

    // A symbolic link is moved itself, not its target.
    let src = match state.resolve(src_arg, false) {
        Ok(p) => p,
        Err(e) => {
            println!("mv: {}", e);
            return;
        }
    };
    if src.path == "/" {
        println!("mv: cannot move the root directory.");
        return;
    }
    if state.vfs().has_mounts_below(&src.path) {
        println!(
            "mv: cannot move '{}': Device or resource busy (it is or contains a mount point).",
            src.path
        );
        return;
    }

    let dst = match resolve_dst(state, &src, dst_arg) {
        Ok(d) => d,
        Err(e) => {
            println!("mv: {}", e);
            return;
        }
    };
    let dst_path = dst.path();

    if dst.existing.is_some_and(|(n, _)| n == src.node) || dst_path == src.path {
        println!("mv: '{}' and '{}' are the same file.", src_arg, dst_arg);
        return;
    }
    if dst_path.starts_with(&format!("{}/", src.path)) {
        println!(
            "mv: cannot move '{}' into its own subdirectory '{}'.",
            src_arg, dst_arg
        );
        return;
    }

    // Handle an existing destination.
    if let Some((existing, dst_ftype)) = dst.existing {
        // POSIX type-compatibility checks.
        if src.ftype == FileType::Directory && dst_ftype != FileType::Directory {
            println!(
                "mv: cannot overwrite non-directory '{}' with directory '{}'.",
                dst_path, src_arg
            );
            return;
        }
        if src.ftype != FileType::Directory && dst_ftype == FileType::Directory {
            println!(
                "mv: cannot overwrite directory '{}' with non-directory '{}'.",
                dst_path, src_arg
            );
            return;
        }
        if dst_ftype == FileType::Directory
            && !state
                .vfs()
                .read_dir(existing)
                .map(|l| l.is_empty())
                .unwrap_or(false)
        {
            println!("mv: cannot overwrite '{}': Directory not empty.", dst_path);
            return;
        }
        // -f suppresses the -i prompt.
        if interactive && !force && !prompt_overwrite(&dst_path) {
            return;
        }
        if let Err(e) = state.vfs().unlink(dst.dir.node, &dst.name) {
            println!("mv: cannot overwrite '{}': {}", dst_path, e);
            return;
        }
    }

    // Same file system: a real rename. Otherwise copy, then remove the
    // source, as mv(1) does across devices.
    if src.node.mount == dst.dir.node.mount {
        if let Err(e) = state
            .vfs()
            .rename(src.parent, &src.name, dst.dir.node, &dst.name)
        {
            println!("mv: {}", e);
        }
        return;
    }
    if let Err(e) = cp_item(
        state,
        src.node,
        &src.path,
        dst.dir.node,
        &dst.name,
        true,
        false,
    ) {
        println!("mv: {}", e);
        return;
    }
    if let Err(e) = rm_tree(state, src.parent, &src.name, src.node, &src.path, false) {
        println!(
            "mv: copied to '{}', but could not remove '{}': {}",
            dst_path, src.path, e
        );
    }
}

/// Write every mount with unsaved changes back to its image. Returns false
/// if any of them failed.
pub(super) fn save_all(state: &mut State, verbose: bool) -> bool {
    let mut ok = true;
    for id in state.vfs().dirty_mounts() {
        let (path, source) = match state.vfs().mount(id) {
            Ok(m) => (m.path.clone(), m.source.display().to_string()),
            Err(_) => continue,
        };
        match state.vfs().sync(id) {
            Ok(()) => {
                if verbose {
                    println!("{}: saved to {}.", path, source);
                }
            }
            Err(e) => {
                println!("{}: error saving to {}: {}", path, source, e);
                ok = false;
            }
        }
    }
    ok
}

pub(super) fn do_save(state: &mut State, _args: Args) {
    if state.vfs().dirty_mounts().is_empty() {
        println!("No unsaved changes.");
        return;
    }
    save_all(state, true);
}
