//! Miscellaneous Commands, such as setuid, setgid, etc.
//!
//! © Stephen Marz
//! 8 June 2026
use super::{Args, State, ls::id_from_alias};
use crate::{
    fs::FileType,
    stat,
    vfs::{Node, Resolved},
};
use chrono::Local;
use std::io;

pub(super) fn do_users(state: &mut State, _args: Args) {
    if state.ualias.is_empty() {
        println!("No user aliases found.");
        return;
    }
    let mut a = state.ualias.iter().collect::<Vec<(&u32, &String)>>();
    a.sort();
    println!("User Aliases\n~~~~~~~~~~~~");
    for (uid, name) in a {
        println!("   {:<4} -> {}", uid, name);
    }
}

pub(super) fn do_groups(state: &mut State, _args: Args) {
    if state.galias.is_empty() {
        println!("No group aliases found.");
        return;
    }
    let mut a = state.galias.iter().collect::<Vec<(&u32, &String)>>();
    a.sort();
    println!("Group Aliases\n~~~~~~~~~~~~~");
    for (gid, name) in a {
        println!("   {:<4} -> {}", gid, name);
    }
}

pub(super) fn do_ualias(state: &mut State, args: Args) {
    if args.is_empty() {
        println!("Usage: ualias <uid> [name]");
        println!("   Empty [name] will delete the alias.");
        return;
    }
    let uid_result = match args[0].parse::<u32>() {
        Ok(u) => u,
        Err(_) => {
            println!("{}: could not convert UID to number.", args[0]);
            return;
        }
    };
    if args.len() == 1 {
        if let Some(v) = state.ualias.get(&uid_result) {
            println!("{} -> '{}'", uid_result, v);
        } else {
            println!("{}: UID not found in alias list.", uid_result);
        }
        return;
    }
    let s = String::from(args[1]);
    state.ualias.insert(uid_result, s);
}

pub(super) fn do_galias(state: &mut State, args: Args) {
    if args.is_empty() {
        println!("Usage: galias <gid> [name]");
        println!("   Empty [name] will delete the alias.");
        return;
    }
    let gid_result = match args[0].parse::<u32>() {
        Ok(u) => u,
        Err(_) => {
            println!("{}: could not convert GID to number.", args[0]);
            return;
        }
    };
    if args.len() == 1 {
        if let Some(v) = state.galias.remove(&gid_result) {
            println!("{} -> {}: Alias deleted.", gid_result, v);
        } else {
            println!("{}: GID not found in alias list.", gid_result);
        }
        return;
    }
    let s = String::from(args[1]);
    state.galias.insert(gid_result, s);
}

pub(super) fn do_uid(state: &mut State, args: Args) {
    if args.is_empty() {
        println!("{}", state.uid);
        return;
    }
    let uid_result = match args[0].parse::<u32>() {
        Ok(u) => u,
        Err(_) => {
            println!("{}: could not convert UID to number.", args[0]);
            return;
        }
    };
    state.uid = uid_result;
}

pub(super) fn do_gid(state: &mut State, args: Args) {
    if args.is_empty() {
        println!("{}", state.gid);
        return;
    }
    let gid_result = match args[0].parse::<u32>() {
        Ok(g) => g,
        Err(_) => {
            println!("{}: could not convert GID to number.", args[0]);
            return;
        }
    };
    state.gid = gid_result;
}

pub(super) fn do_umask(state: &mut State, args: Args) {
    if args.is_empty() {
        println!("{:<03o}", state.umask);
        return;
    }
    let mask_result = match u16::from_str_radix(args[0], 8) {
        Ok(m) if m & !0o777 != 0 => {
            println!(
                "umask: invalid mask: {:o}. Mask must be an octal number.",
                m
            );
            return;
        }
        Ok(m) => m & 0o777,
        Err(_) => {
            println!("umask: invalid mask: {}. Must be an octal number.", args[0]);
            return;
        }
    };
    state.umask = mask_result;
}

