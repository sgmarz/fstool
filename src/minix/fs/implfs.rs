//! Minix 3 File System Implementation
//!
//! © Stephen Marz
//! 8 June 2026
use crate::fs::{
    AllocationData, DirEntry as FsDirEntry, FileSystem, FileType, FsStats, InodeOperations,
    NewAttr,
};
use crate::minix::{MinixFileSystem, consts, get_indirect_zone};
use std::io::{self, Error, ErrorKind, Read, Seek, SeekFrom, Write};

impl MinixFileSystem {
    /// Read a single zone into the `data` buffer (up to one block).
    ///
    /// The zone number is relative to the very start of the file system, but
    /// only data zones may be read this way.
    pub fn read_zone(&mut self, block_num: u64, data: &mut [u8]) -> io::Result<()> {
        if block_num < self.superblock.first_data_zone as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "block {} is out of bounds. First data zone is {}",
                    block_num, self.superblock.first_data_zone
                ),
            ));
        }
        else if block_num >= self.superblock.num_zones as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "block number {} is out of bounds. Max block number is {}",
                    block_num,
                    self.superblock.num_zones - 1
                ),
            ));
        }
        let size = usize::min(self.superblock.block_size as usize, data.len());
        if self.bcache.copy_block_to(block_num, &mut data[..size]) {
            return Ok(());
        }
        let location = block_num * self.superblock.block_size as u64;
        self.stream.seek(SeekFrom::Start(location))?;
        let mut block_data = vec![0u8; self.superblock.block_size as usize];
        self.stream.read_exact(&mut block_data)?;
        data[..size].copy_from_slice(&block_data[..size]);
        self.bcache.insert_read(block_num, block_data);
        Ok(())
    }

    /// Write data to a zone. The data may be bigger than a block, but only
    /// the block will be written. Writes stay in the cache until sync.
    pub fn write_zone(&mut self, block_num: u64, data: &[u8]) -> io::Result<()> {
        let bsize = self.superblock.block_size as usize;
        let mut block = vec![0u8; bsize];
        let n = usize::min(bsize, data.len());
        if n < bsize {
            // Partial writes keep the rest of the block.
            self.read_zone(block_num, &mut block)?;
        }
        block[..n].copy_from_slice(&data[..n]);
        if !self.bcache.insert_write(block_num, block) {
            return Err(io::Error::new(
                io::ErrorKind::OutOfMemory,
                "block cache insert failed",
            ));
        }
        Ok(())
    }
}

impl FileSystem for MinixFileSystem {
    fn name(&self) -> &str {
        "minix"
    }

    fn root_inode(&self) -> u64 {
        consts::ROOT_INODE
    }

    fn stats(&mut self) -> io::Result<FsStats> {
        Ok(FsStats {
            block_size: self.superblock.block_size as u64,
            blocks: AllocationData::new(
                self.zmap.count_taken() as u64,
                self.zmap.count_free() as u64,
            ),
            inodes: AllocationData::new(
                self.imap.count_taken() as u64,
                self.imap.count_free() as u64,
            ),
        })
    }

    fn block_size(&self) -> u64 {
        self.superblock.block_size as u64
    }

    fn read_block(&mut self, block: u64, buf: &mut [u8]) -> io::Result<()> {
        self.read_zone(block, buf)
    }

    fn get_inode(&mut self, inode_num: u64) -> io::Result<&dyn InodeOperations> {
        Ok(self.inode_ref(inode_num)?)
    }

    fn get_inode_mut(&mut self, inode_num: u64) -> io::Result<&mut dyn InodeOperations> {
        Ok(self.inode_mut_ref(inode_num)?)
    }

    fn read_dir(&mut self, dir: u64) -> io::Result<Vec<FsDirEntry>> {
        let mut out = Vec::new();
        for slot in self.dir_slots(dir)? {
            if slot.inode == 0 || slot.name == "." || slot.name == ".." {
                continue;
            }
            let ftype = match self.inode_ref(slot.inode) {
                Ok(i) => i.get_file_type(),
                // A dangling entry: show it, but as an invalid file.
                Err(_) => FileType::Invalid,
            };
            out.push(FsDirEntry {
                name: slot.name,
                ino: slot.inode,
                ftype,
            });
        }
        Ok(out)
    }

