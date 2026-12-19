//! # Virtual File System Layer
//! ## Overview
//! The VFS stitches several opened file systems into one directory hierarchy.
//! The image given on the command line is mounted at `/`; further images can
//! be mounted on any directory with the `mount` command, hiding the
//! directory's own contents until they are unmounted, just like Unix.
//!
//! Nodes are named by [`Node`], a (mount, inode) pair, so inode numbers from
//! different file systems never collide. Paths are resolved here (following
//! symbolic links and crossing mount points); the file systems themselves
//! only ever see inode numbers and names.
//!
//! The VFS also enforces read-only mounts and tracks, per mount, whether
//! there are changes that have not been saved to the image yet.
//! ## Authors
//! © Stephen Marz - 19 December 2026
use crate::{
    fs::{DirEntry, FileSystem, FileType, InodeOperations, NewAttr},
    path::{build_path_noderef, join_path, split_path},
};
use std::{
    collections::VecDeque,
    io,
    path::{Path, PathBuf},
};

/// How many symbolic links may be followed while resolving one path.
const MAX_SYMLINKS: usize = 40;

/// A node in the combined hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Node {
    /// Index of the mount in the mount table.
    pub mount: usize,
    /// Inode number within that mount's file system.
    pub ino: u64,
}

/// One mounted file system.
pub struct Mount {
    pub fs: Box<dyn FileSystem>,
    /// The image file on the host.
    pub source: PathBuf,
    /// Where it is mounted in the hierarchy.
    pub path: String,
    /// Whether changes are allowed.
    pub writable: bool,
    /// Whether there are unsaved changes.
    pub dirty: bool,
    /// The directory hidden by this mount (None for the root mount).
    covered: Option<Node>,
}

/// A path resolved to a node.
#[derive(Debug, Clone)]
pub struct Resolved {
    /// The canonical absolute path (no `.`, `..`, or followed symlinks).
    pub path: String,
    pub node: Node,
    pub ftype: FileType,
    /// The directory containing the node. The root's parent is itself.
    pub parent: Node,
    /// The node's name in `parent` (empty for the root).
    pub name: String,
}

/// A directory entry with mount points already crossed.
#[derive(Debug, Clone)]
pub struct VEntry {
    pub name: String,
    pub node: Node,
    pub ftype: FileType,
}

fn not_found(path: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("{}: No such file or directory.", path),
    )
}

fn read_only(m: &Mount) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("{}: Read-only file system.", m.path),
    )
}

fn busy(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::ResourceBusy,
        format!("{}: Device or resource busy (mount point).", what),
    )
}

fn cross_device() -> io::Error {
    io::Error::new(
        io::ErrorKind::CrossesDevices,
        "Invalid cross-device link (source and destination are on different mounts).",
    )
}

pub struct Vfs {
    mounts: Vec<Option<Mount>>,
}

impl Vfs {
    /// Create a hierarchy with `fs` mounted at `/`.
    pub fn new(fs: Box<dyn FileSystem>, source: PathBuf, writable: bool) -> Self {
        let writable = writable && fs.is_writable();
        Self {
            mounts: vec![Some(Mount {
                fs,
                source,
                path: "/".to_string(),
                writable,
                dirty: false,
                covered: None,
            })],
        }
    }

    // Mount table

    fn mount_ref(&self, id: usize) -> io::Result<&Mount> {
        self.mounts
            .get(id)
            .and_then(Option::as_ref)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such mount"))
    }

    fn mount_mut(&mut self, id: usize) -> io::Result<&mut Mount> {
        self.mounts
            .get_mut(id)
            .and_then(Option::as_mut)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such mount"))
    }

    /// The mount with the given index.
    pub fn mount(&self, id: usize) -> io::Result<&Mount> {
        self.mount_ref(id)
    }

    /// Indices of all mounts, root first.
    pub fn mount_ids(&self) -> Vec<usize> {
        (0..self.mounts.len())
            .filter(|&i| self.mounts[i].is_some())
            .collect()
    }

    /// The file system of a mount.
    pub fn fs(&mut self, id: usize) -> io::Result<&mut dyn FileSystem> {
        Ok(self.mount_mut(id)?.fs.as_mut())
    }

    /// The root of the whole hierarchy.
    pub fn root(&self) -> Node {
        let ino = self.mounts[0]
            .as_ref()
            .map(|m| m.fs.root_inode())
            .unwrap_or(0);
        Node { mount: 0, ino }
    }

