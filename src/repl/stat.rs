//! REPL commands related to stat-ing inodes and disk usage.
//!
//! © Stephen Marz
//! 8 June 2026
use super::{Args, state::State};
use crate::{
    filetype::FileType,
    fs::InodeOperations,
    path::join_path,
    stat::{make_combined_list, unix_to_human},
    vfs::Node,
};

fn print_inode(inode: &dyn InodeOperations, entries: Option<usize>) {
    println!("File type: {}", inode.get_file_type().to_string());
    println!(
        "Mode     : {:03o} ({})",
        inode.get_mode(),
        make_combined_list(inode)
    );
    match inode.get_file_type() {
        FileType::Directory => {
            match entries {
                Some(n) => println!("Size     : {} bytes ({} entries)", inode.get_size(), n),
                None => println!("Size     : {} bytes", inode.get_size()),
            }
        }
        FileType::BlockDevice | FileType::CharacterDevice | FileType::Fifo | FileType::Socket => {}
        _ => {
            println!("Size     : {} bytes", inode.get_size());
        }
    }
    println!("UID      : {}", inode.get_uid());
    println!("GID      : {}", inode.get_gid());
    println!(
        "Nlinks   : {} {}",
        inode.get_nlinks(),
        if inode.get_nlinks() == 0 {
            "(not allocated)"
        }
        else {
            ""
        }
    );
    println!(
        "Atime    : {} ({})",
        inode.get_atime(),
        unix_to_human(inode.get_atime())
    );
    println!(
        "Mtime    : {} ({})",
        inode.get_mtime(),
        unix_to_human(inode.get_mtime())
    );
    println!(
        "Ctime    : {} ({})",
        inode.get_ctime(),
        unix_to_human(inode.get_ctime())
    );
    match inode.get_file_type() {
        FileType::BlockDevice | FileType::CharacterDevice => {
            let (major, minor) = inode.get_node();
            println!("Maj/Min  : {}/{}", major, minor);
        }
        FileType::Fifo | FileType::Socket => {}
        _ => {
            println!("Blocks   : {:?}", inode.get_blocks());
        }
    }
}

/// Print everything known about `node`.
fn stat_node(state: &mut State, node: Node) {
    // Count directory entries (including "." and "..") before borrowing the
    // inode.
    let entries = match state.vfs().ftype(node) {
        Ok(FileType::Directory) => state.vfs().read_dir(node).ok().map(|l| l.len() + 2),
        _ => None,
    };
    let fs_line = match state.vfs().mount(node.mount) {
        Ok(m) => format!("{} on {} ({})", m.fs.name(), m.path, m.source.display()),
        Err(_) => String::new(),
    };
    match state.vfs().inode(node) {
        Ok(inode) => {
            println!("Inode    : {}", node.ino);
            println!("File sys : {}", fs_line);
            print_inode(inode, entries);
        }
        Err(e) => println!("{}", e),
    }
}

pub(super) fn do_istat(state: &mut State, args: Args) {
    if args.len() != 1 {
        println!("Usage: istat <number>");
        return;
    }
    let ino = match args[0].parse::<u64>() {
        Ok(n) => n,
        Err(_) => {
            println!("{}: could not convert to number.", &args[0]);
            return;
        }
    };
    // Inode numbers are relative to the file system of the current directory.
    let mount = match state.cwd_mount() {
        Ok(m) => m,
        Err(e) => {
            println!("istat: {}", e);
            return;
        }
    };
    stat_node(state, Node { mount, ino });
}

pub(super) fn do_stat(state: &mut State, args: Args) {
    if args.len() != 1 {
        println!("Usage: stat <path>");
        return;
    }
    match state.resolve(args[0], true) {
        Ok(target) => stat_node(state, target.node),
        Err(e) => println!("{}", e),
    }
}

/// Format `bytes` for display.
///
/// Without `-h`: 1K-blocks, matching GNU `du` default.
/// With    `-h`: human-readable suffix (K / M / G / T).
fn format_size(bytes: u64, human: bool) -> String {
    if !human {
        // Round up to the next 1 KiB boundary — same as GNU du.
        return format!("{}", (bytes + 1023) / 1024);
    }
    const STEPS: &[(u64, &str)] = &[
        (1 << 40, "T"),
        (1 << 30, "G"),
        (1 << 20, "M"),
        (1 << 10, "K"),
    ];
    for &(limit, unit) in STEPS {
        if bytes >= limit {
            return format!("{:.1}{}", bytes as f64 / limit as f64, unit);
        }
    }
    format!("{}B", bytes)
}

struct DuOpts {
    human_readable: bool, // -h : human-readable sizes
    // -P is stored but the implementation always treats symlinks as opaque
    // (i.e. the physical / no-dereference behaviour) to avoid loops.
    // The flag is accepted for GNU compatibility.
    #[allow(dead_code)]
    physical: bool, // -P : don't dereference symlinks
    summarize: bool,          // -s : only print totals for each argument
    grand_total: bool,        // -c : print a grand total line at the end
    max_depth: Option<usize>, // -dN: only print entries <= N levels deep
    threshold: u64,           // -tN: skip entries smaller than N bytes
}

