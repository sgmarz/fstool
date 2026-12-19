//! Internal Tool State
//!
//! © Stephen Marz
//! 8 June 2026
use crate::{
    fs::NewAttr,
    vfs::{Resolved, Vfs},
};
use chrono::Local;
use rustyline::{Editor, history::FileHistory};
use std::{cell::RefCell, collections::HashMap, io, path::PathBuf};

pub struct State {
    pub run: bool,
    pub cwd: Vec<String>,
    /// The image mounted at `/`, shown in the prompt.
    pub filename: PathBuf,
    /// The mounted file systems. This is in a RefCell only because the tab
    /// completer gets a shared reference to the state; commands use
    /// [`State::vfs`].
    pub vfs: RefCell<Vfs>,
    pub no_color: bool,
    pub uid: u32,
    pub gid: u32,
    pub umask: u16,
    pub aliases: HashMap<String, String>,
    pub ualias: HashMap<u32, String>,
    pub galias: HashMap<u32, String>,
}

impl State {
    pub fn new(
        filename: PathBuf,
        no_color: bool,
        uid: u32,
        gid: u32,
        umask: u16,
        vfs: Vfs,
    ) -> io::Result<Editor<State, FileHistory>> {
        let mut rl_editor: Editor<State, FileHistory> =
            Editor::new().expect("unable to create readline editor");
        rl_editor.set_helper(Some(State {
            run: true,
            cwd: vec![],
            filename,
            vfs: RefCell::new(vfs),
            no_color,
            uid,
            gid,
            umask,
            aliases: HashMap::new(),
            ualias: HashMap::new(),
            galias: HashMap::new(),
        }));
        Ok(rl_editor)
    }

    /// The mounted file systems.
    pub fn vfs(&mut self) -> &mut Vfs {
        self.vfs.get_mut()
    }

    /// Resolve `path` relative to the current directory. See
    /// [`Vfs::resolve`].
    pub fn resolve(&mut self, path: &str, follow_last: bool) -> io::Result<Resolved> {
        self.vfs.get_mut().resolve(&self.cwd, path, follow_last)
    }

    /// Resolve the directory that would hold a new file at `path`, returning
    /// it and the new file's name.
    pub fn resolve_parent(&mut self, path: &str) -> io::Result<(Resolved, String)> {
        self.vfs.get_mut().resolve_parent(&self.cwd, path)
    }

    /// The mount that holds the current directory.
    pub fn cwd_mount(&mut self) -> io::Result<usize> {
        Ok(self.resolve(".", true)?.node.mount)
    }

    /// Attributes for a new node with the given permission bits, owned by the
    /// current uid/gid and stamped with the current time.
    pub fn attr(&self, mode: u16) -> NewAttr {
        NewAttr {
            mode,
            uid: self.uid,
            gid: self.gid,
            time: Local::now().timestamp() as u64,
            rdev: (0, 0),
        }
    }

    pub fn stop(&mut self) {
        self.run = false;
    }

    pub fn is_running(&self) -> bool {
        self.run
    }

    pub fn apply_umask_to(&self, mode: u16) -> u16 {
        mode & !self.umask
    }

    pub fn file_umask(&self) -> u16 {
        self.apply_umask_to(0o666)
    }

    pub fn dir_umask(&self) -> u16 {
        self.apply_umask_to(0o777)
    }
}