/// Print usage statistics for one mount.
fn print_df(state: &mut State, id: usize) {
    let (source, path, writable) = match state.vfs().mount(id) {
        Ok(m) => (m.source.display().to_string(), m.path.clone(), m.writable),
        Err(_) => return,
    };
    let (name, stats) = match state.vfs().fs(id) {
        Ok(fs) => (fs.name().to_string(), fs.stats()),
        Err(e) => {
            println!("{}: {}", path, e);
            return;
        }
    };
    println!(
        "{} on {} type {} ({})",
        source,
        path,
        name,
        if writable { "rw" } else { "ro" }
    );
    let stats = match stats {
        Ok(s) => s,
        Err(e) => {
            println!("   {}", e);
            return;
        }
    };
    let pct = |part: u64, total: u64| {
        if total == 0 {
            0.0
        } else {
            part as f64 * 100.0 / total as f64
        }
    };
    let inode_data = stats.inodes;
    let block_data = stats.blocks;
    let bsize = stats.block_size;
    if inode_data.total() == 0 {
        println!("No inode table (inodes are created as needed).");
    } else {
        println!("{} inodes.", inode_data.total());
        println!(
            "   {} taken ({:.2}%).",
            inode_data.taken,
            pct(inode_data.taken, inode_data.total())
        );
        println!(
            "   {} free ({:.2}%).",
            inode_data.free,
            pct(inode_data.free, inode_data.total())
        );
    }
    println!(
        "{} blocks ({} total bytes / {} byte block size).",
        block_data.total(),
        bsize * block_data.total(),
        bsize
    );
    println!(
        "   {} taken ({} bytes) ({:.2}%).",
        block_data.taken,
        block_data.taken * bsize,
        pct(block_data.taken, block_data.total())
    );
    println!(
        "   {} free ({} bytes) ({:.2}%).",
        block_data.free,
        block_data.free * bsize,
        pct(block_data.free, block_data.total())
    );
}

pub(super) fn do_df(state: &mut State, args: Args) {
    if let Some(path) = args.first() {
        // Only the file system holding the given path.
        match state.resolve(path, true) {
            Ok(r) => print_df(state, r.node.mount),
            Err(e) => println!("{}", e),
        }
        return;
    }
    let ids = state.vfs().mount_ids();
    for (i, id) in ids.into_iter().enumerate() {
        if i > 0 {
            println!();
        }
        print_df(state, id);
    }
}

pub(super) fn do_chmod(state: &mut State, args: Args) {
    if args.len() < 2 {
        println!("Usage: chmod <mode> <path>");
        println!("  mode: octal (e.g. 755) or");
        println!("    symbolic (e.g. u+x, a=rw, u+s,g-w)");
        println!("      symbolic modes can be comma-separated for multiple operations.");
        return;
    }

    // Resolve the target path, following symlinks.
    let target = match state.resolve(args[1], true) {
        Ok(x) => x,
        Err(e) => {
            println!("{}", e);
            return;
        }
    };

    // Read the current inode so we can derive the new mode from the old one
    // (needed for symbolic ops like '+' and '-').
    let current_mode = match state.vfs().inode(target.node) {
        Ok(inode) => inode.get_mode(),
        Err(e) => {
            println!("{}", e);
            return;
        }
    };
    let is_dir = target.ftype == FileType::Directory;

    // Parse the mode string (octal or symbolic).
    let new_perm_bits = match stat::parse_symbolic_mode(args[0], current_mode, is_dir) {
        Ok(bits) => bits,
        Err(e) => {
            println!("{}", e);
            return;
        }
    };

    let now = Local::now().timestamp() as u64;
    match state.vfs().inode_mut(target.node) {
        Ok(inode) => {
            inode.set_mode(new_perm_bits);
            inode.set_ctime(now);
        }
        Err(e) => println!("{}", e),
    }
}

