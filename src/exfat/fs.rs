//! ExFAT File System Implementation
//!
//! Work in progress: the boot sector, FAT, and allocation bitmap are loaded,
//! and raw clusters can be read, but directories and files are not
//! implemented yet. Those operations return an `Unsupported` error.
//!
//! © Stephen Marz
//! 8 June 2026
use super::ExfatFileSystem;
use crate::filetype::FileType;
use crate::fs::{
    DirEntry, FileSystem, FsStats, InodeOperations, NewAttr, SuperblockOperations, unsupported,
};
use std::io::{self, Read, Seek, SeekFrom};

const NOT_YET: &str = "exFAT: this operation is not implemented yet";

impl FileSystem for ExfatFileSystem {
    fn name(&self) -> &str {
        "exfat"
    }

    fn is_writable(&self) -> bool {
        false
    }

    fn root_inode(&self) -> u64 {
        self.mbs.root_directory_cluster as u64
    }

    fn stats(&mut self) -> io::Result<FsStats> {
        Ok(FsStats {
            block_size: self.mbs.get_block_size(),
            blocks: self.mbs.get_num_blocks(),
            inodes: self.mbs.get_num_inodes(),
        })
    }

    fn block_size(&self) -> u64 {
        self.mbs.get_block_size()
    }

    /// ### Read a Cluster
    ///
    /// Even though the name of this is read_block, ExFAT uses
    /// clusters instead. A cluster is a multiple of a sector size.
    fn read_block(&mut self, cluster_num: u64, data: &mut [u8]) -> io::Result<()> {
        let size = usize::min(data.len(), self.mbs.get_block_size() as usize);
        let byte_offset = self.mbs.cluster_byte_offset(cluster_num as u32);
        if self.bcache.copy_block_to(cluster_num, &mut data[..size]) {
            return Ok(());
        }
        // Data was not found in cache, read it from the disk.
        let mut cluster = vec![0_u8; size];
        self.stream.seek(SeekFrom::Start(byte_offset))?;
        self.stream.read_exact(&mut cluster)?;
        data[..size].copy_from_slice(&cluster[..size]);
        self.bcache.insert_read(cluster_num, cluster.to_vec());
        Ok(())
    }

    fn get_inode(&mut self, _inode_num: u64) -> io::Result<&dyn InodeOperations> {
        unsupported(NOT_YET)
    }

    fn get_inode_mut(&mut self, _inode_num: u64) -> io::Result<&mut dyn InodeOperations> {
        unsupported(NOT_YET)
    }

    fn read_dir(&mut self, _dir: u64) -> io::Result<Vec<DirEntry>> {
        unsupported(NOT_YET)
    }

    fn create(
        &mut self,
        _dir: u64,
        _name: &str,
        ftype: FileType,
        _attr: &NewAttr,
    ) -> io::Result<u64> {
        match ftype {
            FileType::Directory | FileType::Regular => unsupported(NOT_YET),
            _ => unsupported("exFAT only supports regular files and directories"),
        }
    }

    fn link(&mut self, _dir: u64, _name: &str, _ino: u64) -> io::Result<()> {
        unsupported("exFAT does not support hard links")
    }

    fn unlink(&mut self, _dir: u64, _name: &str) -> io::Result<()> {
        unsupported(NOT_YET)
    }

    fn rename(&mut self, _sd: u64, _sn: &str, _dd: u64, _dn: &str) -> io::Result<()> {
        unsupported(NOT_YET)
    }

    fn read_file(&mut self, _inode: u64, _offset: u64, _buffer: &mut [u8]) -> io::Result<u64> {
        unsupported(NOT_YET)
    }

    fn write_file(&mut self, _inode: u64, _offset: u64, _buffer: &[u8]) -> io::Result<u64> {
        unsupported(NOT_YET)
    }

    fn truncate(&mut self, _inode: u64, _size: u64) -> io::Result<u64> {
        unsupported(NOT_YET)
    }

    fn read_symlink(&mut self, _inode: u64) -> io::Result<String> {
        unsupported("exFAT does not support symlinks")
    }

    fn write_symlink(&mut self, _inode: u64, _target: &str) -> io::Result<u64> {
        unsupported("exFAT does not support symlinks")
    }

    fn sync(&mut self) -> io::Result<()> {
        // Nothing can be modified yet, so there is nothing to write.
        Ok(())
    }
}
