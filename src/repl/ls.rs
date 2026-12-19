//! List Command (ls) and Utilities
//!
//! © Stephen Marz
//! 8 June 2026
use super::{Args, State};
use crate::{fs::FileType, stat::make_combined_list, terminal, vfs::Node};
use std::collections::HashMap;

const MAX_LINE_SIZE: usize = 25;
const COLUMN_SPACING: usize = 3;

/// Look up the alias for `id` in `aliases`, falling back to the number itself.
pub fn alias_or_id(aliases: &HashMap<u32, String>, id: u32) -> String {
    aliases.get(&id).cloned().unwrap_or_else(|| id.to_string())
}

/// The reverse of [`alias_or_id`]: turn `s` into an id, either by finding an
/// alias named `s` or by parsing `s` as a number. As with GNU chown, a
/// matching name wins over a numeric reading.
pub fn id_from_alias(aliases: &HashMap<u32, String>, s: &str) -> Option<u32> {
    aliases
        .iter()
        .find_map(|(id, name)| (name == s).then_some(*id))
        .or_else(|| s.parse().ok())
}

/// Format one line of `ls -l` output for `node`.
fn long_line(state: &mut State, name: &str, node: Node, color: bool) -> Option<(String, FileType)> {
    // Borrow the fields separately rather than through `State::vfs()`: a
    // `&mut self` method would lock all of `state` for as long as `inode`
    // lives, so the alias maps could not be read alongside it.
    let State {
        vfs,
        ualias,
        galias,
        ..
    } = state;
    let vfs = vfs.get_mut();

    let symlink_target = match vfs.ftype(node) {
        Ok(FileType::Symlink) => vfs.read_symlink(node).ok(),
        _ => None,
    };
    let inode = match vfs.inode(node) {
        Ok(i) => i,
        Err(e) => {
            println!("{}: {}", name, e);
            return None;
        }
    };
    let ftype = inode.get_file_type();
    let size_field = match ftype {
        FileType::CharacterDevice | FileType::BlockDevice => {
            let (major, minor) = inode.get_node();
            format!("{:<2},{:>2}", major, minor)
        }
        _ => format!("{}", inode.get_size()),
    };
    let mut line = format!(
        "{}  {:<5}  {:<6} {:<6}  {:<9}  {:>5}  {}",
        make_combined_list(inode),
        inode.get_nlinks(),
        alias_or_id(ualias, inode.get_uid()),
        alias_or_id(galias, inode.get_gid()),
        size_field,
        node.ino,
        mk_string(name, ftype, color)
    );
    if let Some(target) = symlink_target {
        line += &format!(" -> {}", target);
    }
    Some((line, ftype))
}

fn run_ls(state: &mut State, entries: Vec<(String, Node)>, do_long: bool, color: bool) {
    if do_long {
        let mut list: Vec<(String, String, FileType)> = vec![];
        println!("Access      Links  User   Group   Bytes      Inode  Name");
        println!("~~~~~~~~~~  ~~~~~  ~~~~   ~~~~~   ~~~~~      ~~~~~  ~~~~");
        for (name, node) in entries {
            if let Some((line, ftype)) = long_line(state, &name, node, color) {
                list.push((name, line, ftype));
            }
        }
        list.sort_by(|(nx, _, lx), (ny, _, ly)| {
            lx.sort_order()
                .cmp(&ly.sort_order())
                .then_with(|| nx.cmp(ny))
        });
        list.iter().for_each(|(_, out, _)| println!("{}", out));
    } else {
        // Not long
        let mut list: Vec<(String, FileType)> = entries
            .into_iter()
            .map(|(name, node)| {
                let ftype = state.vfs().ftype(node).unwrap_or(FileType::Invalid);
                (name, ftype)
            })
            .collect();
        list.sort_by(|(nx, lx), (ny, ly)| {
            lx.sort_order()
                .cmp(&ly.sort_order())
                .then_with(|| nx.cmp(ny))
        });
        let mut cols: Vec<usize> = vec![];
        let mut line_size = 0;
        list.iter().enumerate().for_each(|(i, (name, _item_type))| {
            if line_size < MAX_LINE_SIZE {
                cols.push(0);
            }
            let x = i % cols.len();
            if name.len() > cols[x] {
                cols[x] = name.len();
                line_size += cols[x];
            }
        });
        list.iter().enumerate().for_each(|(i, (name, item_type))| {
            let x = i % cols.len();
            let padding = cols[x].saturating_sub(name.len()) + COLUMN_SPACING;
            let colored_name = mk_string(name, *item_type, color);
            print!("{}", colored_name);
            if x == cols.len() - 1 {
                println!();
            } else {
                (0..padding).for_each(|_| print!(" "));
            }
        });
        if !cols.is_empty() && !list.len().is_multiple_of(cols.len()) {
            println!();
        }
    }
}

pub(super) fn do_ls(state: &mut State, args: Args) {
    // Split options and the path
    let (flag_args, path_args): (Vec<_>, Vec<_>) =
        args.iter().partition(|a: &&&str| a.starts_with('-'));
    // Set the options
    let long = flag_args.iter().any(|f: &&str| f.contains('l'));
    let all = flag_args.iter().any(|f: &&str| f.contains('a'));
    let color = !state.no_color && !flag_args.iter().any(|f: &&str| f.contains('c'));

    // With no path, list the current directory.
    let path = path_args.first().copied().unwrap_or(".");
    let target = match state.resolve(path, true) {
        Ok(x) => x,
        Err(e) => {
            println!("{}", e);
            return;
        }
    };
    let entries: Vec<(String, Node)> = if target.ftype == FileType::Directory {
        let listing = match state.vfs().read_dir(target.node) {
            Ok(l) => l,
            Err(e) => {
                println!("{}: {}", target.path, e);
                return;
            }
        };
        let mut entries = Vec::with_capacity(listing.len() + 2);
        if all {
            entries.push((".".to_string(), target.node));
            entries.push(("..".to_string(), target.parent));
        }
        entries.extend(
            listing
                .into_iter()
                .filter(|e| all || !e.name.starts_with('.'))
                .map(|e| (e.name, e.node)),
        );
        entries
    } else {
        // Listing a single file shows just that file.
        vec![(path.to_string(), target.node)]
    };
    run_ls(state, entries, long, color);
}

pub fn mk_string(s: &str, file_type: FileType, color: bool) -> String {
    if !color {
        return s.to_string();
    }
    let color_code = get_ansi_color(file_type);
    format!("{}{}{}", color_code, s, terminal::ANSI_NORMAL)
}

pub fn get_ansi_color(file_type: FileType) -> &'static str {
    match file_type {
        FileType::Directory => terminal::bright::BLUE,
        FileType::CharacterDevice | FileType::BlockDevice => terminal::bright::YELLOW,
        FileType::Fifo => terminal::normal::YELLOW,
        FileType::Socket => terminal::bright::MAGENTA,
        FileType::Symlink => terminal::bright::CYAN,
        FileType::Invalid => terminal::bright::WHITE,
        FileType::Regular => terminal::ANSI_NORMAL,
    }
}