    /// If `node` is a mount root other than `/`, the index of that mount.
    pub fn mount_at(&self, node: Node) -> Option<usize> {
        let m = self.mounts.get(node.mount)?.as_ref()?;
        (node.mount != 0 && m.fs.root_inode() == node.ino).then_some(node.mount)
    }

    /// If a file system is mounted on `node`, return the root of the
    /// (topmost) file system mounted there, otherwise `node` itself.
    fn cross(&self, mut node: Node) -> Node {
        // Mounts cannot cover each other's roots, but bound the loop anyway.
        for _ in 0..self.mounts.len() {
            let over = self.mounts.iter().enumerate().find_map(|(i, m)| {
                m.as_ref()
                    .filter(|m| m.covered == Some(node))
                    .map(|m| Node {
                        mount: i,
                        ino: m.fs.root_inode(),
                    })
            });
            match over {
                Some(n) => node = n,
                None => break,
            }
        }
        node
    }

    /// Whether some mount covers this (uncrossed) node.
    fn is_covered(&self, node: Node) -> bool {
        self.mounts
            .iter()
            .flatten()
            .any(|m| m.covered == Some(node))
    }

    /// Mount `fs` on the directory `at`.
    pub fn mount_on(
        &mut self,
        at: &Resolved,
        fs: Box<dyn FileSystem>,
        source: PathBuf,
        writable: bool,
    ) -> io::Result<usize> {
        if at.ftype != FileType::Directory {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("{}: Not a directory.", at.path),
            ));
        }
        if at.path == "/" || self.mount_at(at.node).is_some() {
            return Err(io::Error::new(
                io::ErrorKind::ResourceBusy,
                format!("{}: already a mount point.", at.path),
            ));
        }
        let canonical = source.canonicalize().unwrap_or_else(|_| source.clone());
        for m in self.mounts.iter().flatten() {
            let other = m.source.canonicalize().unwrap_or_else(|_| m.source.clone());
            if other == canonical {
                return Err(io::Error::new(
                    io::ErrorKind::ResourceBusy,
                    format!("{}: already mounted on {}.", source.display(), m.path),
                ));
            }
        }
        let writable = writable && fs.is_writable();
        let mount = Mount {
            fs,
            source,
            path: at.path.clone(),
            writable,
            dirty: false,
            covered: Some(at.node),
        };
        match self.mounts.iter().position(Option::is_none) {
            Some(i) => {
                self.mounts[i] = Some(mount);
                Ok(i)
            }
            None => {
                self.mounts.push(Some(mount));
                Ok(self.mounts.len() - 1)
            }
        }
    }

    /// Detach a mount and return it so the caller can decide what to do
    /// with unsaved changes. Mounts with other mounts inside them are busy.
    pub fn unmount(&mut self, id: usize) -> io::Result<Mount> {
        if id == 0 {
            return Err(io::Error::new(
                io::ErrorKind::ResourceBusy,
                "the root file system cannot be unmounted",
            ));
        }
        let path = self.mount_ref(id)?.path.clone();
        if self
            .mounts
            .iter()
            .flatten()
            .any(|m| m.covered.is_some_and(|c| c.mount == id))
        {
            return Err(io::Error::new(
                io::ErrorKind::ResourceBusy,
                format!("{}: another file system is mounted inside it.", path),
            ));
        }
        Ok(self.mounts[id].take().unwrap())
    }

    /// The mounts with unsaved changes.
    pub fn dirty_mounts(&self) -> Vec<usize> {
        self.mount_ids()
            .into_iter()
            .filter(|&i| self.mounts[i].as_ref().is_some_and(|m| m.dirty))
            .collect()
    }

    /// Write a mount's changes to its image.
    pub fn sync(&mut self, id: usize) -> io::Result<()> {
        let m = self.mount_mut(id)?;
        if !m.writable {
            return Err(read_only(m));
        }
        m.fs.sync()?;
        m.dirty = false;
        Ok(())
    }

    /// Allow or forbid changes on a mount.
    pub fn set_writable(&mut self, id: usize, writable: bool) -> io::Result<()> {
        let m = self.mount_mut(id)?;
        if writable && !m.fs.is_writable() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{}: the {} driver cannot write to this image.",
                    m.path,
                    m.fs.name()
                ),
            ));
        }
        m.writable = writable;
        Ok(())
    }

    /// Get a mount for modification, marking it dirty.
    fn writable_fs(&mut self, id: usize) -> io::Result<&mut dyn FileSystem> {
        let m = self.mount_mut(id)?;
        if !m.writable {
            return Err(read_only(m));
        }
        m.dirty = true;
        Ok(m.fs.as_mut())
    }

    // Path resolution

    /// Resolve `path` (absolute, or relative to `cwd`) to a node, following
    /// symbolic links and crossing mount points. When `follow_last` is
    /// false, a symbolic link in the final component is returned itself.
    pub fn resolve(
        &mut self,
        cwd: &[String],
        path: &str,
        follow_last: bool,
    ) -> io::Result<Resolved> {
        let raw = build_path_noderef(cwd, path);
        let mut queue: VecDeque<String> = split_path(&raw).into_iter().map(String::from).collect();
        // The stack of (name, node) from the root to the current directory.
        // ".." pops it, so leaving a mounted file system's root returns to
        // the directory it is mounted on.
        let mut stack: Vec<(String, Node)> = vec![(String::new(), self.root())];
        let mut followed = 0;
        let stack_path = |stack: &[(String, Node)]| {
            let names: Vec<&str> = stack[1..].iter().map(|(n, _)| n.as_str()).collect();
            format!("/{}", names.join("/"))
        };

        while let Some(comp) = queue.pop_front() {
            match comp.as_str() {
                "" | "." => continue,
                ".." => {
                    if stack.len() > 1 {
                        stack.pop();
                    }
                    continue;
                }
                _ => {}
            }
            let cur = stack.last().map(|(_, n)| *n).unwrap_or(self.root());
            if self.ftype(cur)? != FileType::Directory {
                return Err(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    format!("{}: Not a directory.", stack_path(&stack)),
                ));
            }
            let child = match self.lookup(cur, &comp) {
                Ok(c) => c,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    return Err(not_found(&join_path(&stack_path(&stack), &comp)));
                }
                Err(e) => return Err(e),
            };
            let ftype = self.ftype(child)?;
            if ftype == FileType::Symlink && (follow_last || !queue.is_empty()) {
                followed += 1;
                if followed > MAX_SYMLINKS {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "symbolic link loop detected at {}",
                            join_path(&stack_path(&stack), &comp)
                        ),
                    ));
                }
                let target = self.read_symlink(child)?;
                if Path::new(&target).is_absolute() {
                    stack.truncate(1);
                }
                for c in split_path(&target).into_iter().rev() {
                    queue.push_front(c.to_string());
                }
                continue;
            }
            stack.push((comp, child));
        }

        let (name, node) = stack
            .last()
            .cloned()
            .unwrap_or((String::new(), self.root()));
        let parent = if stack.len() > 1 {
            stack[stack.len() - 2].1
        } else {
            node
        };
        Ok(Resolved {
            path: stack_path(&stack),
            node,
            ftype: self.ftype(node)?,
            parent,
            name,
        })
    }

    /// Resolve the directory that would contain `path`, for creating it.
    /// Returns the resolved directory and the final name, which is not looked
    /// up.
    pub fn resolve_parent(&mut self, cwd: &[String], path: &str) -> io::Result<(Resolved, String)> {
        let raw = build_path_noderef(cwd, path);
        let comps = split_path(&raw);
        let name = match comps.last() {
            Some(&n) if n != "." && n != ".." => n.to_string(),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{}: invalid name for a new file.", path),
                ));
            }
        };
        let parent_path = format!("/{}", comps[..comps.len() - 1].join("/"));
        let parent = self.resolve(&[], &parent_path, true)?;
        if parent.ftype != FileType::Directory {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("{}: Not a directory.", parent.path),
            ));
        }
        Ok((parent, name))
    }

    // Node operations

    /// The file type of a node.
    pub fn ftype(&mut self, node: Node) -> io::Result<FileType> {
        Ok(self.inode(node)?.get_file_type())
    }

    /// Find `name` in directory `dir`, crossing into a file system mounted
    /// on the result.
    pub fn lookup(&mut self, dir: Node, name: &str) -> io::Result<Node> {
        let ino = self.fs(dir.mount)?.lookup(dir.ino, name)?;
        Ok(self.cross(Node {
            mount: dir.mount,
            ino,
        }))
    }

    /// List a directory (without `.` and `..`).
    pub fn read_dir(&mut self, dir: Node) -> io::Result<Vec<VEntry>> {
        let entries: Vec<DirEntry> = self.fs(dir.mount)?.read_dir(dir.ino)?;
        Ok(entries
            .into_iter()
            .map(|e| {
                let raw = Node {
                    mount: dir.mount,
                    ino: e.ino,
                };
                let node = self.cross(raw);
                let ftype = if node == raw {
                    e.ftype
                } else {
                    FileType::Directory
                };
                VEntry {
                    name: e.name,
                    node,
                    ftype,
                }
            })
            .collect())
    }

    pub fn inode(&mut self, node: Node) -> io::Result<&dyn InodeOperations> {
        self.fs(node.mount)?.get_inode(node.ino)
    }

    /// Modifiable inode metadata. Fails on read-only mounts.
    pub fn inode_mut(&mut self, node: Node) -> io::Result<&mut dyn InodeOperations> {
        self.writable_fs(node.mount)?.get_inode_mut(node.ino)
    }

    pub fn read_file(&mut self, node: Node, offset: u64, buf: &mut [u8]) -> io::Result<u64> {
        self.fs(node.mount)?.read_file(node.ino, offset, buf)
    }

    pub fn read_symlink(&mut self, node: Node) -> io::Result<String> {
        self.fs(node.mount)?.read_symlink(node.ino)
    }

    pub fn write_file(&mut self, node: Node, offset: u64, buf: &[u8]) -> io::Result<u64> {
        self.writable_fs(node.mount)?
            .write_file(node.ino, offset, buf)
    }

    pub fn truncate(&mut self, node: Node, size: u64) -> io::Result<u64> {
        self.writable_fs(node.mount)?.truncate(node.ino, size)
    }

    pub fn create(
        &mut self,
        dir: Node,
        name: &str,
        ftype: FileType,
        attr: &NewAttr,
    ) -> io::Result<Node> {
        let ino = self
            .writable_fs(dir.mount)?
            .create(dir.ino, name, ftype, attr)?;
        Ok(Node {
            mount: dir.mount,
            ino,
        })
    }

    pub fn symlink(
        &mut self,
        dir: Node,
        name: &str,
        target: &str,
        attr: &NewAttr,
    ) -> io::Result<Node> {
        let ino = self
            .writable_fs(dir.mount)?
            .symlink(dir.ino, name, target, attr)?;
        Ok(Node {
            mount: dir.mount,
            ino,
        })
    }

    /// Hard link `target` as `dir/name`. Both must be on the same mount.
    pub fn link(&mut self, dir: Node, name: &str, target: Node) -> io::Result<()> {
        if dir.mount != target.mount {
            return Err(cross_device());
        }
        self.writable_fs(dir.mount)?.link(dir.ino, name, target.ino)
    }

    /// The node `name` in `dir` refers to, *without* crossing mounts.
    fn raw_child(&mut self, dir: Node, name: &str) -> io::Result<Node> {
        let ino = self.fs(dir.mount)?.lookup(dir.ino, name)?;
        Ok(Node {
            mount: dir.mount,
            ino,
        })
    }

    /// Remove `name` from `dir`. Mount points cannot be removed.
    pub fn unlink(&mut self, dir: Node, name: &str) -> io::Result<()> {
        let child = self.raw_child(dir, name)?;
        if self.is_covered(child) {
            return Err(busy(name));
        }
        self.writable_fs(dir.mount)?.unlink(dir.ino, name)
    }

    /// Rename within one mount. Mount points cannot be moved.
    pub fn rename(
        &mut self,
        src_dir: Node,
        src_name: &str,
        dst_dir: Node,
        dst_name: &str,
    ) -> io::Result<()> {
        if src_dir.mount != dst_dir.mount {
            return Err(cross_device());
        }
        let child = self.raw_child(src_dir, src_name)?;
        if self.is_covered(child) {
            return Err(busy(src_name));
        }
        self.writable_fs(src_dir.mount)?
            .rename(src_dir.ino, src_name, dst_dir.ino, dst_name)
    }

    /// Whether any file system is mounted at `path` or below it.
    pub fn has_mounts_below(&self, path: &str) -> bool {
        let prefix = if path == "/" {
            "/".to_string()
        } else {
            format!("{}/", path.trim_end_matches('/'))
        };
        self.mounts
            .iter()
            .flatten()
            .any(|m| m.path != "/" && (m.path == path || m.path.starts_with(&prefix)))
    }
}
