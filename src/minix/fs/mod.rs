//! Minix 3 File System
//!
//! © Stephen Marz
//! 8 June 2026
pub use super::Bitmap;
pub use super::Inode;
pub use super::Superblock;
use crate::cache::BlockCache;
use std::{
    fs::File,
    io::{self, Seek, SeekFrom, Write},
};
pub use support::check_valid;

pub mod build;
pub mod create;
pub mod implfs;
pub mod support;

pub struct MinixFileSystem {
    pub superblock: Superblock,
    pub imap: Bitmap,
    pub zmap: Bitmap,
    pub inodes: Vec<Inode>,
    pub stream: File,
    pub bcache: BlockCache,
}

impl MinixFileSystem {
    pub fn write_back_dirty_blocks(&mut self) -> io::Result<()> {
        let mut result = Ok(());
        self.bcache.for_each_dirty(|(&block_num, cb)| {
            if result.is_err() {
                return;
            }
            let offset = block_num * self.superblock.block_size as u64;
            result = self
                .stream
                .seek(SeekFrom::Start(offset))
                .and_then(|_| self.stream.write_all(&cb.data));
        });
        result?;
        self.bcache.clear();
        Ok(())
    }

    /// Collect every non-zero data zone of an inode in logical order
    /// (direct, then single, double, and triple indirect).
    pub fn zone_list(&mut self, inode_num: u64) -> io::Result<Vec<u64>> {
        use super::{consts, get_indirect_zone};
        let zones = self.inode_ref(inode_num)?.zones;
        let mut out: Vec<u64> = zones[..consts::INDIRECT_ZONE]
            .iter()
            .filter(|&&z| z != 0)
            .map(|&z| z as u64)
            .collect();
        let ind = zones[consts::INDIRECT_ZONE] as u64;
        if ind != 0 {
            out.extend(
                get_indirect_zone(self, ind)?
                    .into_iter()
                    .filter(|&z| z != 0)
                    .map(|z| z as u64),
            );
        }
        let dind = zones[consts::DINDIRECT_ZONE] as u64;
        if dind != 0 {
            for ind in get_indirect_zone(self, dind)?
                .into_iter()
                .filter(|&z| z != 0)
            {
                out.extend(
                    get_indirect_zone(self, ind as u64)?
                        .into_iter()
                        .filter(|&z| z != 0)
                        .map(|z| z as u64),
                );
            }
        }
        let tind = zones[consts::TINDIRECT_ZONE] as u64;
        if tind != 0 {
            for dind in get_indirect_zone(self, tind)?
                .into_iter()
                .filter(|&z| z != 0)
            {
                for ind in get_indirect_zone(self, dind as u64)?
                    .into_iter()
                    .filter(|&z| z != 0)
                {
                    out.extend(
                        get_indirect_zone(self, ind as u64)?
                            .into_iter()
                            .filter(|&z| z != 0)
                            .map(|z| z as u64),
                    );
                }
            }
        }
        Ok(out)
    }

    /// Append every zone (data and pointer zones) referenced by an inode to
    /// `out`, regardless of its recorded size. Pointers outside the data area
    /// are skipped rather than followed.
    pub fn collect_zones(&mut self, inode_num: u64, out: &mut Vec<u64>) -> io::Result<()> {
        use super::{consts, get_indirect_zone};
        let first = self.superblock.first_data_zone as u64;
        let num_zones = self.superblock.num_zones as u64;
        let zones = self.inode_ref(inode_num)?.zones;
        fn walk(
            fs: &mut MinixFileSystem,
            zone: u64,
            level: u32,
            range: (u64, u64),
            out: &mut Vec<u64>,
        ) -> io::Result<()> {
            if zone < range.0 || zone >= range.1 {
                return Ok(());
            }
            if level > 0 {
                for z in get_indirect_zone(fs, zone)? {
                    walk(fs, z as u64, level - 1, range, out)?;
                }
            }
            out.push(zone);
            Ok(())
        }
        for &z in &zones[..consts::INDIRECT_ZONE] {
            walk(self, z as u64, 0, (first, num_zones), out)?;
        }
        walk(
            self,
            zones[consts::INDIRECT_ZONE] as u64,
            1,
            (first, num_zones),
            out,
        )?;
        walk(
            self,
            zones[consts::DINDIRECT_ZONE] as u64,
            2,
            (first, num_zones),
            out,
        )?;
        walk(
            self,
            zones[consts::TINDIRECT_ZONE] as u64,
            3,
            (first, num_zones),
            out,
        )?;
        Ok(())
    }

    /// Free every zone (data and pointer zones) of an inode regardless of its
    /// recorded size, and clear its zone pointers.
    pub fn free_all_zones(&mut self, inode_num: u64) -> io::Result<()> {
        use super::consts;
        let mut to_free = Vec::new();
        self.collect_zones(inode_num, &mut to_free)?;
        for z in to_free {
            // Ignore bitmap errors on corrupt pointers; there is nothing
            // better to do than to keep going.
            let _ = self.free_zone(z);
        }
        self.inode_mut_ref(inode_num)?.zones = [0; consts::NUM_ZONE_POINTERS];
        Ok(())
    }

    /// Bounds-checked access to the in-memory inode table.
    pub fn inode_ref(&self, inode_num: u64) -> io::Result<&Inode> {
        if inode_num == 0 || inode_num > self.superblock.num_inodes as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Invalid inode number: {}", inode_num),
            ));
        }
        Ok(&self.inodes[(inode_num - 1) as usize])
    }

    pub fn inode_mut_ref(&mut self, inode_num: u64) -> io::Result<&mut Inode> {
        if inode_num == 0 || inode_num > self.superblock.num_inodes as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Invalid inode number: {}", inode_num),
            ));
        }
        Ok(&mut self.inodes[(inode_num - 1) as usize])
    }

    /// Allocate a zone from the zone bitmap.
    pub fn alloc_zone(&mut self) -> io::Result<u64> {
        // The zone map's bit 0 is reserved, so bit n is zone
        // first_data_zone + n - 1.
        match self.zmap.take_next() {
            Some(t) if t > 0 => Ok(self.superblock.first_data_zone as u64 + t as u64 - 1),
            Some(t) => {
                let _ = self.zmap.clear(t);
                Err(io::Error::new(
                    io::ErrorKind::StorageFull,
                    "no zones left to allocate",
                ))
            }
            None => Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "no zones left to allocate",
            )),
        }
    }

    /// Return a zone to the zone bitmap.
    pub fn free_zone(&mut self, zone: u64) -> io::Result<()> {
        let first = self.superblock.first_data_zone as u64;
        if zone < first || zone >= self.superblock.num_zones as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("zone {} is not a data zone", zone),
            ));
        }
        self.zmap.clear((zone - first + 1) as usize)
    }
}
