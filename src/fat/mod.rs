//! FAT File System Driver
//!
//! A read/write driver for FAT12, FAT16 and FAT32 with VFAT long file names.
//! FAT has no inodes, so this driver synthesizes stable inode numbers: the
//! root directory is inode 1 and every other file or directory gets a number
//! the first time it is seen, keyed by the byte offset of its 8.3 short
//! directory entry.
//!
//! The first FAT is decoded into memory when the volume is opened. Every
//! change (FAT, directory entries and file data) is buffered in memory by
//! [`Image`] and only reaches the disk on [`FileSystem::sync`], which also
//! writes every FAT copy and updates the FAT32 FSInfo sector.
//!
//! © Stephen Marz
//! 19 December 2026
mod bpb;
mod dir;
mod mkfs;
mod node;

use crate::{
    filetype::FileType,
    fs::{AllocationData, DirEntry, FileSystem, FsDriver, FsStats, InodeOperations, NewAttr},
    image::{Image, le},
};
use bpb::{Bpb, FatKind};
use dir::{ATTR_ARCHIVE, ATTR_DIRECTORY, ATTR_READ_ONLY, DELETED, SLOT};
use node::FatNode;
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    time::{SystemTime, UNIX_EPOCH},
};

/// The inode number of the root directory.
pub const ROOT_INO: u64 = 1;
/// The largest directory FAT allows (65536 entries).
const MAX_DIR_BYTES: u64 = 65536 * SLOT as u64;
/// FSInfo signatures.
const FSINFO_LEAD_SIG: u32 = 0x4161_5252;
const FSINFO_STRUC_SIG: u32 = 0x6141_7272;
const FSINFO_TRAIL_SIG: u32 = 0xAA55_0000;

/// The FAT driver plug-in.
pub struct FatDriver;

/// The single instance of the FAT driver, for the driver registry.
pub static DRIVER: FatDriver = FatDriver;

impl FsDriver for FatDriver {
    fn name(&self) -> &'static str {
        "fat"
    }

    fn description(&self) -> &'static str {
        "FAT12/FAT16/FAT32 (MS-DOS/VFAT) with long file names"
    }

    fn fs_types(&self) -> &'static [&'static str] {
        &["fat", "fat12", "fat16", "fat32", "vfat"]
    }

    fn probe(&self, image: &mut File) -> io::Result<bool> {
        let len = image.seek(SeekFrom::End(0))?;
        if len < 512 {
            return Ok(false);
        }
        let mut sector = [0u8; 512];
        image.seek(SeekFrom::Start(0))?;
        image.read_exact(&mut sector)?;
        image.seek(SeekFrom::Start(0))?;
        Ok(Bpb::parse(&sector).is_ok())
    }

    fn open(&self, image: File, writable: bool) -> io::Result<Box<dyn FileSystem>> {
        Ok(Box::new(FatFileSystem::open(image, writable)?))
    }

    fn mkfs(&self, fs_type: &str, image: &mut File, size: u64) -> io::Result<()> {
        let kind = match fs_type {
            "fat" | "vfat" => None,
            "fat12" => Some(FatKind::Fat12),
            "fat16" => Some(FatKind::Fat16),
            "fat32" => Some(FatKind::Fat32),
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{}: not a FAT file system type", other),
                ));
            }
        };
        mkfs::mkfs(image, size, kind)
    }
}

/// One entry of a directory listing, with the location of its slots.
#[derive(Debug, Clone)]
struct Listed {
    name: String,
    id: u64,
    short: [u8; 11],
    short_off: u64,
    lfn_offs: Vec<u64>,
}

/// The physical layout of a directory: the byte offsets of its pieces (one
/// per cluster, or the single fixed root region) and the size of a piece.
struct DirLayout {
    chunks: Vec<u64>,
    chunk_len: u64,
}

impl DirLayout {
    fn slots(&self) -> usize {
        (self.chunks.len() as u64 * self.chunk_len / SLOT as u64) as usize
    }

    fn slot_offset(&self, idx: usize) -> u64 {
        let byte = idx as u64 * SLOT as u64;
        self.chunks[(byte / self.chunk_len) as usize] + byte % self.chunk_len
    }
}