    fn lookup(&mut self, dir: u64, name: &str) -> io::Result<u64> {
        Ok(self.find_slot(dir, name)?.inode)
    }

    fn create(&mut self, dir: u64, name: &str, ftype: FileType, attr: &NewAttr) -> io::Result<u64> {
        self.create_node(dir, name, ftype, attr)
    }

    fn link(&mut self, dir: u64, name: &str, ino: u64) -> io::Result<()> {
        self.do_link(dir, name, ino)
    }

    fn unlink(&mut self, dir: u64, name: &str) -> io::Result<()> {
        self.do_unlink(dir, name)
    }

    fn rename(&mut self, src_dir: u64, src_name: &str, dst_dir: u64, dst_name: &str)
    -> io::Result<()> {
        self.do_rename(src_dir, src_name, dst_dir, dst_name)
    }

    fn read_file(&mut self, inode_num: u64, offset: u64, buffer: &mut [u8]) -> io::Result<u64> {
        let buffer_len = buffer.len() as u64;
        let block_size = self.superblock.block_size as u64;
        let inode = self.get_inode(inode_num)?;
        let file_size = inode.get_size();
        if offset >= file_size {
            return Ok(0);
        }
        let mut offset = offset;
        let bytes_to_read = u64::min(buffer_len, file_size - offset);
        let mut bytes_read = 0u64;
        let file_blocks = inode.get_blocks();
        let mut byte_at = 0;
        let mut block_data = vec![0u8; block_size as usize];
        for &b in file_blocks[..consts::INDIRECT_ZONE as usize]
            .iter()
            .filter(|&&b| b != 0)
        {
            if bytes_read >= bytes_to_read {
                return Ok(bytes_read as u64);
            }
            byte_at += block_size;
            if byte_at <= offset {
                continue;
            }
            offset = offset % block_size;
            self.read_zone(b, &mut block_data)?;
            let bytes_from_block = u64::min(block_size - offset, bytes_to_read - bytes_read);
            buffer[bytes_read as usize..((bytes_read + bytes_from_block) as usize)]
                .copy_from_slice(
                    &block_data[offset as usize..(offset as usize + bytes_from_block as usize)],
                );
            bytes_read += bytes_from_block;
            offset = 0;
        }
        let indirect_block = file_blocks[consts::INDIRECT_ZONE as usize];
        if indirect_block != 0 {
            let pointers = get_indirect_zone(self, indirect_block)?
                .into_iter()
                .filter(|&b| b != 0);
            for b in pointers {
                if bytes_read >= bytes_to_read {
                    return Ok(bytes_read as u64);
                }
                byte_at += block_size;
                if byte_at <= offset {
                    continue;
                }
                offset = offset % block_size;
                self.read_zone(b as u64, &mut block_data)?;
                let bytes_from_block = u64::min(block_size - offset, bytes_to_read - bytes_read);
                buffer[(bytes_read as usize)..((bytes_read + bytes_from_block) as usize)]
                    .copy_from_slice(
                        &block_data[offset as usize..(offset as usize + bytes_from_block as usize)],
                    );
                bytes_read += bytes_from_block;
                offset = 0;
            }
        }
        let dind_block = file_blocks[consts::DINDIRECT_ZONE as usize];
        if dind_block != 0 {
            let indirect_pointers = get_indirect_zone(self, dind_block)?
                .into_iter()
                .filter(|&b| b != 0);
            for indirect_block in indirect_pointers {
                let pointers = get_indirect_zone(self, indirect_block as u64)?
                    .into_iter()
                    .filter(|&b| b != 0);
                for b in pointers {
                    if bytes_read >= bytes_to_read {
                        return Ok(bytes_read as u64);
                    }
                    byte_at += block_size;
                    if byte_at <= offset {
                        continue;
                    }
                    offset = offset % block_size;
                    self.read_zone(b as u64, &mut block_data)?;
                    let bytes_from_block =
                        u64::min(block_size - offset, bytes_to_read - bytes_read);
                    buffer[(bytes_read as usize)..((bytes_read + bytes_from_block) as usize)]
                        .copy_from_slice(
                            &block_data
                                [offset as usize..(offset as usize + bytes_from_block as usize)],
                        );
                    bytes_read += bytes_from_block;
                    offset = 0;
                }
            }
        }
        let tind_block = file_blocks[consts::TINDIRECT_ZONE as usize];
        if tind_block != 0 {
            let dind_pointers = get_indirect_zone(self, tind_block)?
                .into_iter()
                .filter(|&b| b != 0);
            for dind_block in dind_pointers {
                let indirect_pointers = get_indirect_zone(self, dind_block as u64)?
                    .into_iter()
                    .filter(|&b| b != 0);
                for indirect_block in indirect_pointers {
                    let pointers = get_indirect_zone(self, indirect_block as u64)?
                        .into_iter()
                        .filter(|&b| b != 0);
                    for b in pointers {
                        if bytes_read >= bytes_to_read {
                            return Ok(bytes_read as u64);
                        }
                        byte_at += block_size;
                        if byte_at <= offset {
                            continue;
                        }
                        offset = offset % block_size;
                        self.read_zone(b as u64, &mut block_data)?;
                        let bytes_from_block =
                            u64::min(block_size - offset, bytes_to_read - bytes_read);
                        buffer[(bytes_read as usize)..((bytes_read + bytes_from_block) as usize)]
                            .copy_from_slice(
                                &block_data[offset as usize
                                    ..(offset as usize + bytes_from_block as usize)],
                            );
                        bytes_read += bytes_from_block;
                        offset = 0;
                    }
                }
            }
        }
        Ok(bytes_read as u64)
    }

