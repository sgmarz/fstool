//! Printing Files Commands (e.g., cat, hexdump)
//!
//! © Stephen Marz
//! 8 June 2026
use super::{Args, State};
use crate::{fs::FileType, vfs::Resolved};
use std::io::{self, Write};

const BUFFER_SIZE: u64 = 4096;
const DEFAULT_HEAD_BYTES: u64 = 512;
const NUM_BYTES_PER_LINE: usize = 16;

/// Resolve `path` (following links) and make sure it is a regular file.
/// Prints the problem and returns None otherwise. On success, also returns
/// the file's size.
pub(super) fn open_regular(state: &mut State, path: &str) -> Option<(Resolved, u64)> {
    let target = match state.resolve(path, true) {
        Ok(x) => x,
        Err(e) => {
            println!("{}", e);
            return None;
        }
    };
    match target.ftype {
        FileType::Regular => {}
        FileType::Directory => {
            println!("{}: Is a directory.", target.path);
            return None;
        }
        _ => {
            println!("{}: Not a regular file.", target.path);
            return None;
        }
    }
    let size = match state.vfs().inode(target.node) {
        Ok(i) => i.get_size(),
        Err(e) => {
            println!("{}: I/O Error: {}", target.path, e);
            return None;
        }
    };
    Some((target, size))
}

/// Copy the first `limit` bytes of a file to stdout.
fn print_file(state: &mut State, target: &Resolved, limit: u64) -> io::Result<()> {
    let mut buffer = vec![0u8; u64::min(limit, BUFFER_SIZE) as usize];
    let mut stdout = io::stdout().lock();
    let mut offset = 0u64;
    while offset < limit {
        let want = u64::min(buffer.len() as u64, limit - offset) as usize;
        let n = state
            .vfs()
            .read_file(target.node, offset, &mut buffer[..want])?;
        if n == 0 {
            break;
        }
        stdout.write_all(&buffer[..n as usize])?;
        offset += n;
    }
    stdout.flush()
}

pub(super) fn do_cat(state: &mut State, args: Args) {
    if args.is_empty() {
        println!("Usage: cat <path>");
        return;
    }
    let Some((target, size)) = open_regular(state, args[0]) else {
        return;
    };
    if let Err(e) = print_file(state, &target, size) {
        println!();
        println!("{}: I/O Error: {}", target.path, e);
    }
}

pub(super) fn do_catsymlink(state: &mut State, args: Args) {
    if args.is_empty() {
        println!("Usage: catsymlink <path>");
        return;
    }
    let target = match state.resolve(args[0], false) {
        Ok(t) => t,
        Err(e) => {
            println!("{}", e);
            return;
        }
    };
    if target.ftype != FileType::Symlink {
        println!("{}: Not a symbolic link.", target.path);
        return;
    }
    match state.vfs().read_symlink(target.node) {
        Ok(link_value) => println!("{}", link_value),
        Err(e) => println!("{}: I/O Error: {}", target.path, e),
    }
}

pub(super) fn do_catblock(state: &mut State, args: Args) {
    if args.is_empty() {
        println!("Usage: catblock <block number>");
        return;
    }
    let block_num = match args[0].parse::<u64>() {
        Ok(x) => x,
        Err(e) => {
            eprintln!("{}: {}", args[0], e);
            return;
        }
    };
    // Blocks are read from the file system holding the current directory.
    let result = state.cwd_mount().and_then(|mount| {
        let fs = state.vfs().fs(mount)?;
        let mut buffer = vec![0u8; fs.block_size() as usize];
        fs.read_block(block_num, &mut buffer)?;
        Ok(buffer)
    });
    let buffer = match result {
        Ok(b) => b,
        Err(e) => {
            println!("catblock error: {}.", e);
            return;
        }
    };
    for i in (0..buffer.len()).step_by(NUM_BYTES_PER_LINE) {
        let line_bytes = &buffer[i..];
        hex_dump_line(i as u64, line_bytes);
    }
    println!("{:<08x}", buffer.len());
}