/// An opened FAT12/16/32 volume.
pub struct FatFileSystem {
    image: Image,
    bpb: Bpb,
    writable: bool,
    /// Decoded entries of the first FAT (FAT32 values without the top 4
    /// bits).
    fat: Vec<u32>,
    /// Raw bytes of the first FAT, re-encoded on sync. Keeping them
    /// preserves the reserved top bits of FAT32 entries.
    fat_raw: Vec<u8>,
    fat_dirty: bool,
    free_clusters: u64,
    /// Where the next cluster search starts.
    next_free: u32,
    nodes: HashMap<u64, FatNode>,
    /// Short entry byte offset to inode number.
    ids: HashMap<u64, u64>,
    next_id: u64,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn not_found(name: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("{}: No such file or directory.", name),
    )
}

fn no_inode(ino: u64) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("inode {}: not found", ino))
}

impl FatFileSystem {
    /// Open the FAT volume on `file`.
    pub fn open(file: File, writable: bool) -> io::Result<Self> {
        let mut image = Image::new(file)?;
        if image.len() < 512 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "FAT: image is too small",
            ));
        }
        let sector = image.read_vec(0, 512)?;
        let bpb = Bpb::parse(&sector)?;
        if image.len() < bpb.data_offset() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "FAT: image is smaller than the file system metadata",
            ));
        }
        let fat_raw = image.read_vec(
            bpb.fat_offset(0),
            (bpb.fat_sectors * bpb.bytes_per_sector) as usize,
        )?;
        let entries = bpb.clusters as usize + 2;
        let fat: Vec<u32> = (0..entries)
            .map(|n| decode_entry(bpb.kind, &fat_raw, n))
            .collect();
        let free_clusters = fat[2..].iter().filter(|&&v| v == 0).count() as u64;

        let mut fs = Self {
            image,
            bpb,
            writable,
            fat,
            fat_raw,
            fat_dirty: false,
            free_clusters,
            next_free: 2,
            nodes: HashMap::new(),
            ids: HashMap::new(),
            next_id: ROOT_INO + 1,
        };
        if let Some(hint) = fs.read_fsinfo()?.map(|(_, next)| next) {
            if fs.bpb.valid_cluster(hint) {
                fs.next_free = hint;
            }
        }

        let cs = fs.bpb.cluster_size();
        let mut root = FatNode::from_entry(&[0u8; SLOT], false, cs);
        root.attr = ATTR_DIRECTORY;
        root.parent = ROOT_INO;
        if fs.bpb.kind == FatKind::Fat32 {
            root.first_cluster = fs.bpb.root_cluster;
            root.chain = fs.chain_of(fs.bpb.root_cluster);
        } else {
            root.fixed_bytes = fs.bpb.root_dir_bytes();
        }
        fs.nodes.insert(ROOT_INO, root);
        Ok(fs)
    }

    // Helpers: errors and lookups

    fn check_writable(&self) -> io::Result<()> {
        if self.writable {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "read-only file system",
            ))
        }
    }

    fn node(&self, ino: u64) -> io::Result<&FatNode> {
        self.nodes.get(&ino).ok_or_else(|| no_inode(ino))
    }

    fn node_mut(&mut self, ino: u64) -> io::Result<&mut FatNode> {
        self.nodes.get_mut(&ino).ok_or_else(|| no_inode(ino))
    }

    fn file_node(&self, ino: u64) -> io::Result<&FatNode> {
        let node = self.node(ino)?;
        if node.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                format!("inode {}: is a directory", ino),
            ));
        }
        Ok(node)
    }

    // FAT handling

    fn is_eoc(&self, v: u32) -> bool {
        v >= self.bpb.kind.eoc_min()
    }

    /// Follow the chain starting at `first`, stopping at the end-of-chain
    /// marker or at anything invalid (free, bad, out of range or a loop).
    fn chain_of(&self, first: u32) -> Vec<u32> {
        let mut chain = Vec::new();
        let mut c = first;
        while self.bpb.valid_cluster(c) && (chain.len() as u64) < self.bpb.clusters {
            chain.push(c);
            let next = self.fat[c as usize];
            if self.is_eoc(next) {
                break;
            }
            c = next;
        }
        chain
    }

    /// Allocate `n` free clusters, preferring contiguity starting at `hint`,
    /// and link them into a chain ending with EOC.
    fn alloc_clusters(&mut self, n: usize, hint: u32) -> io::Result<Vec<u32>> {
        if (n as u64) > self.free_clusters {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "no space left on device",
            ));
        }
        let first = 2u64;
        let end = self.bpb.clusters + 2;
        let start = if self.bpb.valid_cluster(hint) {
            hint
        } else {
            self.next_free
        };
        let start = if self.bpb.valid_cluster(start) {
            start as u64
        } else {
            first
        };
        let mut found = Vec::with_capacity(n);
        let mut c = start;
        for _ in 0..self.bpb.clusters {
            if found.len() == n {
                break;
            }
            if self.fat[c as usize] == 0 {
                found.push(c as u32);
            }
            c += 1;
            if c >= end {
                c = first;
            }
        }
        if found.len() < n {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "no space left on device (the free cluster count is inconsistent)",
            ));
        }
        let eoc = self.bpb.kind.eoc();
        for (i, &c) in found.iter().enumerate() {
            self.fat[c as usize] = found.get(i + 1).copied().unwrap_or(eoc);
        }
        self.free_clusters -= n as u64;
        self.fat_dirty = true;
        if let Some(&last) = found.last() {
            self.next_free = if (last as u64 + 1) < end { last + 1 } else { 2 };
        }
        Ok(found)
    }

    fn free_clusters_of(&mut self, chain: &[u32]) {
        for &c in chain {
            if self.bpb.valid_cluster(c) && self.fat[c as usize] != 0 {
                self.fat[c as usize] = 0;
                self.free_clusters += 1;
            }
        }
        self.fat_dirty = true;
    }

    fn zero_cluster(&mut self, c: u32) -> io::Result<()> {
        self.image
            .zero(self.bpb.cluster_offset(c), self.bpb.cluster_size())
    }

    /// Append `n` zeroed clusters to the chain of node `ino`.
    fn grow_chain(&mut self, ino: u64, n: usize) -> io::Result<()> {
        if n == 0 {
            return Ok(());
        }
        let last = self.node(ino)?.chain.last().copied();
        let hint = last.map(|l| l + 1).unwrap_or(self.next_free);
        let new = self.alloc_clusters(n, hint)?;
        for &c in &new {
            self.zero_cluster(c)?;
        }
        if let Some(l) = last {
            self.fat[l as usize] = new[0];
        }
        let node = self.node_mut(ino)?;
        if last.is_none() {
            node.first_cluster = new[0];
            node.dirty = true;
        }
        node.chain.extend_from_slice(&new);
        Ok(())
    }

    fn read_fsinfo(&mut self) -> io::Result<Option<(u32, u32)>> {
        if self.bpb.kind != FatKind::Fat32 || self.bpb.fsinfo_sector == 0 {
            return Ok(None);
        }
        let s = self
            .image
            .read_vec(self.bpb.fsinfo_sector * self.bpb.bytes_per_sector, 512)?;
        if le::u32_at(&s, 0) != FSINFO_LEAD_SIG
            || le::u32_at(&s, 484) != FSINFO_STRUC_SIG
            || le::u32_at(&s, 508) != FSINFO_TRAIL_SIG
        {
            return Ok(None);
        }
        Ok(Some((le::u32_at(&s, 488), le::u32_at(&s, 492))))
    }

    /// Update the free count and next free hint of the FSInfo sector and its
    /// backup, when present and valid.
    fn write_fsinfo(&mut self) -> io::Result<()> {
        if self.bpb.kind != FatKind::Fat32 || self.bpb.fsinfo_sector == 0 {
            return Ok(());
        }
        let mut sectors = vec![self.bpb.fsinfo_sector];
        if self.bpb.backup_boot_sector != 0
            && self.bpb.backup_boot_sector + self.bpb.fsinfo_sector < self.bpb.reserved_sectors
        {
            sectors.push(self.bpb.backup_boot_sector + self.bpb.fsinfo_sector);
        }
        for sector in sectors {
            let off = sector * self.bpb.bytes_per_sector;
            let mut s = self.image.read_vec(off, 512)?;
            if le::u32_at(&s, 0) != FSINFO_LEAD_SIG
                || le::u32_at(&s, 484) != FSINFO_STRUC_SIG
                || le::u32_at(&s, 508) != FSINFO_TRAIL_SIG
            {
                continue;
            }
            le::put_u32(&mut s, 488, self.free_clusters as u32);
            le::put_u32(&mut s, 492, self.next_free);
            self.image.write_at(off, &s)?;
        }
        Ok(())
    }

    // Directories

    fn layout(&self, dir: u64) -> io::Result<DirLayout> {
        let node = self.node(dir)?;
        if !node.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("inode {}: not a directory", dir),
            ));
        }
        if node.fixed_bytes != 0 {
            return Ok(DirLayout {
                chunks: vec![self.bpb.root_dir_offset()],
                chunk_len: node.fixed_bytes,
            });
        }
        Ok(DirLayout {
            chunks: node
                .chain
                .iter()
                .map(|&c| self.bpb.cluster_offset(c))
                .collect(),
            chunk_len: self.bpb.cluster_size(),
        })
    }

    fn read_raw_dir(&mut self, layout: &DirLayout) -> io::Result<Vec<u8>> {
        let mut buf = vec![0u8; layout.chunks.len() * layout.chunk_len as usize];
        for (i, &off) in layout.chunks.iter().enumerate() {
            let start = i * layout.chunk_len as usize;
            self.image
                .read_at(off, &mut buf[start..start + layout.chunk_len as usize])?;
        }
        Ok(buf)
    }

    /// List `dir`, registering a node for every entry not seen before.
    fn load_dir(&mut self, dir: u64) -> io::Result<Vec<Listed>> {
        let layout = self.layout(dir)?;
        let raw = self.read_raw_dir(&layout)?;
        let fat32 = self.bpb.kind == FatKind::Fat32;
        let cs = self.bpb.cluster_size();
        let mut out = Vec::new();
        for e in dir::parse(&raw) {
            let short_off = layout.slot_offset(e.short_slot);
            let lfn_offs: Vec<u64> = (e.first_slot..e.short_slot)
                .map(|i| layout.slot_offset(i))
                .collect();
            let id = match self.ids.get(&short_off) {
                Some(&id) if self.nodes.contains_key(&id) => id,
                _ => {
                    let mut node = FatNode::from_entry(&e.data, fat32, cs);
                    node.parent = dir;
                    node.entry_off = short_off;
                    node.lfn_offs = lfn_offs.clone();
                    node.chain = self.chain_of(node.first_cluster);
                    let id = self.next_id;
                    self.next_id += 1;
                    self.ids.insert(short_off, id);
                    self.nodes.insert(id, node);
                    id
                }
            };
            out.push(Listed {
                name: e.name.clone(),
                id,
                short: e.short_name(),
                short_off,
                lfn_offs,
            });
        }
        Ok(out)
    }

    fn find(&mut self, dir: u64, name: &str) -> io::Result<Listed> {
        let mut listing = self.load_dir(dir)?;
        let pos = listing
            .iter()
            .position(|e| e.name == name)
            .or_else(|| listing.iter().position(|e| dir::names_equal(&e.name, name)))
            .ok_or_else(|| not_found(name))?;
        Ok(listing.swap_remove(pos))
    }

    /// Find `n` consecutive free slots in `dir`, growing it if needed.
    /// Slots in `also_free` are treated as free (used by rename).
    fn find_free_slots(&mut self, dir: u64, n: usize, also_free: &[u64]) -> io::Result<Vec<u64>> {
        loop {
            let layout = self.layout(dir)?;
            let raw = self.read_raw_dir(&layout)?;
            let mut ended = false;
            let mut run_start = 0usize;
            let mut run_len = 0usize;
            for i in 0..layout.slots() {
                let first = raw[i * SLOT];
                if first == 0 {
                    ended = true;
                }
                let free = ended || first == DELETED || also_free.contains(&layout.slot_offset(i));
                if !free {
                    run_len = 0;
                    continue;
                }
                if run_len == 0 {
                    run_start = i;
                }
                run_len += 1;
                if run_len == n {
                    return Ok((run_start..run_start + n)
                        .map(|i| layout.slot_offset(i))
                        .collect());
                }
            }
            self.extend_dir(dir)?;
        }
    }

    /// Add one zeroed cluster to directory `dir`.
    fn extend_dir(&mut self, dir: u64) -> io::Result<()> {
        let node = self.node(dir)?;
        if node.fixed_bytes != 0 {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "root directory is full",
            ));
        }
        if (node.chain.len() as u64 + 1) * self.bpb.cluster_size() > MAX_DIR_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "directory is full (65536 entries)",
            ));
        }
        self.grow_chain(dir, 1)?;
        if dir != ROOT_INO {
            self.write_node(dir)?;
        }
        Ok(())
    }

    fn write_slots(&mut self, offs: &[u64], slots: &[[u8; SLOT]]) -> io::Result<()> {
        for (&off, slot) in offs.iter().zip(slots) {
            self.image.write_at(off, slot)?;
        }
        Ok(())
    }

    fn delete_slots(&mut self, offs: &[u64]) -> io::Result<()> {
        for &off in offs {
            self.image.write_at(off, &[DELETED])?;
        }
        Ok(())
    }

    /// The cluster stored in `..` entries that point at `dir`.
    fn dir_cluster(&self, dir: u64) -> io::Result<u32> {
        if dir == ROOT_INO {
            Ok(0)
        } else {
            Ok(self.node(dir)?.first_cluster)
        }
    }

    /// Write the node's fields back into its short directory entry.
    fn write_node(&mut self, ino: u64) -> io::Result<()> {
        if ino == ROOT_INO {
            if let Some(root) = self.nodes.get_mut(&ROOT_INO) {
                root.dirty = false;
            }
            return Ok(());
        }
        let node = self.nodes.get(&ino).ok_or_else(|| no_inode(ino))?;
        let off = node.entry_off;
        let mut e = [0u8; SLOT];
        self.image.read_at(off, &mut e)?;
        node.apply_to_entry(&mut e);
        self.image.write_at(off, &e)?;
        self.node_mut(ino)?.dirty = false;
        Ok(())
    }

    /// Update the modification time of directory `dir`.
    fn touch_dir(&mut self, dir: u64, t: u64) -> io::Result<()> {
        if dir == ROOT_INO {
            return Ok(());
        }
        self.node_mut(dir)?.touch(t);
        self.write_node(dir)
    }

    fn encode_fat(&mut self) {
        let kind = self.bpb.kind;
        for (n, &v) in self.fat.iter().enumerate() {
            encode_entry(kind, &mut self.fat_raw, n, v);
        }
    }
}

