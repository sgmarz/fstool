//! Utilities for Tab Completion
//!
//! © Stephen Marz
//! 8 June 2026
use super::COMMAND_TABLE;
use crate::fs::FileType;
use crate::repl::State;
use rustyline::{
    Helper, completion::Completer, highlight::Highlighter, hint::Hinter, validate::Validator,
};

impl Helper for State {}
impl Validator for State {}
impl Highlighter for State {}
impl Hinter for State {
    type Hint = String;

    fn hint(&self, line: &str, _pos: usize, _ctx: &rustyline::Context<'_>) -> Option<Self::Hint> {
        if line.is_empty() {
            return None;
        }
        line.split_whitespace().next().and_then(|prefix| {
            COMMAND_TABLE
                .iter()
                .find(|cmd| cmd.name.starts_with(prefix))
                .map(|cmd| cmd.name[prefix.len()..].to_string())
        })
    }
}
impl Completer for State {
    type Candidate = String;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        _ctx: &rustyline::Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Self::Candidate>)> {
        let start = line[..pos].rfind(' ').map_or(0, |i| i + 1);
        let prefix = &line[start..pos];
        if line[..pos].contains(' ') {
            // TODO: Make this command specific.
            return Ok((start, self.complete_path(prefix)));
        }
        let candidates = COMMAND_TABLE
            .iter()
            .filter(|cmd| cmd.name.starts_with(prefix))
            .map(|cmd| cmd.name.to_string())
            .collect();
        Ok((start, candidates))
    }
}

impl State {
    /// Complete a (possibly partial) path on the image. Directories get a
    /// trailing slash so completion can continue into them.
    fn complete_path(&self, prefix: &str) -> Vec<String> {
        // The completer only has a shared reference; skip completion rather
        // than panic if the file systems are somehow already borrowed.
        let Ok(mut vfs) = self.vfs.try_borrow_mut() else {
            return vec![];
        };
        let (dir_part, file_part) = match prefix.rfind('/') {
            Some(i) => (&prefix[..=i], &prefix[i + 1..]),
            None => ("", prefix),
        };
        let dir = if dir_part.is_empty() { "." } else { dir_part };
        let Ok(resolved) = vfs.resolve(&self.cwd, dir, true) else {
            return vec![];
        };
        let Ok(entries) = vfs.read_dir(resolved.node) else {
            return vec![];
        };
        let mut out: Vec<String> = entries
            .into_iter()
            .filter(|e| e.name.starts_with(file_part))
            // Hidden files only when asked for.
            .filter(|e| !e.name.starts_with('.') || file_part.starts_with('.'))
            .map(|e| {
                let slash = if e.ftype == FileType::Directory {
                    "/"
                } else {
                    ""
                };
                format!("{}{}{}", dir_part, e.name, slash)
            })
            .collect();
        out.sort();
        out
    }
}