    fn write_file(&mut self, inode_num: u64, offset: u64, buffer: &[u8]) -> io::Result<u64> {
        let bsize = self.superblock.block_size as u64;
        let buffer_len = buffer.len() as u64;

        if buffer_len == 0 {
            return Ok(0);
        }

        // Grow the file if this write extends past the current end.
        // The scope ensures the inode borrow is released before truncate borrows self.
        {
            let current_size = self.get_inode(inode_num)?.get_size();
            let end_pos = offset + buffer_len;
            if end_pos > current_size {
                self.truncate(inode_num, end_pos)?;
            }
        }

        // Snapshot the block map now that truncate may have allocated new blocks.
        let file_blocks = self.get_inode(inode_num)?.get_blocks();

        let mut bytes_written = 0u64;
        let mut cur_offset = offset; // Tracks remaining bytes-to-skip into the file.
        let mut byte_at = 0u64; // Cumulative byte position after each block.
        let mut block_data = vec![0u8; bsize as usize];

        // Helper macro to avoid repeating the read-patch-write pattern.
        macro_rules! write_to_block {
            ($blk:expr) => {{
                if bytes_written >= buffer_len {
                    return Ok(bytes_written);
                }
                byte_at += bsize;
                if byte_at <= cur_offset {
                    // This block lies entirely before our write offset.
                }
                else {
                    let blk_off = cur_offset % bsize;
                    self.read_zone($blk as u64, &mut block_data)?;
                    let to_write = u64::min(bsize - blk_off, buffer_len - bytes_written);
                    block_data[blk_off as usize..(blk_off + to_write) as usize].copy_from_slice(
                        &buffer[bytes_written as usize..(bytes_written + to_write) as usize],
                    );
                    self.write_zone($blk as u64, &block_data)?;
                    bytes_written += to_write;
                    cur_offset = 0;
                }
            }};
        }

        // Direct blocks
        for &b in file_blocks[..consts::INDIRECT_ZONE as usize]
            .iter()
            .filter(|&&b| b != 0)
        {
            write_to_block!(b);
        }

        // Single indirect
        let ind_blk = file_blocks[consts::INDIRECT_ZONE as usize];
        if ind_blk != 0 && bytes_written < buffer_len {
            let ptrs = get_indirect_zone(self, ind_blk)?;
            for b in ptrs.into_iter().filter(|&b| b != 0) {
                write_to_block!(b);
            }
        }

        // Double indirect
        let dind_blk = file_blocks[consts::DINDIRECT_ZONE as usize];
        if dind_blk != 0 && bytes_written < buffer_len {
            let ind_ptrs = get_indirect_zone(self, dind_blk)?;
            for ind_b in ind_ptrs.into_iter().filter(|&b| b != 0) {
                if bytes_written >= buffer_len {
                    break;
                }
                let ptrs = get_indirect_zone(self, ind_b as u64)?;
                for b in ptrs.into_iter().filter(|&b| b != 0) {
                    write_to_block!(b);
                }
            }
        }

        // Triple indirect
        let tind_blk = file_blocks[consts::TINDIRECT_ZONE as usize];
        if tind_blk != 0 && bytes_written < buffer_len {
            let dind_ptrs = get_indirect_zone(self, tind_blk)?;
            for dind_b in dind_ptrs.into_iter().filter(|&b| b != 0) {
                if bytes_written >= buffer_len {
                    break;
                }
                let ind_ptrs = get_indirect_zone(self, dind_b as u64)?;
                for ind_b in ind_ptrs.into_iter().filter(|&b| b != 0) {
                    if bytes_written >= buffer_len {
                        break;
                    }
                    let ptrs = get_indirect_zone(self, ind_b as u64)?;
                    for b in ptrs.into_iter().filter(|&b| b != 0) {
                        write_to_block!(b);
                    }
                }
            }
        }

        Ok(bytes_written)
    }