/// Read FAT entry `n` from the raw FAT bytes.
fn decode_entry(kind: FatKind, raw: &[u8], n: usize) -> u32 {
    match kind {
        FatKind::Fat12 => {
            let off = n * 3 / 2;
            let v = le::u16_at(raw, off) as u32;
            if n & 1 == 1 { v >> 4 } else { v & 0xFFF }
        }
        FatKind::Fat16 => le::u16_at(raw, n * 2) as u32,
        FatKind::Fat32 => le::u32_at(raw, n * 4) & 0x0FFF_FFFF,
    }
}

/// Store FAT entry `n` into the raw FAT bytes.
fn encode_entry(kind: FatKind, raw: &mut [u8], n: usize, v: u32) {
    match kind {
        FatKind::Fat12 => {
            let off = n * 3 / 2;
            if n & 1 == 1 {
                raw[off] = (raw[off] & 0x0F) | ((v << 4) as u8 & 0xF0);
                raw[off + 1] = (v >> 4) as u8;
            } else {
                raw[off] = v as u8;
                raw[off + 1] = (raw[off + 1] & 0xF0) | ((v >> 8) as u8 & 0x0F);
            }
        }
        FatKind::Fat16 => le::put_u16(raw, n * 2, v as u16),
        FatKind::Fat32 => {
            let old = le::u32_at(raw, n * 4);
            le::put_u32(raw, n * 4, (old & 0xF000_0000) | (v & 0x0FFF_FFFF));
        }
    }
}

