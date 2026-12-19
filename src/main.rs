//! File System Tool (fstool) Entrance Point
//!
//! © Stephen Marz
//! 8 June 2026
use crate::{
    args::parse_size_string,
    repl::{prompt_overwrite, state::State},
    source::{SOURCE_SEARCH_PATHS, run_source},
    vfs::Vfs,
};
use args::Args;
use clap::Parser;
use std::{
    fs::File,
    path::{Path, PathBuf},
    process::ExitCode,
};

/// The file system created by `--create` when `--fs-type` is not given.
const DEFAULT_FS_TYPE: &str = "minix";

/// # Main function for fstool.
fn main() -> ExitCode {
    // Use clap to parse command line arguments.
    let args = Args::parse();

    if args.list_types {
        list_types();
        return ExitCode::SUCCESS;
    }
    // Clap guarantees a filename unless --list-types was given.
    let Some(filename) = args.filename.clone() else {
        return ExitCode::FAILURE;
    };

    // Create is a one and go option. So, we return out of create_fs, which is a helper.
    if args.create {
        return create_fs(&args, &filename);
    }
    if args.umask > 0o777 {
        eprintln!("Umask must be a valid octal number between 000 and 777.");
        return ExitCode::FAILURE;
    }
    let fs = match registry::open_image(&filename, !args.no_write, args.fs_type.as_deref()) {
        Ok(fs) => fs,
        Err(e) => {
            eprintln!("{}: {}", filename.display(), e);
            return ExitCode::FAILURE;
        }
    };
    if !args.no_write && !fs.is_writable() {
        eprintln!(
            "{}: the {} driver cannot write to this image; opening it read-only.",
            filename.display(),
            fs.name()
        );
    }
    let fs_name = fs.name().to_string();
    let vfs = Vfs::new(fs, filename.clone(), !args.no_write);
    let writable = vfs.mount(0).map(|m| m.writable).unwrap_or(false);
    println!(
        "{}: opened {}, {}.",
        filename.display(),
        fs_name,
        if writable { "read/write" } else { "read-only" }
    );

    // If we get here, let's get the REPL started.
    let mut rl_editor = State::new(filename, args.no_color, args.uid, args.gid, args.umask, vfs)
        .expect("unable to read file");

    // If the user specifies the source command, run them through the run command.
    // CLAP will ensure the no-source switch conflicts with the source switch.
    if let Some(source) = &args.source {
        if !source.exists() || !source.is_file() {
            eprintln!("{}: source file does not exist.", source.display());
            return ExitCode::FAILURE;
        }
        if let Err(e) = run_source(source, rl_editor.helper_mut().unwrap()) {
            eprintln!("{}: {}", source.display(), e);
        }
    }
    // Only try to find the source if the no-source switch was NOT specified.
    else if !args.no_source {
        let editor = rl_editor.helper_mut().unwrap();
        for source in SOURCE_SEARCH_PATHS.iter() {
            let source_path = Path::new(source);
            if run_source(source_path, editor).is_ok() {
                println!("Sourced '{}'.", source_path.display());
                break;
            }
        }
    }

    repl::repl(&mut rl_editor);
    ExitCode::SUCCESS
}

/// Print every registered file system driver.
fn list_types() {
    println!("Supported file systems:");
    for driver in registry::DRIVERS {
        println!(
            "  {:<6} {:<32} {}",
            driver.name(),
            driver.fs_types().join(", "),
            driver.description()
        );
    }
}

fn create_fs(args: &Args, filename: &PathBuf) -> ExitCode {
    let fs_type = args.fs_type.as_deref().unwrap_or(DEFAULT_FS_TYPE);
    let Some(driver) = registry::find(fs_type) else {
        eprintln!("{}", registry::unknown_type(fs_type));
        return ExitCode::FAILURE;
    };
    let file_size = match parse_size_string(&args.size) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("{}", e);
            return ExitCode::FAILURE;
        }
    };
    // Try to open the file read-only. This will see if the file already exists.
    // If it does, prompt the user and ask them if they want to overwrite it. If they do
    // then continue on, which will overwrite and truncate the old file.
    if File::options()
        .read(true)
        .create(false)
        .truncate(false)
        .open(filename)
        .is_ok()
        && !prompt_overwrite(&filename.to_string_lossy())
    {
        return ExitCode::SUCCESS;
    }
    let result = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(filename)
        .and_then(|mut fl| {
            fl.set_len(file_size)?;
            driver.mkfs(fs_type, &mut fl, file_size)?;
            fl.sync_all()
        });
    if let Err(r) = result {
        eprintln!("Failed to create filesystem: {}", r);
        // If we get here, we are the ones that created the file, so it's safe
        // to remove it if there is an error.
        let _ = std::fs::remove_file(filename);
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// Round `value` up to the next multiple of `align` (must be a power of two).
#[inline]
pub fn align_up(value: u64, align: u64) -> u64 {
    debug_assert!(align > 0 && align.is_power_of_two());
    (value + align - 1) & !(align - 1)
}

mod args;
mod bitmap;
mod cache;
// exFAT is a work in progress: much of its on-disk model is not used yet.
#[allow(dead_code)]
mod exfat;
mod ext;
mod fat;
mod filetype;
mod fs;
mod image;
mod minix;
mod mzfat;
mod path;
mod registry;
mod repl;
mod source;
mod stat;
mod terminal;
mod vfs;
