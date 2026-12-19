//! File Removal Command (rm)
//!
//! © Stephen Marz
//! 8 June 2026
use super::{Args, State, prompt_with};
use crate::{fs::FileType, path::join_path, vfs::Node};
use std::io;

/// Remove `name` (at `path`) from directory `parent`, recursing into it first
/// if it is a directory (post-order: children are always unlinked before
/// their parent).
///
/// File systems mounted inside the tree are left alone: removing their mount
/// point fails as busy, as with `rm --one-file-system`.
pub(super) fn rm_tree(
    state: &mut State,
    parent: Node,
    name: &str,
    node: Node,
    path: &str,
    interactive: bool,
) -> io::Result<()> {
    if state.vfs().mount_at(node).is_some() {
        return Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            format!(
                "cannot remove '{}': Device or resource busy (mount point)",
                path
            ),
        ));
    }
    if state.vfs().ftype(node)? == FileType::Directory {
        let children = state.vfs().read_dir(node)?;
        for child in children {
            let child_path = join_path(path, &child.name);
            rm_tree(
                state,
                node,
                &child.name,
                child.node,
                &child_path,
                interactive,
            )?;
        }
    }

    if interactive && !prompt_with("delete", path) {
        // User said no — leave this node (and implicitly its now-absent
        // children) alone.  This matches GNU rm -i behaviour where saying
        // "no" to a directory after all its contents have been removed still
        // leaves the empty directory in place.
        return Ok(());
    }
    state.vfs().unlink(parent, name)
}

// Remove Command

pub(super) fn do_rm(state: &mut State, args: Args) {
    if args.is_empty() {
        println!("Usage: rm -[ifr] <path>");
        return;
    }

    let (flags, args): (Vec<&str>, Vec<&str>) =
        args.iter().partition(|x: &&&str| x.starts_with('-'));

    if args.is_empty() {
        println!("Usage: rm -[ifr] <path>");
        return;
    }

    let force = flags.iter().any(|x| x.contains('f'));
    let interactive = flags.iter().any(|x| x.contains('i')) && !force;
    // Accept both -r and -R (GNU convention).
    let recursive = flags.iter().any(|x| x.contains('r') || x.contains('R'));

    // A symbolic link is removed itself, never its target.
    let target = match state.resolve(args[0], false) {
        Ok(t) => t,
        Err(e) => {
            if !force {
                println!("{}", e);
            }
            return;
        }
    };
    if target.path == "/" {
        println!("rm: refusing to remove '/'.");
        return;
    }

    if target.ftype == FileType::Directory {
        if !recursive {
            println!("rm: cannot remove '{}': Is a directory.", target.path);
            return;
        }
        if let Err(e) = rm_tree(
            state,
            target.parent,
            &target.name,
            target.node,
            &target.path,
            interactive,
        ) {
            println!("rm: {}", e);
        }
        return;
    }

    if interactive && !prompt_with("delete", &target.path) {
        return;
    }
    if let Err(e) = state.vfs().unlink(target.parent, &target.name) {
        println!("rm: cannot remove '{}': {}", target.path, e);
    }
}