impl FileSystem for FatFileSystem {
    fn name(&self) -> &str {
        self.bpb.kind.name()
    }

    fn is_writable(&self) -> bool {
        self.writable
    }

    fn root_inode(&self) -> u64 {
        ROOT_INO
    }

    fn stats(&mut self) -> io::Result<FsStats> {
        Ok(FsStats {
            block_size: self.bpb.cluster_size(),
            blocks: AllocationData::new(self.bpb.clusters - self.free_clusters, self.free_clusters),
            inodes: AllocationData::new(0, 0),
        })
    }

    fn block_size(&self) -> u64 {
        self.bpb.cluster_size()
    }

    /// Read cluster `block` of the data region (clusters start at 2).
    fn read_block(&mut self, block: u64, buf: &mut [u8]) -> io::Result<()> {
        if block > u32::MAX as u64 || !self.bpb.valid_cluster(block as u32) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "cluster {} is outside the data region (2..{})",
                    block,
                    self.bpb.clusters + 2
                ),
            ));
        }
        let cs = self.bpb.cluster_size() as usize;
        let n = usize::min(cs, buf.len());
        self.image
            .read_at(self.bpb.cluster_offset(block as u32), &mut buf[..n])?;
        buf[n..].fill(0);
        Ok(())
    }

    fn get_inode(&mut self, ino: u64) -> io::Result<&dyn InodeOperations> {
        Ok(self.node(ino)?)
    }

    fn get_inode_mut(&mut self, ino: u64) -> io::Result<&mut dyn InodeOperations> {
        self.check_writable()?;
        let node = self.node_mut(ino)?;
        node.dirty = true;
        Ok(node)
    }

    fn read_dir(&mut self, dir: u64) -> io::Result<Vec<DirEntry>> {
        let listing = self.load_dir(dir)?;
        Ok(listing
            .into_iter()
            .map(|e| {
                let ftype = self
                    .nodes
                    .get(&e.id)
                    .map(|n| n.get_file_type())
                    .unwrap_or(FileType::Regular);
                DirEntry {
                    name: e.name,
                    ino: e.id,
                    ftype,
                }
            })
            .collect())
    }

    fn lookup(&mut self, dir: u64, name: &str) -> io::Result<u64> {
        Ok(self.find(dir, name)?.id)
    }

    fn create(&mut self, dir: u64, name: &str, ftype: FileType, attr: &NewAttr) -> io::Result<u64> {
        self.check_writable()?;
        let is_dir = match ftype {
            FileType::Directory => true,
            FileType::Regular => false,
            _ => {
                return crate::fs::unsupported("FAT only supports regular files and directories");
            }
        };
        dir::validate_name(name)?;
        let listing = self.load_dir(dir)?;
        if listing.iter().any(|e| dir::names_equal(&e.name, name)) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{}: File exists.", name),
            ));
        }
        let existing: HashSet<[u8; 11]> = listing.iter().map(|e| e.short).collect();

        let mut node = FatNode::from_entry(&[0u8; SLOT], false, self.bpb.cluster_size());
        node.attr = if is_dir { ATTR_DIRECTORY } else { ATTR_ARCHIVE };
        if attr.mode & 0o222 == 0 {
            node.attr |= ATTR_READ_ONLY;
        }
        node.set_all_times(attr.time);
        node.parent = dir;

        let mut slots = dir::build_entry_set(name, &node.to_entry(), &existing)?;
        let offs = self.find_free_slots(dir, slots.len(), &[])?;

        if is_dir {
            let hint = offs
                .last()
                .map(|&o| {
                    let data = self.bpb.data_offset();
                    if o >= data {
                        ((o - data) / self.bpb.cluster_size()) as u32 + 3
                    } else {
                        0
                    }
                })
                .unwrap_or(0);
            let c = self.alloc_clusters(1, hint)?[0];
            self.zero_cluster(c)?;
            node.first_cluster = c;
            node.chain = vec![c];
            let mut dot = node.to_entry();
            dot[0..11].copy_from_slice(b".          ");
            let mut dotdot = node.to_entry();
            dotdot[0..11].copy_from_slice(b"..         ");
            let parent = self.dir_cluster(dir)?;
            le::put_u16(&mut dotdot, 20, (parent >> 16) as u16);
            le::put_u16(&mut dotdot, 26, parent as u16);
            let base = self.bpb.cluster_offset(c);
            self.image.write_at(base, &dot)?;
            self.image.write_at(base + SLOT as u64, &dotdot)?;
            if let Some(short) = slots.last_mut() {
                node.apply_to_entry(short);
            }
        }

        self.write_slots(&offs, &slots)?;
        let Some((&short_off, lfn)) = offs.split_last() else {
            return Err(io::Error::other("FAT: empty directory entry set"));
        };
        node.entry_off = short_off;
        node.lfn_offs = lfn.to_vec();
        let id = self.next_id;
        self.next_id += 1;
        self.ids.insert(short_off, id);
        self.nodes.insert(id, node);
        self.touch_dir(dir, attr.time)?;
        Ok(id)
    }

    fn symlink(
        &mut self,
        _dir: u64,
        _name: &str,
        _target: &str,
        _attr: &NewAttr,
    ) -> io::Result<u64> {
        crate::fs::unsupported("FAT does not support symbolic links")
    }

    fn link(&mut self, _dir: u64, _name: &str, _ino: u64) -> io::Result<()> {
        crate::fs::unsupported("FAT does not support hard links")
    }

    fn unlink(&mut self, dir: u64, name: &str) -> io::Result<()> {
        self.check_writable()?;
        let entry = self.find(dir, name)?;
        if self.node(entry.id)?.is_dir() && !self.load_dir(entry.id)?.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::DirectoryNotEmpty,
                format!("{}: Directory not empty.", name),
            ));
        }
        let chain = std::mem::take(&mut self.node_mut(entry.id)?.chain);
        self.free_clusters_of(&chain);
        let mut offs = entry.lfn_offs.clone();
        offs.push(entry.short_off);
        self.delete_slots(&offs)?;
        self.ids.remove(&entry.short_off);
        self.nodes.remove(&entry.id);
        self.touch_dir(dir, now())
    }

    fn rename(
        &mut self,
        src_dir: u64,
        src_name: &str,
        dst_dir: u64,
        dst_name: &str,
    ) -> io::Result<()> {
        self.check_writable()?;
        dir::validate_name(dst_name)?;
        let src = self.find(src_dir, src_name)?;
        let dst_listing = self.load_dir(dst_dir)?;
        if let Some(d) = dst_listing
            .iter()
            .find(|e| dir::names_equal(&e.name, dst_name))
        {
            if d.id != src.id {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{}: File exists.", dst_name),
                ));
            }
        }
        let id = src.id;
        let is_dir = self.node(id)?.is_dir();
        if is_dir && src_dir != dst_dir {
            // Refuse to move a directory below itself.
            let mut p = dst_dir;
            for _ in 0..=self.nodes.len() {
                if p == id {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("{}: cannot move a directory into itself", src_name),
                    ));
                }
                if p == ROOT_INO {
                    break;
                }
                p = self.node(p)?.parent;
            }
        }

        let existing: HashSet<[u8; 11]> = dst_listing
            .iter()
            .filter(|e| e.id != id)
            .map(|e| e.short)
            .collect();
        let template = self.node(id)?.to_entry();
        let slots = dir::build_entry_set(dst_name, &template, &existing)?;
        let mut old_offs = src.lfn_offs.clone();
        old_offs.push(src.short_off);
        let also_free: &[u64] = if src_dir == dst_dir { &old_offs } else { &[] };
        let new_offs = self.find_free_slots(dst_dir, slots.len(), also_free)?;

        self.delete_slots(&old_offs)?;
        self.write_slots(&new_offs, &slots)?;
        let Some((&short_off, lfn)) = new_offs.split_last() else {
            return Err(io::Error::other("FAT: empty directory entry set"));
        };
        self.ids.remove(&src.short_off);
        self.ids.insert(short_off, id);
        {
            let node = self.node_mut(id)?;
            node.entry_off = short_off;
            node.lfn_offs = lfn.to_vec();
            node.parent = dst_dir;
            node.dirty = false;
        }

        if is_dir && src_dir != dst_dir {
            if let Some(&c) = self.node(id)?.chain.first() {
                let parent = self.dir_cluster(dst_dir)?;
                let off = self.bpb.cluster_offset(c) + SLOT as u64;
                let mut e = [0u8; SLOT];
                self.image.read_at(off, &mut e)?;
                if &e[0..2] == b".." {
                    le::put_u16(&mut e, 20, (parent >> 16) as u16);
                    le::put_u16(&mut e, 26, parent as u16);
                    self.image.write_at(off, &e)?;
                }
            }
        }
        let t = now();
        self.touch_dir(src_dir, t)?;
        if dst_dir != src_dir {
            self.touch_dir(dst_dir, t)?;
        }
        Ok(())
    }

    fn read_file(&mut self, ino: u64, offset: u64, buf: &mut [u8]) -> io::Result<u64> {
        let size = self.file_node(ino)?.size as u64;
        let node = self.nodes.get(&ino).ok_or_else(|| no_inode(ino))?;
        if offset >= size || buf.is_empty() {
            return Ok(0);
        }
        let n = u64::min(buf.len() as u64, size - offset) as usize;
        let cs = self.bpb.cluster_size();
        let mut done = 0usize;
        while done < n {
            let pos = offset + done as u64;
            let Some(&c) = node.chain.get((pos / cs) as usize) else {
                if done == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("inode {}: cluster chain is shorter than the file size", ino),
                    ));
                }
                break;
            };
            let within = pos % cs;
            let len = usize::min((cs - within) as usize, n - done);
            self.image.read_at(
                self.bpb.cluster_offset(c) + within,
                &mut buf[done..done + len],
            )?;
            done += len;
        }
        Ok(done as u64)
    }

    fn write_file(&mut self, ino: u64, offset: u64, buf: &[u8]) -> io::Result<u64> {
        self.check_writable()?;
        let size = self.file_node(ino)?.size as u64;
        if buf.is_empty() {
            return Ok(0);
        }
        let end = offset.checked_add(buf.len() as u64).unwrap_or(u64::MAX);
        if end > u32::MAX as u64 {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "file too large for FAT (4 GiB limit)",
            ));
        }
        if end > size {
            self.truncate(ino, end)?;
        }
        let cs = self.bpb.cluster_size();
        let node = self.nodes.get(&ino).ok_or_else(|| no_inode(ino))?;
        let mut done = 0usize;
        while done < buf.len() {
            let pos = offset + done as u64;
            let Some(&c) = node.chain.get((pos / cs) as usize) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("inode {}: cluster chain is shorter than the file size", ino),
                ));
            };
            let within = pos % cs;
            let len = usize::min((cs - within) as usize, buf.len() - done);
            self.image
                .write_at(self.bpb.cluster_offset(c) + within, &buf[done..done + len])?;
            done += len;
        }
        Ok(done as u64)
    }

    fn truncate(&mut self, ino: u64, size: u64) -> io::Result<u64> {
        self.check_writable()?;
        let node = self.file_node(ino)?;
        if size > u32::MAX as u64 {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "file too large for FAT (4 GiB limit)",
            ));
        }
        let cs = self.bpb.cluster_size();
        let old = node.size as u64;
        let have = node.chain.len();
        let need = size.div_ceil(cs) as usize;
        if size > old {
            // Zero whatever lies beyond the old end inside clusters that are
            // already allocated, so growing never exposes stale data.
            let first = (old / cs) as usize;
            let zero: Vec<(u32, u64)> = node
                .chain
                .iter()
                .enumerate()
                .skip(first)
                .take(need.saturating_sub(first))
                .map(|(i, &c)| (c, if i == first { old % cs } else { 0 }))
                .collect();
            for (c, from) in zero {
                self.image
                    .zero(self.bpb.cluster_offset(c) + from, cs - from)?;
            }
        }
        if need > have {
            self.grow_chain(ino, need - have)?;
        } else if need < have {
            let node = self.node_mut(ino)?;
            let freed = node.chain.split_off(need);
            let last = node.chain.last().copied();
            if last.is_none() {
                node.first_cluster = 0;
            }
            self.free_clusters_of(&freed);
            if let Some(l) = last {
                self.fat[l as usize] = self.bpb.kind.eoc();
            }
        }
        self.node_mut(ino)?.size = size as u32;
        self.write_node(ino)?;
        Ok(size)
    }

    fn read_symlink(&mut self, _ino: u64) -> io::Result<String> {
        crate::fs::unsupported("FAT does not support symbolic links")
    }

    fn write_symlink(&mut self, _ino: u64, _target: &str) -> io::Result<u64> {
        crate::fs::unsupported("FAT does not support symbolic links")
    }

    fn sync(&mut self) -> io::Result<()> {
        if !self.writable {
            return Ok(());
        }
        let dirty: Vec<u64> = self
            .nodes
            .iter()
            .filter(|(_, n)| n.dirty)
            .map(|(&id, _)| id)
            .collect();
        for id in dirty {
            self.write_node(id)?;
        }
        if self.fat_dirty {
            self.encode_fat();
            for i in 0..self.bpb.num_fats {
                let off = self.bpb.fat_offset(i);
                self.image.write_at(off, &self.fat_raw)?;
            }
            self.write_fsinfo()?;
            self.fat_dirty = false;
        }
        self.image.flush()
    }
}
