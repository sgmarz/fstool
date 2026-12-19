//! Generic File Types
//!
//! © Stephen Marz
//! 8 June 2026
use super::stat;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum FileType {
    Invalid,
    Regular,
    Directory,
    Symlink,
    BlockDevice,
    CharacterDevice,
    Fifo,
    Socket,
}

impl FileType {
    pub fn sort_order(&self) -> usize {
        match self {
            FileType::Directory => 0,
            FileType::Symlink => 1,
            FileType::Regular => 3,
            _ => 2,
        }
    }
}

impl From<FileType> for u16 {
    fn from(val: FileType) -> Self {
        match val {
            FileType::Regular => stat::S_IFREG,
            FileType::Directory => stat::S_IFDIR,
            FileType::Symlink => stat::S_IFLNK,
            FileType::BlockDevice => stat::S_IFBLK,
            FileType::CharacterDevice => stat::S_IFCHR,
            FileType::Fifo => stat::S_IFIFO,
            FileType::Socket => stat::S_IFSOCK,
            FileType::Invalid => 0,
        }
    }
}

impl From<u16> for FileType {
    fn from(val: u16) -> Self {
        match val & stat::S_IFMT {
            stat::S_IFREG => FileType::Regular,
            stat::S_IFDIR => FileType::Directory,
            stat::S_IFLNK => FileType::Symlink,
            stat::S_IFBLK => FileType::BlockDevice,
            stat::S_IFCHR => FileType::CharacterDevice,
            stat::S_IFIFO => FileType::Fifo,
            stat::S_IFSOCK => FileType::Socket,
            _ => FileType::Invalid,
        }
    }
}

impl std::fmt::Display for FileType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            FileType::Regular => "Regular",
            FileType::Directory => "Directory",
            FileType::Symlink => "Symlink",
            FileType::BlockDevice => "Block Device",
            FileType::CharacterDevice => "Character Device",
            FileType::Fifo => "FIFO",
            FileType::Socket => "Socket",
            FileType::Invalid => "Invalid",
        };
        f.write_str(s)
    }
}
