//! Ext4 Checksums
//!
//! CRC32c (Castagnoli) as used by `metadata_csum` and CRC16 as used by
//! `gdt_csum`. Both are computed the way e2fsprogs does it: the caller
//! passes the seed and no final inversion is applied.
//!
//! © Stephen Marz
//! 19 December 2026

/// Reflected CRC32c polynomial.
const CRC32C_POLY: u32 = 0x82F6_3B78;
/// Reflected CRC16 (ANSI) polynomial.
const CRC16_POLY: u16 = 0xA001;

const fn make_crc32c_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut j = 0;
        while j < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ CRC32C_POLY
            } else {
                crc >> 1
            };
            j += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const fn make_crc16_table() -> [u16; 256] {
    let mut table = [0u16; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u16;
        let mut j = 0;
        while j < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ CRC16_POLY
            } else {
                crc >> 1
            };
            j += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

static CRC32C_TABLE: [u32; 256] = make_crc32c_table();
static CRC16_TABLE: [u16; 256] = make_crc16_table();

/// Continue a CRC32c computation (ext4 style: no pre/post inversion).
pub fn crc32c(seed: u32, data: &[u8]) -> u32 {
    let mut crc = seed;
    for &b in data {
        crc = CRC32C_TABLE[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

/// Continue a CRC16 computation (e2fsprogs `ext2fs_crc16`).
pub fn crc16(seed: u16, data: &[u8]) -> u16 {
    let mut crc = seed;
    for &b in data {
        crc = (crc >> 8) ^ CRC16_TABLE[((crc ^ b as u16) & 0xFF) as usize];
    }
    crc
}
