//! FAT File System Creation
//!
//! Formats an image as FAT12, FAT16 or FAT32 following the layout rules of
//! the Microsoft FAT specification.
//!
//! © Stephen Marz
//! 19 December 2026
use super::{
    FSINFO_LEAD_SIG, FSINFO_STRUC_SIG, FSINFO_TRAIL_SIG,
    bpb::{FAT12_MAX_CLUSTERS, FAT16_MAX_CLUSTERS, FAT32_MAX_CLUSTERS, FatKind},
    encode_entry,
};
use crate::image::le;
use std::{
    fs::File,
    io::{self, Seek, SeekFrom, Write},
    time::{SystemTime, UNIX_EPOCH},
};

const SECTOR: u64 = 512;
const NUM_FATS: u64 = 2;
const MEDIA: u8 = 0xF8;
const FAT16_ROOT_ENTRIES: u64 = 512;
const FAT32_RESERVED: u64 = 32;
const FAT32_ROOT_CLUSTER: u32 = 2;
const FAT32_FSINFO: u64 = 1;
const FAT32_BACKUP: u64 = 6;
/// Boot code that simply halts: `hlt; jmp $-1`.
const BOOT_CODE: [u8; 3] = [0xF4, 0xEB, 0xFD];

/// The geometry chosen for a new volume.
struct Layout {
    kind: FatKind,
    sectors: u64,
    sectors_per_cluster: u64,
    reserved: u64,
    root_entries: u64,
    fat_sectors: u64,
    clusters: u64,
}

impl Layout {
    /// Compute the layout for `kind` with the given cluster size, iterating
    /// the FAT size until it is stable. Returns `None` if the resulting
    /// cluster count is not valid for `kind`.
    fn compute(kind: FatKind, sectors: u64, spc: u64) -> Option<Self> {
        let (reserved, root_entries) = match kind {
            FatKind::Fat32 => (FAT32_RESERVED, 0),
            _ => (1, FAT16_ROOT_ENTRIES),
        };
        let root_sectors = (root_entries * 32).div_ceil(SECTOR);
        let mut fat_sectors = 1u64;
        let clusters = loop {
            let meta = reserved + NUM_FATS * fat_sectors + root_sectors;
            if meta >= sectors {
                return None;
            }
            let clusters = (sectors - meta) / spc;
            let need = kind.fat_bytes(clusters + 2).div_ceil(SECTOR);
            if need <= fat_sectors {
                break clusters;
            }
            fat_sectors = need;
        };
        let ok = match kind {
            FatKind::Fat12 => (1..FAT12_MAX_CLUSTERS).contains(&clusters),
            FatKind::Fat16 => (FAT12_MAX_CLUSTERS..FAT16_MAX_CLUSTERS).contains(&clusters),
            FatKind::Fat32 => {
                (FAT16_MAX_CLUSTERS..=FAT32_MAX_CLUSTERS).contains(&clusters)
                    && fat_sectors <= u32::MAX as u64
            }
        };
        ok.then_some(Self {
            kind,
            sectors,
            sectors_per_cluster: spc,
            reserved,
            root_entries,
            fat_sectors,
            clusters,
        })
    }

    /// Choose the cluster size for `kind`. FAT12 and FAT16 use the smallest
    /// cluster that gives a valid cluster count; FAT32 starts from the size
    /// recommended by Microsoft.
    fn choose(kind: FatKind, sectors: u64) -> Option<Self> {
        let all: Vec<u64> = (0..8).map(|s| 1u64 << s).collect();
        let order: Vec<u64> = match kind {
            FatKind::Fat32 => {
                let size = sectors * SECTOR;
                let preferred: u64 = match size {
                    s if s <= 260 << 20 => 1,
                    s if s <= 8 << 30 => 8,
                    s if s <= 16 << 30 => 16,
                    s if s <= 32 << 30 => 32,
                    _ => 64,
                };
                let mut order: Vec<u64> = all
                    .iter()
                    .copied()
                    .filter(|&s| s <= preferred)
                    .rev()
                    .collect();
                order.extend(all.iter().copied().filter(|&s| s > preferred));
                order
            }
            _ => all,
        };
        order
            .into_iter()
            .find_map(|spc| Self::compute(kind, sectors, spc))
    }
}

/// Format `image` (already `size` bytes long and zero filled). `kind`
/// forces a FAT variant; `None` picks one from the size.
pub fn mkfs(image: &mut File, size: u64, kind: Option<FatKind>) -> io::Result<()> {
    let sectors = size / SECTOR;
    if sectors > u32::MAX as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{} bytes is too large for a FAT file system (2 TiB maximum)",
                size
            ),
        ));
    }
    let kind = kind.unwrap_or(if size < 16 << 20 {
        FatKind::Fat12
    } else if size < 512 << 20 {
        FatKind::Fat16
    } else {
        FatKind::Fat32
    });
    let Some(layout) = Layout::choose(kind, sectors) else {
        let (lo, hi) = match kind {
            FatKind::Fat12 => ("a few KiB", "about 255 MiB"),
            FatKind::Fat16 => ("about 2 MiB", "about 4 GiB"),
            FatKind::Fat32 => ("about 33 MiB", "2 TiB"),
        };
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{} bytes cannot hold a valid {} file system (it needs between {} and {})",
                size,
                kind.name().to_uppercase(),
                lo,
                hi
            ),
        ));
    };
    write_volume(image, &layout)
}

