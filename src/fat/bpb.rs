//! FAT BIOS Parameter Block
//!
//! Parsing and validation of the boot sector shared by FAT12, FAT16 and
//! FAT32, plus the geometry derived from it.
//!
//! © Stephen Marz
//! 19 December 2026
use crate::image::le;
use std::io;

/// Clusters below this count make a FAT12 volume.
pub const FAT12_MAX_CLUSTERS: u64 = 4085;
/// Clusters below this count (and at least [`FAT12_MAX_CLUSTERS`]) make a
/// FAT16 volume. Anything larger is FAT32.
pub const FAT16_MAX_CLUSTERS: u64 = 65525;
/// The largest cluster count a FAT32 volume may have.
pub const FAT32_MAX_CLUSTERS: u64 = 0x0FFF_FFF5;

/// The three FAT variants, which differ in the width of a FAT entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FatKind {
    Fat12,
    Fat16,
    Fat32,
}

impl FatKind {
    /// Pick the variant from the number of data clusters, as the Microsoft
    /// specification mandates.
    pub fn from_clusters(clusters: u64) -> Self {
        if clusters < FAT12_MAX_CLUSTERS {
            FatKind::Fat12
        } else if clusters < FAT16_MAX_CLUSTERS {
            FatKind::Fat16
        } else {
            FatKind::Fat32
        }
    }

    /// The name reported by `FileSystem::name`.
    pub fn name(&self) -> &'static str {
        match self {
            FatKind::Fat12 => "fat12",
            FatKind::Fat16 => "fat16",
            FatKind::Fat32 => "fat32",
        }
    }

    /// Any entry at or above this value marks the end of a cluster chain.
    pub fn eoc_min(&self) -> u32 {
        match self {
            FatKind::Fat12 => 0xFF8,
            FatKind::Fat16 => 0xFFF8,
            FatKind::Fat32 => 0x0FFF_FFF8,
        }
    }

    /// The end-of-chain value written by this driver.
    pub fn eoc(&self) -> u32 {
        match self {
            FatKind::Fat12 => 0xFFF,
            FatKind::Fat16 => 0xFFFF,
            FatKind::Fat32 => 0x0FFF_FFFF,
        }
    }

    /// The value marking a bad cluster.
    pub fn bad(&self) -> u32 {
        match self {
            FatKind::Fat12 => 0xFF7,
            FatKind::Fat16 => 0xFFF7,
            FatKind::Fat32 => 0x0FFF_FFF7,
        }
    }

    /// Number of bytes needed to store `entries` FAT entries.
    pub fn fat_bytes(&self, entries: u64) -> u64 {
        match self {
            FatKind::Fat12 => (entries * 3).div_ceil(2),
            FatKind::Fat16 => entries * 2,
            FatKind::Fat32 => entries * 4,
        }
    }
}

/// The parsed and validated boot sector of a FAT volume.
#[derive(Debug, Clone)]
pub struct Bpb {
    pub bytes_per_sector: u64,
    pub sectors_per_cluster: u64,
    pub reserved_sectors: u64,
    pub num_fats: u64,
    pub root_entries: u64,
    pub total_sectors: u64,
    /// Size of one FAT in sectors.
    pub fat_sectors: u64,
    /// First cluster of the root directory (FAT32 only).
    pub root_cluster: u32,
    /// Sector of the FSInfo structure (FAT32 only, 0 if absent).
    pub fsinfo_sector: u64,
    /// Sector of the backup boot sector (FAT32 only, 0 if absent).
    pub backup_boot_sector: u64,
    /// Number of data clusters (valid cluster numbers are 2..clusters+2).
    pub clusters: u64,
    pub kind: FatKind,
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("FAT: {}", msg))
}

