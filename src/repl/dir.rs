//! Directory Commands (e.g., mkdir, rmdir, chdir)
//!
//! © Stephen Marz
//! 8 June 2026
use super::Args;
use super::state::State;
use crate::fs::FileType;
use crate::path::{build_path_noderef, split_path};
use std::io::{self, BufRead, Write};

// Helpers

/// Prompt "mkdir: create directory 'path'? [y/N] " and return true if the
/// user replies "y" or "yes" (case-insensitive).  Any I/O error is treated
/// as a "no" so the caller can abort safely.
fn prompt_mkdir(path: &str) -> bool {
    print!("mkdir: create directory '{}'? [y/N] ", path);
    std::io::stdout().flush().ok();
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).ok();
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// Create one directory at `path` (absolute, or relative to the current
/// directory). The parent must exist.
fn mkdir_one(state: &mut State, path: &str) -> io::Result<()> {
    let (parent, name) = state.resolve_parent(path)?;
    let attr = state.attr(state.dir_umask());
    state
        .vfs()
        .create(parent.node, &name, FileType::Directory, &attr)?;
    Ok(())
}

pub(super) fn do_rmdir(state: &mut State, args: Args) {
    if args.len() != 1 {
        println!("Usage: rmdir <path>");
        return;
    }

    let target = match state.resolve(args[0], false) {
        Ok(p) => p,
        Err(e) => {
            println!("{}", e);
            return;
        }
    };
    if target.path == "/" {
        println!("rmdir: failed to remove '/': Device or resource busy.");
        return;
    }
    if target.ftype != FileType::Directory {
        println!(
            "rmdir: failed to remove '{}': Not a directory.",
            target.path
        );
        return;
    }
    if state.vfs().mount_at(target.node).is_some() {
        println!(
            "rmdir: failed to remove '{}': Device or resource busy (mount point).",
            target.path
        );
        return;
    }
    if let Err(e) = state.vfs().unlink(target.parent, &target.name) {
        println!("rmdir: failed to remove '{}': {}", target.path, e);
    }
}

pub(super) fn do_mkdir(state: &mut State, args: Args) {
    // Flags: -i = interactive (prompt before each create)
    //        -p = parents (create intermediate directories as needed)
    let (flags, paths): (Vec<&str>, Vec<&str>) = args.iter().partition(|a| a.starts_with('-'));
    if paths.len() != 1 {
        println!("Usage: mkdir [-ip] <path>");
        return;
    }
    let interactive = flags.iter().any(|f| f.contains('i'));
    let parents = flags.iter().any(|f| f.contains('p'));
    let path = paths[0];

    if parents {
        // Walk every component of the raw absolute path. Existing directories
        // are accepted; missing ones are created one at a time. Each prefix is
        // resolved afresh, so "." , "..", symbolic links, and mount points
        // inside the path all behave.
        let raw = build_path_noderef(&state.cwd, path);
        let mut prefix = String::new();
        for component in split_path(&raw) {
            prefix.push('/');
            prefix.push_str(component);
            match state.resolve(&prefix, true) {
                Ok(r) if r.ftype == FileType::Directory => {}
                Ok(_) => {
                    println!(
                        "mkdir: cannot create directory '{}': Not a directory.",
                        prefix
                    );
                    return;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    if interactive && !prompt_mkdir(&prefix) {
                        return;
                    }
                    if let Err(e) = mkdir_one(state, &prefix) {
                        println!("mkdir: cannot create directory '{}': {}", prefix, e);
                        return;
                    }
                }
                Err(e) => {
                    println!("mkdir: {}", e);
                    return;
                }
            }
        }
    } else {
        if state.resolve(path, false).is_ok() {
            println!("{}: File exists.", path);
            return;
        }
        if interactive && !prompt_mkdir(path) {
            return;
        }
        if let Err(e) = mkdir_one(state, path) {
            println!("mkdir: cannot create directory '{}': {}", path, e);
        }
    }
}

pub(super) fn do_chdir(state: &mut State, args: Args) {
    if args.is_empty() {
        println!("Usage: cd <path>");
        return;
    }
    let path = args[0];
    let to = match state.resolve(path, true) {
        Ok(x) => x,
        Err(e) => {
            println!("{}", e);
            return;
        }
    };
    if to.ftype != FileType::Directory {
        println!("{}: Not a directory.", path);
        return;
    }
    // The resolved path has no ".", "..", or symbolic links left in it.
    state.cwd = split_path(&to.path).iter().map(|s| s.to_string()).collect();
}