fn volume_serial() -> u32 {
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    ((t.as_secs() as u32) << 8) ^ (t.as_secs() >> 24) as u32 ^ t.subsec_nanos()
}

fn boot_sector(l: &Layout) -> [u8; SECTOR as usize] {
    let mut b = [0u8; SECTOR as usize];
    let fat32 = l.kind == FatKind::Fat32;
    b[0..3].copy_from_slice(if fat32 {
        &[0xEB, 0x58, 0x90]
    } else {
        &[0xEB, 0x3C, 0x90]
    });
    b[3..11].copy_from_slice(b"MSWIN4.1");
    le::put_u16(&mut b, 11, SECTOR as u16);
    b[13] = l.sectors_per_cluster as u8;
    le::put_u16(&mut b, 14, l.reserved as u16);
    b[16] = NUM_FATS as u8;
    le::put_u16(&mut b, 17, l.root_entries as u16);
    if !fat32 && l.sectors < 0x10000 {
        le::put_u16(&mut b, 19, l.sectors as u16);
    } else {
        le::put_u32(&mut b, 32, l.sectors as u32);
    }
    b[21] = MEDIA;
    if !fat32 {
        le::put_u16(&mut b, 22, l.fat_sectors as u16);
    }
    le::put_u16(&mut b, 24, 32); // sectors per track
    le::put_u16(&mut b, 26, 64); // heads
    let serial = volume_serial();
    let ext = if fat32 {
        le::put_u32(&mut b, 36, l.fat_sectors as u32);
        le::put_u16(&mut b, 40, 0); // flags: mirror all FATs
        le::put_u16(&mut b, 42, 0); // version 0.0
        le::put_u32(&mut b, 44, FAT32_ROOT_CLUSTER);
        le::put_u16(&mut b, 48, FAT32_FSINFO as u16);
        le::put_u16(&mut b, 50, FAT32_BACKUP as u16);
        64
    } else {
        36
    };
    b[ext] = 0x80; // drive number
    b[ext + 2] = 0x29; // extended boot signature
    le::put_u32(&mut b, ext + 3, serial);
    b[ext + 7..ext + 18].copy_from_slice(b"NO NAME    ");
    b[ext + 18..ext + 26].copy_from_slice(match l.kind {
        FatKind::Fat12 => b"FAT12   ",
        FatKind::Fat16 => b"FAT16   ",
        FatKind::Fat32 => b"FAT32   ",
    });
    b[ext + 26..ext + 26 + BOOT_CODE.len()].copy_from_slice(&BOOT_CODE);
    b[510] = 0x55;
    b[511] = 0xAA;
    b
}

fn fsinfo_sector(l: &Layout) -> [u8; SECTOR as usize] {
    let mut s = [0u8; SECTOR as usize];
    le::put_u32(&mut s, 0, FSINFO_LEAD_SIG);
    le::put_u32(&mut s, 484, FSINFO_STRUC_SIG);
    // The root directory occupies one cluster.
    le::put_u32(&mut s, 488, (l.clusters - 1) as u32);
    le::put_u32(&mut s, 492, FAT32_ROOT_CLUSTER + 1);
    le::put_u32(&mut s, 508, FSINFO_TRAIL_SIG);
    s
}

fn write_at(image: &mut File, offset: u64, data: &[u8]) -> io::Result<()> {
    image.seek(SeekFrom::Start(offset))?;
    image.write_all(data)
}

fn write_zeros(image: &mut File, offset: u64, len: u64) -> io::Result<()> {
    let zeros = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    image.seek(SeekFrom::Start(offset))?;
    while done < len {
        let n = u64::min(zeros.len() as u64, len - done) as usize;
        image.write_all(&zeros[..n])?;
        done += n as u64;
    }
    Ok(())
}

fn write_volume(image: &mut File, l: &Layout) -> io::Result<()> {
    let boot = boot_sector(l);
    write_at(image, 0, &boot)?;
    if l.kind == FatKind::Fat32 {
        let fsinfo = fsinfo_sector(l);
        write_at(image, FAT32_FSINFO * SECTOR, &fsinfo)?;
        write_at(image, FAT32_BACKUP * SECTOR, &boot)?;
        write_at(image, (FAT32_BACKUP + FAT32_FSINFO) * SECTOR, &fsinfo)?;
    }

    let mut fat = vec![0u8; (l.fat_sectors * SECTOR) as usize];
    encode_entry(
        l.kind,
        &mut fat,
        0,
        (0x0FFF_FF00 | MEDIA as u32) & l.kind.eoc(),
    );
    encode_entry(l.kind, &mut fat, 1, l.kind.eoc());
    if l.kind == FatKind::Fat32 {
        encode_entry(l.kind, &mut fat, FAT32_ROOT_CLUSTER as usize, l.kind.eoc());
    }
    for i in 0..NUM_FATS {
        write_at(image, (l.reserved + i * l.fat_sectors) * SECTOR, &fat)?;
    }

    let root = (l.reserved + NUM_FATS * l.fat_sectors) * SECTOR;
    let root_len = if l.kind == FatKind::Fat32 {
        l.sectors_per_cluster * SECTOR
    } else {
        (l.root_entries * 32).div_ceil(SECTOR) * SECTOR
    };
    write_zeros(image, root, root_len)?;
    image.flush()?;
    image.sync_data()
}