impl Bpb {
    /// Parse a boot sector. `sector` must hold at least 512 bytes. Returns
    /// an error of kind `InvalidData` if this is not a sane FAT boot sector.
    pub fn parse(sector: &[u8]) -> io::Result<Self> {
        if sector.len() < 512 {
            return Err(invalid("boot sector is too short"));
        }
        if sector[510] != 0x55 || sector[511] != 0xAA {
            return Err(invalid("missing boot sector signature 0x55AA"));
        }
        let oem = &sector[3..11];
        if oem == b"EXFAT   " || oem == b"NTFS    " {
            return Err(invalid("this is an exFAT or NTFS volume, not FAT"));
        }
        let bytes_per_sector = le::u16_at(sector, 11) as u64;
        if !matches!(bytes_per_sector, 512 | 1024 | 2048 | 4096) {
            return Err(invalid("invalid bytes per sector"));
        }
        let sectors_per_cluster = sector[13] as u64;
        if sectors_per_cluster == 0 || !sectors_per_cluster.is_power_of_two() {
            return Err(invalid("invalid sectors per cluster"));
        }
        let reserved_sectors = le::u16_at(sector, 14) as u64;
        if reserved_sectors == 0 {
            return Err(invalid("no reserved sectors"));
        }
        let num_fats = sector[16] as u64;
        if num_fats == 0 {
            return Err(invalid("no FATs"));
        }
        let root_entries = le::u16_at(sector, 17) as u64;
        let total16 = le::u16_at(sector, 19) as u64;
        let total32 = le::u32_at(sector, 32) as u64;
        let total_sectors = if total16 != 0 { total16 } else { total32 };
        if total_sectors == 0 {
            return Err(invalid("total sector count is zero"));
        }
        let fat16_sectors = le::u16_at(sector, 22) as u64;
        let fat_sectors = if fat16_sectors != 0 {
            fat16_sectors
        } else {
            le::u32_at(sector, 36) as u64
        };
        if fat_sectors == 0 {
            return Err(invalid("FAT size is zero"));
        }
        let root_dir_sectors = (root_entries * 32).div_ceil(bytes_per_sector);
        let meta = reserved_sectors + num_fats * fat_sectors + root_dir_sectors;
        if meta >= total_sectors {
            return Err(invalid("metadata is larger than the volume"));
        }
        let clusters = (total_sectors - meta) / sectors_per_cluster;
        if clusters == 0 {
            return Err(invalid("no data clusters"));
        }
        let kind = FatKind::from_clusters(clusters);
        let (root_cluster, fsinfo_sector, backup_boot_sector) = if kind == FatKind::Fat32 {
            if root_entries != 0 || fat16_sectors != 0 {
                return Err(invalid("FAT32 volume with a FAT12/16 style BPB"));
            }
            let rc = le::u32_at(sector, 44);
            if rc < 2 || rc as u64 >= clusters + 2 {
                return Err(invalid("invalid root directory cluster"));
            }
            let fsinfo = le::u16_at(sector, 48) as u64;
            let backup = le::u16_at(sector, 50) as u64;
            let fsinfo = if fsinfo == 0 || fsinfo == 0xFFFF || fsinfo >= reserved_sectors {
                0
            } else {
                fsinfo
            };
            let backup = if backup == 0 || backup == 0xFFFF || backup >= reserved_sectors {
                0
            } else {
                backup
            };
            (rc, fsinfo, backup)
        } else {
            if root_entries == 0 {
                return Err(invalid("FAT12/16 volume without root directory entries"));
            }
            (0, 0, 0)
        };
        // The FAT must be able to describe every cluster.
        if kind.fat_bytes(clusters + 2) > fat_sectors * bytes_per_sector {
            return Err(invalid("FAT is too small for the number of clusters"));
        }
        Ok(Self {
            bytes_per_sector,
            sectors_per_cluster,
            reserved_sectors,
            num_fats,
            root_entries,
            total_sectors,
            fat_sectors,
            root_cluster,
            fsinfo_sector,
            backup_boot_sector,
            clusters,
            kind,
        })
    }

    /// Size of a cluster in bytes.
    pub fn cluster_size(&self) -> u64 {
        self.bytes_per_sector * self.sectors_per_cluster
    }

    /// Byte offset of FAT number `n` (0-based).
    pub fn fat_offset(&self, n: u64) -> u64 {
        (self.reserved_sectors + n * self.fat_sectors) * self.bytes_per_sector
    }

    /// Byte offset of the fixed FAT12/16 root directory.
    pub fn root_dir_offset(&self) -> u64 {
        self.fat_offset(self.num_fats)
    }

    /// Size in bytes of the fixed FAT12/16 root directory (0 for FAT32).
    pub fn root_dir_bytes(&self) -> u64 {
        (self.root_entries * 32).div_ceil(self.bytes_per_sector) * self.bytes_per_sector
    }

    /// Byte offset of the data region (cluster 2).
    pub fn data_offset(&self) -> u64 {
        self.root_dir_offset() + self.root_dir_bytes()
    }

    /// Byte offset of cluster `c` (which must be >= 2).
    pub fn cluster_offset(&self, c: u32) -> u64 {
        self.data_offset() + (c as u64 - 2) * self.cluster_size()
    }

    /// Whether `c` is a cluster number inside the data region.
    pub fn valid_cluster(&self, c: u32) -> bool {
        c >= 2 && (c as u64) < self.clusters + 2
    }
}
