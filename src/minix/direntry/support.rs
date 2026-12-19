//! Minix 3 File System Directory Entry Implementation
//!
//! © Stephen Marz
//! 8 June 2026
use super::super::consts::DIR_ENTRY_NAME_SIZE;
use super::DirEntry;

impl DirEntry {
    pub fn new(inode: u32, name: &str) -> Self {
        let mut name_bytes = [0; DIR_ENTRY_NAME_SIZE];
        let name_bytes_truncated = &name.as_bytes()[..DIR_ENTRY_NAME_SIZE.min(name.len())];
        name_bytes[..name_bytes_truncated.len()].copy_from_slice(name_bytes_truncated);
        Self {
            inode,
            name: name_bytes,
        }
    }

    /// Copy an entry out of a byte buffer (which needs no particular
    /// alignment). Returns None if the buffer is too short.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < size_of::<Self>() {
            return None;
        }
        Some(unsafe { std::ptr::read_unaligned(bytes.as_ptr() as *const Self) })
    }

    /// The on-disk representation of this entry.
    pub fn as_bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self as *const Self as *const u8, size_of::<Self>()) }
    }

    pub fn name(&self) -> String {
        let cleaned_name = self
            .name
            .iter()
            .take_while(|&&b| b != 0)
            .cloned()
            .collect::<Vec<u8>>();
        std::str::from_utf8(&cleaned_name)
            .unwrap_or("<invalid utf-8>")
            .to_string()
    }
}