/// Walk `node` depth-first, accumulate disk usage, and append
/// `(display_path, total_bytes)` entries to `output` in **post-order**
/// (deepest children appear before their parents).
///
/// Symbolic links are never followed (equivalent to `-P`), which also
/// prevents loops. Mounted file systems are included, as with GNU du.
///
/// Returns the total bytes consumed by `node` and everything beneath it.
fn du_item(
    state: &mut State,
    node: Node,
    path: &str,
    depth: usize,
    opts: &DuOpts,
    output: &mut Vec<(String, u64)>,
) -> u64 {
    let blk = match state.vfs().fs(node.mount) {
        Ok(fs) => u64::max(fs.block_size(), 1),
        Err(_) => 1,
    };
    let (ftype, file_size) = match state.vfs().inode(node) {
        Ok(inode) => (inode.get_file_type(), inode.get_size()),
        Err(e) => {
            eprintln!("du: {}: {}", path, e);
            return 0;
        }
    };

    // Round file_size up to the next block boundary.
    let own_size = file_size.div_ceil(blk) * blk;

    // Regular files, devices, FIFOs, etc. contribute to their parent's total
    // but are only printed when they are the direct target (depth == 0).
    if ftype != FileType::Directory {
        if depth == 0 && own_size >= opts.threshold {
            output.push((path.to_string(), own_size));
        }
        return own_size;
    }

    let children = match state.vfs().read_dir(node) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("du: {}: {}", path, e);
            return own_size;
        }
    };

    let mut total = own_size;
    for child in children {
        let child_path = join_path(path, &child.name);
        total += du_item(state, child.node, &child_path, depth + 1, opts, output);
    }

    // Depth rules (mirroring GNU du):
    //   -s            → only depth 0 (the argument itself); equivalent to -d0
    //   -dN           → depths 0 through N inclusive
    //   (neither)     → all depths
    //
    // Note: -s takes precedence over -d if both are given.
    let within_depth = if opts.summarize {
        depth == 0
    }
    else {
        opts.max_depth.map_or(true, |d| depth <= d)
    };

    if within_depth && total >= opts.threshold {
        // Post-order: appended after all children have been appended above.
        output.push((path.to_string(), total));
    }

    total
}

pub(super) fn do_du(state: &mut State, args: Args) {
    // Split flags from path arguments
    let (flags, paths): (Vec<&str>, Vec<&str>) =
        args.into_iter().partition(|x: &&&str| x.starts_with('-'));

    // Flags
    let human_readable = flags.iter().any(|f| f.contains('h'));
    let physical = flags.iter().any(|f| f.contains('P'));
    let summarize = flags.iter().any(|f| f.contains('s'));
    let grand_total = flags.iter().any(|f| f.contains('c'));

    // -dN : maximum depth to display (0 means only the specified paths themselves)
    // Only the embedded form is supported (e.g. "-d2"), because a standalone
    // "-d 2" would place "2" in the `paths` list after the partition.
    let max_depth: Option<usize> = flags
        .iter()
        .filter_map(|f| {
            f.trim_start_matches('-')
                .strip_prefix('d')
                .and_then(|n| n.parse().ok())
        })
        .next();

    // -tN : threshold in bytes (skip entries smaller than this)
    let threshold: u64 = flags
        .iter()
        .filter_map(|f| {
            f.trim_start_matches('-')
                .strip_prefix('t')
                .and_then(|n| n.parse().ok())
        })
        .next()
        .unwrap_or(0);

    let opts = DuOpts {
        human_readable,
        physical,
        summarize,
        grand_total,
        max_depth,
        threshold,
    };

    // Resolve target paths
    // If no paths were given, default to the current working directory.
    let paths = if paths.is_empty() { vec!["."] } else { paths };
    let targets: Vec<(String, Node)> = paths
        .iter()
        .filter_map(|p| {
            match state.resolve(p, true) {
                Ok(r) => Some((r.path, r.node)),
                Err(e) => {
                    println!("du: {}: {}", p, e);
                    None
                }
            }
        })
        .collect();

    // Run du on each target
    let mut grand_bytes: u64 = 0;

    for (path, node) in &targets {
        let mut output: Vec<(String, u64)> = Vec::new();
        let total = du_item(state, *node, path, 0, &opts, &mut output);
        grand_bytes += total;

        // Output is already in post-order (children before parents).
        for (path, size) in &output {
            println!("{}\t{}", format_size(*size, opts.human_readable), path);
        }
    }

    // Grand total (-c)
    if opts.grand_total {
        println!("{}\ttotal", format_size(grand_bytes, opts.human_readable));
    }
}