pub(super) fn do_head(state: &mut State, args: Args) {
    let (num_bytes, path) = match args.len() {
        0 => {
            println!("Usage: head [bytes ({})] <path>", DEFAULT_HEAD_BYTES);
            return;
        }
        1 => (DEFAULT_HEAD_BYTES, args[0]),
        _ => {
            let bytes = match args[0].parse::<u64>() {
                Ok(x) => x,
                Err(e) => {
                    eprintln!("{}: {}", args[0], e);
                    return;
                }
            };
            (bytes, args[1])
        }
    };
    let Some((target, size)) = open_regular(state, path) else {
        return;
    };
    // If there is no size, just return. It's not an error.
    let size = u64::min(size, num_bytes);
    if size == 0 {
        return;
    }
    if let Err(e) = print_file(state, &target, size) {
        println!();
        println!("{}: I/O Error: {}", target.path, e);
        return;
    }
    println!();
}

pub(super) fn do_hexdump(state: &mut State, args: Args) {
    const MAX_SIZE: u64 = BUFFER_SIZE * 10;
    if args.is_empty() {
        println!("Usage: hexdump [start-finish] <remote path>");
        return;
    }
    let (start, finish, name) = if args.len() > 1 {
        let start_finish = args[0].split_once('-');
        if start_finish.is_none() {
            if let Ok(bytes) = args[0].parse::<u64>() {
                (0, bytes, args[1])
            }
            else {
                println!("{}: could not parse start or finish.", args[0]);
                return;
            }
        }
        else {
            let (start, finish) = start_finish.unwrap();
            match (start.parse::<u64>(), finish.parse::<u64>()) {
                (Ok(s), Ok(f)) => (s, f, args[1]),
                (Ok(s), Err(_)) => (s, s + MAX_SIZE, args[1]),
                (Err(_), Ok(f)) => (0, f, args[1]),
                _ => {
                    println!("{}: could not convert start or finish.", args[0]);
                    return;
                }
            }
        }
    }
    else {
        (0, MAX_SIZE, args[0])
    };
    let Some((target, file_size)) = open_regular(state, name) else {
        return;
    };
    let finish = u64::min(finish, file_size);
    let size = finish.saturating_sub(start);
    let mut buffer = vec![0u8; NUM_BYTES_PER_LINE];
    let mut done = 0u64;
    while done < size {
        let offset = start + done;
        let want = u64::min(NUM_BYTES_PER_LINE as u64, size - done) as usize;
        match state
            .vfs()
            .read_file(target.node, offset, &mut buffer[..want])
        {
            Ok(0) => break,
            Ok(num) => {
                hex_dump_line(offset, &buffer[..num as usize]);
                done += num;
            }
            Err(e) => {
                println!("{}", e);
                return;
            }
        }
    }
    println!("{:<08x}", start + done);
}

fn hex_dump_line(line_offset: u64, buffer: &[u8]) {
    let num_bytes = usize::min(NUM_BYTES_PER_LINE, buffer.len());
    let rem = NUM_BYTES_PER_LINE - num_bytes;
    print!("{:>08x}  ", line_offset);
    (0..usize::min(8, num_bytes)).for_each(|i| {
        print!("{:02x} ", buffer[i]);
    });
    print!("   ");
    (usize::min(8, num_bytes)..num_bytes).for_each(|i| {
        print!("{:02x} ", buffer[i]);
    });
    (0..rem).for_each(|_| print!("   "));
    print!("  |");
    let to_printable = |baddr: &u8| {
        match *baddr {
            b if b.is_ascii_graphic() => b as char,
            b if b == b' ' => ' ',
            _ => '.',
        }
    };
    buffer[..num_bytes]
        .iter()
        .map(to_printable)
        .for_each(|b| print!("{}", b));
    println!("|");
}