pub(super) fn do_chown(state: &mut State, args: Args) {
    if args.len() < 2 {
        println!("Usage: chown <owner>[:group] <path>");
        return;
    }
    // Parse the owner and group
    let owner_group: Vec<&str> = args[0].split(':').collect();
    if owner_group.len() > 2 {
        println!("Invalid owner/group format. Use <owner>:<group>.");
        return;
    }
    let owner_str = owner_group[0];
    let owner_result = match id_from_alias(&state.ualias, owner_str) {
        Some(o) => o,
        None => {
            println!("{}: not a UID or user alias.", owner_str);
            return;
        }
    };
    let group_result = match owner_group.get(1) {
        None => None,
        Some(group) => match id_from_alias(&state.galias, group) {
            Some(g) => Some(g),
            None => {
                println!("{}: not a GID or group alias.", group);
                return;
            }
        },
    };
    let target = match state.resolve(args[1], true) {
        Ok(x) => x,
        Err(e) => {
            println!("{}", e);
            return;
        }
    };
    let now = Local::now().timestamp() as u64;
    match state.vfs().inode_mut(target.node) {
        Ok(inode) => {
            inode.set_uid(owner_result);
            if let Some(g) = group_result {
                inode.set_gid(g);
            }
            inode.set_ctime(now);
        }
        Err(e) => println!("{}", e),
    }
}

/// A minimal xorshift64 PRNG.  Not cryptographically secure, but more than
/// adequate for filling a file with non-repeating test data, and requires no
/// external crates.
struct Xorshift64 {
    state: u64,
}

impl Xorshift64 {
    /// Seed from the number of nanoseconds since the Unix epoch.  Falls back
    /// to a hard-coded odd constant if the system clock is unavailable.
    fn from_system_time() -> Self {
        let now = Local::now();
        let secs = now.timestamp() as u64;
        let nanos = now.timestamp_subsec_nanos() as u64;
        let seed = nanos ^ secs.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        Self {
            state: if seed == 0 {
                0xdead_beef_cafe_f00d
            } else {
                seed
            },
        }
    }

    /// Produce the next pseudo-random u64.
    #[inline]
    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    /// Fill `buf` with pseudo-random bytes.
    fn fill(&mut self, buf: &mut [u8]) {
        let mut i = 0;
        while i + 8 <= buf.len() {
            buf[i..i + 8].copy_from_slice(&self.next_u64().to_le_bytes());
            i += 8;
        }
        // Handle the remaining 0-7 bytes.
        if i < buf.len() {
            let tail = self.next_u64().to_le_bytes();
            let end = buf.len() - i;
            buf[i..].copy_from_slice(&tail[..end]);
        }
    }
}

/// Find the regular file at `path`, creating it (empty) if it does not
/// exist.
pub(super) fn open_or_create_file(state: &mut State, path: &str) -> io::Result<Node> {
    match state.resolve(path, true) {
        Ok(r) if r.ftype == FileType::Regular => Ok(r.node),
        Ok(r) if r.ftype == FileType::Directory => Err(io::Error::new(
            io::ErrorKind::IsADirectory,
            format!("{}: Is a directory.", r.path),
        )),
        Ok(r) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{}: Not a regular file.", r.path),
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let (parent, name) = state.resolve_parent(path)?;
            let attr = state.attr(state.file_umask());
            state
                .vfs()
                .create(parent.node, &name, FileType::Regular, &attr)
        }
        Err(e) => Err(e),
    }
}

/// Replace the contents of the file at `path` (creating it if needed) with
/// `data`.
fn write_whole_file(state: &mut State, path: &str, data: &[u8]) -> io::Result<()> {
    let node = open_or_create_file(state, path)?;
    // This grows or shrinks the file, allocating / freeing blocks as needed.
    state.vfs().truncate(node, data.len() as u64)?;
    if !data.is_empty() {
        state.vfs().write_file(node, 0, data)?;
    }
    let now = Local::now().timestamp() as u64;
    let inode = state.vfs().inode_mut(node)?;
    inode.set_mtime(now);
    inode.set_ctime(now);
    Ok(())
}

