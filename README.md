# File System Tool (fstool)

An interactive tool to create, read, or write file systems.

## Current Filesystems

File systems are plug-ins (see [Adding a File System](#adding-a-file-system)). Run `fstool --list-types` to see them.

| Type | Read | Write | Create (`-c`) | Notes |
|------|------|-------|---------------|-------|
| `minix` | yes | yes | yes | Minix 3 (V3 superblock, 60-byte names). Minimum size 32M. |
| `ext2`, `ext3`, `ext4` | yes | yes | yes | See [ext limitations](#ext234-limitations). |
| `fat`, `fat12`, `fat16`, `fat32`, `vfat` | yes | yes | yes | Long file names. `fat`/`vfat` picks FAT12/16/32 by size. No symlinks, hard links, devices, owners. |
| `exfat` | no | no | yes | In progress. |
| `mzfat` | yes | yes | yes | A simple FAT for teaching, with UNIX file types (symlinks, devices, FIFOs, sockets) and owners. No hard links. Specification: [MZFAT.adoc](MZFAT.adoc); checker: `tools/mzcheck.py`. |

The file system type of an image is detected automatically when it is opened.

### ext2/3/4 Limitations

* The journal is never replayed. An image whose journal needs recovery is opened read-only.
* Directories with an htree index (large directories created by Linux) can be read and have entries removed, but not added to.
* Images using features the driver does not understand (e.g., bigalloc, quota, encryption, casefold) are opened read-only.

## Source File

When running the tool, a source file will try to be read. This file will have a command line-by-line. Any command that cannot be executed will give a warning, but the file will be continue to be read. In this file, comments are specified by `#` or `//` and there are only line-comments.

The default name `$HOME/.config/fstoolrc` can be overridden by the `-s/--source` switch.

### Example Source File (fstoolrc)

```shell
echo Creating aliases...
# Alias ll as ls -l
alias ll ls -l
// Alias la as ls -a
alias la ls -a
# The break command stops futher evaluation of the file.
break
# This will not be evaluated since it comes after break.
alias lla ls -l -a
```

The command `break` will stop reading the file. This has little utility, but it allows you to incrementally add things to the source file.

## Switches

* `-c/--create` - Create a new file system of the given type.
* `-z/--size` - Used with create to give the size of the file to create.
* `-s/--source` - Source the given file at the start. Defaults to: `$HOME/.config/fstoolrc`.
* `-f/--fs-type` - File system type to create (defaults to `minix`), or to force when opening an image instead of detecting it.
* `-l/--list-types` - List the supported file system types and exit.
* `-r/--read-only` - Open the file system image read-only.
* `-n/--no-color` - Do not display colors. This is typically used force `ls -c`, which disables colors for the ls command.
* `-u/--uid` - Specify the creation UID. Defaults to 0 (root).
* `-g/--gid` - Specify the creation GID. Defaults to 0 (root).
* `-k/--umask` - Specify the creation mask. Defaults to `022`. Must be in octal (base 8).
* `-h/--help` - Prints the command line argument help.
* `-V/--version` - Prints the version and exits.

### Usage

```sh
fstool [switches] <file system image>
```

## Creating a File System

```sh
fstool -c -f ext4 -z 256M disk.img
fstool -c -f fat32 -z 1G usb.img
```

## Mounting

The image given on the command line is mounted at `/`. Other images can be mounted on any directory, just like Unix `mount`. The directory's own contents are hidden until the image is unmounted. Every command (`ls`, `cp`, `mv`, `du`, `df`, ...) works across mount points, so files can be copied from one file system to another.

```
mount [-r] [-t <type>] <image file> <directory>   # attach an image (-r: read-only)
mount                                             # list the mounted file systems
umount [-s | -d] <mount point | image file>       # detach (-s: save, -d: discard changes)
```

* `mv` within one file system is a rename. Across file systems, it copies and then removes the source.
* Hard links cannot cross file systems.
* Mount points cannot be removed or moved while something is mounted on them.
* You cannot unmount a file system that contains the current directory.
* `save` writes the changes of every mounted file system. On exit, you are asked to save if any mount has unsaved changes. When unmounting an image with unsaved changes, you are asked whether to save them (unless `-s` or `-d` is given).
* `remount-ro [path]` makes the file system holding `path` read-only.
* `df` shows every mounted file system. `stat` shows which file system a file is on. `istat` and `catblock` use the file system of the current directory.

## Interactive Commands

## Examples

```sh
~> fstool hdd.bin
hdd.bin: opened minix, read/write.
hdd.bin:/$ mkdir /mnt
hdd.bin:/$ mount usb.img /mnt
usb.img: mounted on /mnt type fat32 (rw).
hdd.bin:/$ cp -r /home/docs /mnt/
hdd.bin:/$ save
```

## Adding a File System

Each file system is a module that implements two traits from `src/fs/mod.rs`:

* `FsDriver`: a stateless plug-in with `probe` (does this image contain my file system?), `open` (returns a `FileSystem`), and optionally `mkfs`.
* `FileSystem`: an opened file system, addressed only by inode number and (directory inode, name) pairs: `read_dir`, `lookup`, `create`, `link`, `unlink`, `rename`, `read_file`, `write_file`, `truncate`, symlinks, `stats`, and `sync`. File systems without inodes (e.g., FAT) synthesize inode numbers. Path resolution and mount points are handled by the VFS layer (`src/vfs.rs`), so drivers never see paths.

Changes must stay in memory until `sync` is called; `src/image.rs` provides a write-back overlay for this. To register the new driver, add it to `DRIVERS` in `src/registry.rs`.