    /// ## Set the size of a file by inode.
    ///
    /// If the size > old size, allocate the blocks as needed.
    /// If the size == old size, nothing is done.
    /// If the size < old size, deallocate the blocks as needed.
    ///
    /// This function is called when unlink sets the links to 0.
    fn truncate(&mut self, inode_num: u64, size: u64) -> io::Result<u64> {
        let bsize = self.superblock.block_size as u64;
        assert!(bsize > 0 && bsize.is_power_of_two());

        {
            // Make sure this is something that actually has a size.
            let inode = self.get_inode(inode_num)?;
            match inode.get_file_type() {
                FileType::Directory | FileType::Regular | FileType::Symlink => {}
                // Everything else is a device, which doesn't have blocks to allocate or free.
                _ => {
                    return Ok(size);
                }
            }
        }

        let old_size = { self.get_inode(inode_num)?.get_size() };
        if size == old_size {
            return Ok(size);
        }

        // Each zone pointer is a u32 (4 bytes).
        let ptrs_per_block = (bsize / 4) as usize;
        let n_direct = consts::INDIRECT_ZONE as usize;

        let old_num_blocks = ((old_size + bsize - 1) / bsize) as usize;
        let new_num_blocks = ((size + bsize - 1) / bsize) as usize;

        // Pre-computed zone-range boundaries (in linear block-index space).
        let ind_zone_start = n_direct;
        let ind_zone_end = ind_zone_start + ptrs_per_block;
        let dind_zone_start = ind_zone_end;
        let dind_zone_end = dind_zone_start + ptrs_per_block * ptrs_per_block;
        let tind_zone_start = dind_zone_end;

        // ------------------------------------------------------------------
        // Helpers: read a u32 little-endian pointer from a raw block buffer.
        // ------------------------------------------------------------------
        fn read_ptr(buf: &[u8], idx: usize) -> u64 {
            let off = idx * 4;
            u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]) as u64
        }
        fn write_ptr(buf: &mut [u8], idx: usize, val: u64) {
            let off = idx * 4;
            let bytes = (val as u32).to_le_bytes();
            buf[off..off + 4].copy_from_slice(&bytes);
        }
        // Determine if we need to grow, shrink, or just leave it alone.
        if size > old_size {
            // ==============================================================
            // GROW: allocate blocks old_num_blocks..new_num_blocks
            // ==============================================================
            let zeros = vec![0u8; bsize as usize];

            for block_idx in old_num_blocks..new_num_blocks {
                if block_idx < n_direct {
                    // ---- Direct ----
                    let nb = self.alloc_zone()?;
                    self.write_zone(nb, &zeros)?;
                    let mut blocks = self.get_inode(inode_num)?.get_blocks();
                    blocks[block_idx] = nb;
                    self.get_inode_mut(inode_num)?.set_blocks(&blocks);
                }
                else if block_idx < ind_zone_end {
                    // ---- Single indirect ----
                    let ind_idx = block_idx - ind_zone_start;

                    // Allocate the pointer block if this is the very first
                    // indirect entry we're touching.
                    let ind_ptr_blk =
                        { self.get_inode(inode_num)?.get_blocks()[consts::INDIRECT_ZONE as usize] };
                    let ind_ptr_blk = if ind_ptr_blk == 0 {
                        let nb = self.alloc_zone()?;
                        self.write_zone(nb, &zeros)?;
                        let mut blocks = self.get_inode(inode_num)?.get_blocks();
                        blocks[consts::INDIRECT_ZONE as usize] = nb;
                        self.get_inode_mut(inode_num)?.set_blocks(&blocks);
                        nb
                    }
                    else {
                        ind_ptr_blk
                    };

                    let nb = self.alloc_zone()?;
                    self.write_zone(nb, &zeros)?;
                    let mut buf = zeros.clone();
                    self.read_zone(ind_ptr_blk, &mut buf)?;
                    write_ptr(&mut buf, ind_idx, nb);
                    self.write_zone(ind_ptr_blk, &buf)?;
                }
                else if block_idx < dind_zone_end {
                    // ---- Double indirect ----
                    let drel = block_idx - dind_zone_start;
                    let ind_i = drel / ptrs_per_block;
                    let blk_i = drel % ptrs_per_block;

                    // Level 1: dind pointer block
                    let dind_ptr_blk = {
                        self.get_inode(inode_num)?.get_blocks()[consts::DINDIRECT_ZONE as usize]
                    };
                    let dind_ptr_blk = if dind_ptr_blk == 0 {
                        let nb = self.alloc_zone()?;
                        self.write_zone(nb, &zeros)?;
                        let mut blocks = self.get_inode(inode_num)?.get_blocks();
                        blocks[consts::DINDIRECT_ZONE as usize] = nb;
                        self.get_inode_mut(inode_num)?.set_blocks(&blocks);
                        nb
                    }
                    else {
                        dind_ptr_blk
                    };

                    // Level 2: indirect pointer block within dind
                    let mut dind_buf = zeros.clone();
                    self.read_zone(dind_ptr_blk, &mut dind_buf)?;
                    let ind_ptr_blk = read_ptr(&dind_buf, ind_i);
                    let ind_ptr_blk = if ind_ptr_blk == 0 {
                        let nb = self.alloc_zone()?;
                        self.write_zone(nb, &zeros)?;
                        write_ptr(&mut dind_buf, ind_i, nb);
                        self.write_zone(dind_ptr_blk, &dind_buf)?;
                        nb
                    }
                    else {
                        ind_ptr_blk
                    };

                    // Data block
                    let nb = self.alloc_zone()?;
                    self.write_zone(nb, &zeros)?;
                    let mut ind_buf = zeros.clone();
                    self.read_zone(ind_ptr_blk, &mut ind_buf)?;
                    write_ptr(&mut ind_buf, blk_i, nb);
                    self.write_zone(ind_ptr_blk, &ind_buf)?;
                }
                else {
                    // ---- Triple indirect ----
                    let trel = block_idx - tind_zone_start;
                    let ppb2 = ptrs_per_block * ptrs_per_block;
                    let dind_i = trel / ppb2;
                    let ind_i = (trel % ppb2) / ptrs_per_block;
                    let blk_i = trel % ptrs_per_block;

                    // Level 1: tind pointer block
                    let tind_ptr_blk = {
                        self.get_inode(inode_num)?.get_blocks()[consts::TINDIRECT_ZONE as usize]
                    };
                    let tind_ptr_blk = if tind_ptr_blk == 0 {
                        let nb = self.alloc_zone()?;
                        self.write_zone(nb, &zeros)?;
                        let mut blocks = self.get_inode(inode_num)?.get_blocks();
                        blocks[consts::TINDIRECT_ZONE as usize] = nb;
                        self.get_inode_mut(inode_num)?.set_blocks(&blocks);
                        nb
                    }
                    else {
                        tind_ptr_blk
                    };

                    // Level 2: dind pointer block within tind
                    let mut tind_buf = zeros.clone();
                    self.read_zone(tind_ptr_blk, &mut tind_buf)?;
                    let dind_ptr_blk = read_ptr(&tind_buf, dind_i);
                    let dind_ptr_blk = if dind_ptr_blk == 0 {
                        let nb = self.alloc_zone()?;
                        self.write_zone(nb, &zeros)?;
                        write_ptr(&mut tind_buf, dind_i, nb);
                        self.write_zone(tind_ptr_blk, &tind_buf)?;
                        nb
                    }
                    else {
                        dind_ptr_blk
                    };

                    // Level 3: indirect pointer block within dind
                    let mut dind_buf = zeros.clone();
                    self.read_zone(dind_ptr_blk, &mut dind_buf)?;
                    let ind_ptr_blk = read_ptr(&dind_buf, ind_i);
                    let ind_ptr_blk = if ind_ptr_blk == 0 {
                        let nb = self.alloc_zone()?;
                        self.write_zone(nb, &zeros)?;
                        write_ptr(&mut dind_buf, ind_i, nb);
                        self.write_zone(dind_ptr_blk, &dind_buf)?;
                        nb
                    }
                    else {
                        ind_ptr_blk
                    };

                    // Data block
                    let nb = self.alloc_zone()?;
                    self.write_zone(nb, &zeros)?;
                    let mut ind_buf = zeros.clone();
                    self.read_zone(ind_ptr_blk, &mut ind_buf)?;
                    write_ptr(&mut ind_buf, blk_i, nb);
                    self.write_zone(ind_ptr_blk, &ind_buf)?;
                }
            }
        }
        else {
            // ==============================================================
            // SHRINK: free blocks new_num_blocks..old_num_blocks
            // ==============================================================
            let bsz = bsize as usize;

            // ---- 1. Direct blocks ----
            let dir_from = new_num_blocks.min(n_direct);
            let dir_to = old_num_blocks.min(n_direct);
            for i in dir_from..dir_to {
                let blk = { self.get_inode(inode_num)?.get_blocks()[i] };
                if blk != 0 {
                    let _ = self.free_zone(blk);
                    let mut blocks = self.get_inode(inode_num)?.get_blocks();
                    blocks[i] = 0;
                    self.get_inode_mut(inode_num)?.set_blocks(&blocks);
                }
            }

            // ---- 2. Single indirect ----
            if old_num_blocks > ind_zone_start {
                let ind_ptr_blk =
                    { self.get_inode(inode_num)?.get_blocks()[consts::INDIRECT_ZONE as usize] };
                if ind_ptr_blk != 0 {
                    // Range of entries within the indirect block to free.
                    let entry_from = new_num_blocks
                        .saturating_sub(ind_zone_start)
                        .min(ptrs_per_block);
                    let entry_to = (old_num_blocks - ind_zone_start).min(ptrs_per_block);

                    let mut buf = vec![0u8; bsz];
                    self.read_zone(ind_ptr_blk, &mut buf)?;
                    for i in entry_from..entry_to {
                        let blk = read_ptr(&buf, i);
                        if blk != 0 {
                            let _ = self.free_zone(blk);
                            write_ptr(&mut buf, i, 0);
                        }
                    }
                    self.write_zone(ind_ptr_blk, &buf)?;

                    // Free the pointer block itself if no indirect entries remain.
                    if new_num_blocks <= ind_zone_start {
                        let _ = self.free_zone(ind_ptr_blk);
                        let mut blocks = self.get_inode(inode_num)?.get_blocks();
                        blocks[consts::INDIRECT_ZONE as usize] = 0;
                        self.get_inode_mut(inode_num)?.set_blocks(&blocks);
                    }
                }
            }

            // ---- 3. Double indirect ----
            if old_num_blocks > dind_zone_start {
                let dind_ptr_blk =
                    { self.get_inode(inode_num)?.get_blocks()[consts::DINDIRECT_ZONE as usize] };
                if dind_ptr_blk != 0 {
                    // Relative range within the dind address space.
                    let drel_from = new_num_blocks
                        .saturating_sub(dind_zone_start)
                        .min(ptrs_per_block * ptrs_per_block);
                    let drel_to =
                        (old_num_blocks - dind_zone_start).min(ptrs_per_block * ptrs_per_block);

                    // Which indirect pointer blocks are affected?
                    let ind_from = drel_from / ptrs_per_block;
                    let ind_to = (drel_to + ptrs_per_block - 1) / ptrs_per_block;

                    let mut dind_buf = vec![0u8; bsz];
                    self.read_zone(dind_ptr_blk, &mut dind_buf)?;
                    let mut dind_dirty = false;

                    for ind_i in ind_from..ind_to {
                        let ind_ptr_blk = read_ptr(&dind_buf, ind_i);
                        if ind_ptr_blk != 0 {
                            // Which data-block entries inside this indirect block to free?
                            let blk_start = if ind_i == ind_from {
                                drel_from % ptrs_per_block
                            }
                            else {
                                0
                            };
                            let blk_end = {
                                let abs_end = drel_to.min((ind_i + 1) * ptrs_per_block);
                                abs_end - ind_i * ptrs_per_block
                            };

                            let mut ind_buf = vec![0u8; bsz];
                            self.read_zone(ind_ptr_blk, &mut ind_buf)?;
                            for j in blk_start..blk_end {
                                let blk = read_ptr(&ind_buf, j);
                                if blk != 0 {
                                    let _ = self.free_zone(blk);
                                    write_ptr(&mut ind_buf, j, 0);
                                }
                            }
                            self.write_zone(ind_ptr_blk, &ind_buf)?;

                            // Free this indirect pointer block if we cleared it from the
                            // start (meaning no kept entries precede the freed range).
                            if blk_start == 0 {
                                let _ = self.free_zone(ind_ptr_blk);
                                write_ptr(&mut dind_buf, ind_i, 0);
                                dind_dirty = true;
                            }
                        }
                    }

                    if dind_dirty {
                        self.write_zone(dind_ptr_blk, &dind_buf)?;
                    }

                    // Free the dind pointer block if no indirect entries remain.
                    if new_num_blocks <= dind_zone_start {
                        let _ = self.free_zone(dind_ptr_blk);
                        let mut blocks = self.get_inode(inode_num)?.get_blocks();
                        blocks[consts::DINDIRECT_ZONE as usize] = 0;
                        self.get_inode_mut(inode_num)?.set_blocks(&blocks);
                    }
                }
            }

            // ---- 4. Triple indirect ----
            if old_num_blocks > tind_zone_start {
                let tind_ptr_blk =
                    { self.get_inode(inode_num)?.get_blocks()[consts::TINDIRECT_ZONE as usize] };
                if tind_ptr_blk != 0 {
                    let ppb2 = ptrs_per_block * ptrs_per_block;

                    let trel_from = new_num_blocks
                        .saturating_sub(tind_zone_start)
                        .min(ptrs_per_block * ppb2);
                    let trel_to = (old_num_blocks - tind_zone_start).min(ptrs_per_block * ppb2);

                    let dind_from = trel_from / ppb2;
                    let dind_to = (trel_to + ppb2 - 1) / ppb2;

                    let mut tind_buf = vec![0u8; bsz];
                    self.read_zone(tind_ptr_blk, &mut tind_buf)?;
                    let mut tind_dirty = false;

                    for dind_i in dind_from..dind_to {
                        let dind_ptr_blk = read_ptr(&tind_buf, dind_i);
                        if dind_ptr_blk != 0 {
                            // Relative range within this dind's address space.
                            let drel_from = trel_from.saturating_sub(dind_i * ppb2).min(ppb2);
                            let drel_to = trel_to.min((dind_i + 1) * ppb2) - dind_i * ppb2;

                            let ind_from = drel_from / ptrs_per_block;
                            let ind_to = (drel_to + ptrs_per_block - 1) / ptrs_per_block;

                            let mut dind_buf = vec![0u8; bsz];
                            self.read_zone(dind_ptr_blk, &mut dind_buf)?;
                            let mut dind_dirty = false;

                            for ind_i in ind_from..ind_to {
                                let ind_ptr_blk = read_ptr(&dind_buf, ind_i);
                                if ind_ptr_blk != 0 {
                                    let blk_start = if ind_i == ind_from {
                                        drel_from % ptrs_per_block
                                    }
                                    else {
                                        0
                                    };
                                    let blk_end = {
                                        let abs_end = drel_to.min((ind_i + 1) * ptrs_per_block);
                                        abs_end - ind_i * ptrs_per_block
                                    };

                                    let mut ind_buf = vec![0u8; bsz];
                                    self.read_zone(ind_ptr_blk, &mut ind_buf)?;
                                    for j in blk_start..blk_end {
                                        let blk = read_ptr(&ind_buf, j);
                                        if blk != 0 {
                                            let _ = self.free_zone(blk);
                                            write_ptr(&mut ind_buf, j, 0);
                                        }
                                    }
                                    self.write_zone(ind_ptr_blk, &ind_buf)?;

                                    if blk_start == 0 {
                                        let _ =
                                            self.free_zone(ind_ptr_blk);
                                        write_ptr(&mut dind_buf, ind_i, 0);
                                        dind_dirty = true;
                                    }
                                }
                            }

                            if dind_dirty {
                                self.write_zone(dind_ptr_blk, &dind_buf)?;
                            }

                            // Free the dind pointer block if we cleared it from the start.
                            if drel_from == 0 {
                                let _ = self.free_zone(dind_ptr_blk);
                                write_ptr(&mut tind_buf, dind_i, 0);
                                tind_dirty = true;
                            }
                        }
                    }

                    if tind_dirty {
                        self.write_zone(tind_ptr_blk, &tind_buf)?;
                    }

                    // Free the tind pointer block if no dind entries remain.
                    if new_num_blocks <= tind_zone_start {
                        let _ = self.free_zone(tind_ptr_blk);
                        let mut blocks = self.get_inode(inode_num)?.get_blocks();
                        blocks[consts::TINDIRECT_ZONE as usize] = 0;
                        self.get_inode_mut(inode_num)?.set_blocks(&blocks);
                    }
                }
            }
        }

        self.get_inode_mut(inode_num)?.set_size(size);
        Ok(size)
    }

    fn write_symlink(&mut self, inode: u64, target: &str) -> io::Result<u64> {
        // The target is stored as the contents of the link, which must fit
        // in one zone.
        let target_bytes = target.len();
        if target_bytes >= self.superblock.block_size as usize {
            return Err(Error::new(ErrorKind::FileTooLarge, "symlink target too long"));
        }
        self.truncate(inode, 0)?;
        self.write_file(inode, 0, target.as_bytes())?;
        Ok(target_bytes as u64)
    }

    fn read_symlink(&mut self, inode: u64) -> io::Result<String> {
        let size = self.inode_ref(inode)?.size as usize;
        let mut data = vec![0u8; usize::min(size, self.superblock.block_size as usize)];
        let n = self.read_file(inode, 0, &mut data)? as usize;
        data.truncate(n);
        // Some writers NUL-terminate the target.
        if let Some(end) = data.iter().position(|&b| b == 0) {
            data.truncate(end);
        }
        Ok(String::from_utf8_lossy(&data).to_string())
    }

    fn sync(&mut self) -> io::Result<()> {
        self.stream
            .seek(SeekFrom::Start(self.superblock.block_size as u64 * 2))?;
        self.stream.write_all(self.imap.get_map())?;
        self.stream.seek(SeekFrom::Start(
            self.superblock.block_size as u64 * (2 + self.superblock.imap_blocks as u64),
        ))?;
        self.stream.write_all(self.zmap.get_map())?;
        self.stream.seek(SeekFrom::Start(
            self.superblock.block_size as u64
                * (2 + self.superblock.imap_blocks as u64 + self.superblock.zmap_blocks as u64),
        ))?;
        let mut table = Vec::with_capacity(self.inodes.len() * consts::INODE_BYTES as usize);
        self.inodes
            .iter()
            .for_each(|inode| table.extend_from_slice(inode.as_bytes()));
        self.stream.write_all(&table)?;
        self.write_back_dirty_blocks()?;
        self.stream.flush()?;
        self.stream.sync_data()
    }
}