pub(super) fn do_randomb(state: &mut State, args: Args) {
    // args[0] = number of bytes
    // args[1] = destination path
    if args.len() < 2 {
        println!("Usage: randbytes <size> <remote path>");
        return;
    }

    let byte_count: u64 = match args[0].parse() {
        Ok(n) => n,
        Err(_) => {
            println!("{}: invalid byte count.", args[0]);
            return;
        }
    };

    let mut rng = Xorshift64::from_system_time();
    let mut buf = vec![0u8; byte_count as usize];
    rng.fill(&mut buf);
    if let Err(e) = write_whole_file(state, args[1], &buf) {
        println!("{}", e);
    }
}

pub(super) fn do_randomt(state: &mut State, args: Args) {
    // args[0] = number of bytes   args[1] = destination path
    if args.len() < 2 {
        println!("Usage: randtext <size> <remote path>");
        return;
    }

    // Parse byte count
    let byte_count: u64 = match args[0].parse() {
        Ok(n) => n,
        Err(_) => {
            println!("{}: invalid byte count.", args[0]);
            return;
        }
    };

    // Generate random printable ASCII text
    const ALPHABET: &[u8] = b" !\"#$%&'()*+,-./0123456789:;<=>?@\
          ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`\
          abcdefghijklmnopqrstuvwxyz{|}~\n";

    let mut rng = Xorshift64::from_system_time();
    let mut buf = vec![0u8; byte_count as usize];

    let mut i = 0;
    while i < buf.len() {
        let rnd = rng.next_u64();
        for shift in [0u32, 8, 16, 24, 32, 40, 48, 56] {
            if i >= buf.len() {
                break;
            }
            let b = ((rnd >> shift) & 0xFF) as usize;
            buf[i] = ALPHABET[b % ALPHABET.len()];
            i += 1;
        }
    }

    if let Err(e) = write_whole_file(state, args[1], &buf) {
        println!("{}", e);
    }
}

pub(super) fn do_mknod(state: &mut State, args: Args) {
    fn mknod_usage() {
        println!("Usage: mknod <name> <type> <major> <minor>");
        println!("  type: b (block device); c (character device); p (pipe/FIFO); s (socket)");
    }
    if args.len() < 2 {
        mknod_usage();
        return;
    }

    // Parse type
    let ftype = match args[1] {
        "b" | "block" => FileType::BlockDevice,
        "c" | "char" => FileType::CharacterDevice,
        "p" | "pipe" | "fifo" => FileType::Fifo,
        "s" | "socket" => FileType::Socket,
        other => {
            println!(
                "{}: invalid node type. Use 'b' (block), 'c' (char), 'p' (pipe/FIFO), or 's' (socket).",
                other
            );
            return;
        }
    };

    let is_device = ftype == FileType::BlockDevice || ftype == FileType::CharacterDevice;
    if is_device && args.len() < 4 {
        mknod_usage();
        return;
    }

    // Parse major / minor
    let (major, minor) = if is_device {
        let major: u16 = match args[2].parse() {
            Ok(n) => n,
            Err(_) => {
                println!("{}: invalid major number.", args[2]);
                return;
            }
        };
        let minor: u16 = match args[3].parse() {
            Ok(n) => n,
            Err(_) => {
                println!("{}: invalid minor number.", args[3]);
                return;
            }
        };
        (major, minor)
    } else {
        (0, 0)
    };

    if state.resolve(args[0], false).is_ok() {
        println!("{}: File exists.", args[0]);
        return;
    }
    let result = state.resolve_parent(args[0]).and_then(|(parent, name)| {
        let mut attr = state.attr(state.file_umask());
        attr.rdev = (major, minor);
        state.vfs().create(parent.node, &name, ftype, &attr)
    });
    if let Err(e) = result {
        println!("{}", e);
    }
}

