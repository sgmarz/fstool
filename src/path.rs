//! Path manipulation utilities.
//!
//! These functions operate purely on path strings. Resolving a path against
//! the mounted file systems (following symbolic links and crossing mount
//! points) is done by [`crate::vfs::Vfs::resolve`].
//!
//! © Stephen Marz
//! 8 June 2026
use std::path::{Component, Path, PathBuf};

/// Render `path` as a Unix-style string, always using `/` as the separator.
///
/// This is necessary for cross-platform correctness: [`PathBuf`] internally
/// uses `\` on Windows, but Unix-style FS paths always use `/`.
fn path_to_unix_string(path: &Path) -> String {
    let mut out = String::new();
    for component in path.components() {
        match component {
            Component::RootDir => out.push('/'),
            Component::Normal(name) => {
                if !out.ends_with('/') {
                    out.push('/');
                }
                out.push_str(name.to_str().unwrap_or(""));
            }
            Component::CurDir | Component::ParentDir => {
                if !out.ends_with('/') {
                    out.push('/');
                }
                out.push_str(component.as_os_str().to_str().unwrap_or(""));
            }
            _ => {}
        }
    }
    if out.is_empty() {
        out.push('/');
    }
    out
}

/// Combine `cwd` and `name` into an absolute path **without** resolving
/// symbolic links.
///
/// If `name` is already absolute, `cwd` is ignored.  The resulting string is
/// not lexically normalised — `.` and `..` components are preserved as-is.
pub fn build_path_noderef(cwd: &[String], name: &str) -> String {
    let path = if Path::new(name).is_absolute() {
        PathBuf::from(name)
    }
    else {
        let mut p = PathBuf::from("/");
        for component in cwd {
            p.push(component);
        }
        p.push(name);
        p
    };
    path_to_unix_string(&path)
}

// Path decomposition

/// Return the final component of `path` (equivalent to `basename`).
///
/// ```
/// assert_eq!(fname_from_path("/foo/bar/baz.txt"), "baz.txt");
/// assert_eq!(fname_from_path("plain"),            "plain");
/// ```
pub fn fname_from_path(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
}

/// Split `path` into its non-empty components, preserving `..` and `.`.
///
/// The leading `/` is stripped; `"/"` yields an empty [`Vec`].
///
/// ```
/// assert_eq!(split_path("/foo/bar/../baz"), vec!["foo", "bar", "..", "baz"]);
/// assert_eq!(split_path("/"),              Vec::<&str>::new());
/// ```
pub fn split_path(path: &str) -> Vec<&str> {
    Path::new(path)
        .components()
        .filter_map(|c| {
            match c {
                Component::Normal(name) => name.to_str(),
                Component::ParentDir => Some(".."),
                Component::CurDir => Some("."),
                _ => None,
            }
        })
        .collect()
}

/// Append `name` to the absolute directory path `dir`.
///
/// ```
/// assert_eq!(join_path("/", "a"),    "/a");
/// assert_eq!(join_path("/a/b", "c"), "/a/b/c");
/// ```
pub fn join_path(dir: &str, name: &str) -> String {
    if dir == "/" || dir.is_empty() {
        format!("/{}", name)
    }
    else {
        format!("{}/{}", dir.trim_end_matches('/'), name)
    }
}