/// Create the symbolic link `link` pointing at `target`.
fn make_symlink(state: &mut State, target: &str, link: &str) -> io::Result<()> {
    let (parent, name) = state.resolve_parent(link)?;
    // Symlinks typically have 777 permissions; the target's permissions
    // govern access.
    let attr = state.attr(0o777);
    state.vfs().symlink(parent.node, &name, target, &attr)?;
    Ok(())
}

/// Create the hard link `link` to the existing `target`.
fn make_hardlink(state: &mut State, target: &Resolved, link: &str) -> io::Result<()> {
    if target.ftype == FileType::Directory {
        return Err(io::Error::new(
            io::ErrorKind::IsADirectory,
            format!("{}: Cannot hard link to a directory.", target.path),
        ));
    }
    let (parent, name) = state.resolve_parent(link)?;
    state.vfs().link(parent.node, &name, target.node)
}

pub(super) fn do_ln(state: &mut State, args: Args) {
    let (flag_args, path_args) = args
        .iter()
        .partition::<Vec<&str>, _>(|f| f.starts_with('-'));
    if path_args.len() != 2 {
        println!("Usage: ln -[sf] <target path> <link path>");
        return;
    }
    let soft = flag_args.iter().any(|f| f.contains('s'));
    let force = flag_args.iter().any(|f| f.contains('f'));
    let target = path_args[0];
    let link = path_args[1];

    // For a hard link, the target must exist now (a symbolic link as the
    // target is linked itself, as with GNU ln).
    let hard_target = if soft {
        None
    } else {
        match state.resolve(target, false) {
            Ok(t) => Some(t),
            Err(e) => {
                println!("{}", e);
                return;
            }
        }
    };

    if let Ok(existing) = state.resolve(link, false) {
        // File already exists: force it?
        if !force {
            println!("{}: File exists.", link);
            return;
        }
        if existing.ftype == FileType::Directory {
            println!("{}: Is a directory.", existing.path);
            return;
        }
        if let Err(e) = state.vfs().unlink(existing.parent, &existing.name) {
            println!("{}", e);
            return;
        }
    }

    let result = match hard_target {
        None => make_symlink(state, target, link),
        Some(t) => make_hardlink(state, &t, link),
    };
    if let Err(e) = result {
        println!("{}", e);
    }
}

pub(super) fn do_touch(state: &mut State, args: Args) {
    if args.len() != 1 {
        println!("Usage: touch <file>");
        return;
    }

    let now = Local::now().timestamp() as u64;
    let result = match state.resolve(args[0], true) {
        // File already exists: update timestamps only.
        Ok(existing) => {
            state.vfs().inode_mut(existing.node).map(|inode| {
                inode.set_atime(now);
                inode.set_mtime(now);
                // ctime changes whenever metadata changes (POSIX).
                inode.set_ctime(now);
            })
        }
        // File does not exist: create an empty regular file.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            open_or_create_file(state, args[0]).map(|_| ())
        }
        Err(e) => Err(e),
    };
    if let Err(e) = result {
        println!("{}", e);
    }
}

pub(super) fn do_remount_ro(state: &mut State, args: Args) {
    // The mount holding the given path, or the current directory.
    let path = args.first().copied().unwrap_or(".");
    let id = match state.resolve(path, true) {
        Ok(r) => r.node.mount,
        Err(e) => {
            println!("{}", e);
            return;
        }
    };
    let (mount_path, writable, dirty) = match state.vfs().mount(id) {
        Ok(m) => (m.path.clone(), m.writable, m.dirty),
        Err(e) => {
            println!("{}", e);
            return;
        }
    };
    if !writable {
        println!("{}: already read-only.", mount_path);
        return;
    }
    if dirty {
        println!(
            "{}: cannot remount read-only: there are unsaved changes.",
            mount_path
        );
        return;
    }
    match state.vfs().set_writable(id, false) {
        Ok(()) => println!("{}: remounted read-only.", mount_path),
        Err(e) => println!("{}", e),
    }
}
