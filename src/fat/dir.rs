//! FAT Directory Entries
//!
//! Decoding and encoding of 32-byte directory slots: 8.3 short entries,
//! VFAT long file name (LFN) entries, short alias generation and name
//! validation.
//!
//! © Stephen Marz
//! 19 December 2026
use std::{collections::HashSet, io};

/// Size of one directory slot in bytes.
pub const SLOT: usize = 32;

pub const ATTR_READ_ONLY: u8 = 0x01;
pub const ATTR_HIDDEN: u8 = 0x02;
pub const ATTR_SYSTEM: u8 = 0x04;
pub const ATTR_VOLUME_ID: u8 = 0x08;
pub const ATTR_DIRECTORY: u8 = 0x10;
pub const ATTR_ARCHIVE: u8 = 0x20;
/// The attribute combination that marks an LFN slot.
pub const ATTR_LONG_NAME: u8 = ATTR_READ_ONLY | ATTR_HIDDEN | ATTR_SYSTEM | ATTR_VOLUME_ID;

/// First byte of a deleted slot.
pub const DELETED: u8 = 0xE5;
/// NT reserved byte flag: the base name is stored lower case.
pub const NT_LOWER_BASE: u8 = 0x08;
/// NT reserved byte flag: the extension is stored lower case.
pub const NT_LOWER_EXT: u8 = 0x10;

/// Longest permitted long file name, in UTF-16 code units.
pub const MAX_NAME_UNITS: usize = 255;
/// Characters stored in one LFN slot.
const LFN_CHARS: usize = 13;
/// Byte offsets of the 13 UTF-16 characters inside an LFN slot.
const LFN_OFFSETS: [usize; LFN_CHARS] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];

/// Code page 437, upper half, used to display non-ASCII short names.
const CP437_HIGH: [char; 128] = [
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å', 'É', 'æ', 'Æ',
    'ô', 'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', '¢', '£', '¥', '₧', 'ƒ', 'á', 'í', 'ó', 'ú', 'ñ', 'Ñ',
    'ª', 'º', '¿', '⌐', '¬', '½', '¼', '¡', '«', '»', '░', '▒', '▓', '│', '┤', '╡', '╢', '╖', '╕',
    '╣', '║', '╗', '╝', '╜', '╛', '┐', '└', '┴', '┬', '├', '─', '┼', '╞', '╟', '╚', '╔', '╩', '╦',
    '╠', '═', '╬', '╧', '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘', '┌', '█', '▄', '▌', '▐',
    '▀', 'α', 'ß', 'Γ', 'π', 'Σ', 'σ', 'µ', 'τ', 'Φ', 'Θ', 'Ω', 'δ', '∞', 'φ', 'ε', '∩', '≡', '±',
    '≥', '≤', '⌠', '⌡', '÷', '≈', '°', '∙', '·', '√', 'ⁿ', '²', '■', '\u{a0}',
];

/// One live entry of a directory, as found by [`parse`].
#[derive(Debug, Clone)]
pub struct RawEntry {
    /// The long name if a valid LFN precedes the short entry, otherwise the
    /// displayed short name.
    pub name: String,
    /// Slot index of the first LFN slot (equal to `short_slot` if none).
    pub first_slot: usize,
    /// Slot index of the 8.3 short entry.
    pub short_slot: usize,
    /// The raw short entry.
    pub data: [u8; SLOT],
}

impl RawEntry {
    /// The 11-byte short name field.
    pub fn short_name(&self) -> [u8; 11] {
        short_name_of(&self.data)
    }
}

/// The 11-byte name field of a short entry.
pub fn short_name_of(e: &[u8; SLOT]) -> [u8; 11] {
    let mut n = [0u8; 11];
    n.copy_from_slice(&e[0..11]);
    n
}

/// Whether a slot is an LFN slot.
pub fn is_lfn(e: &[u8]) -> bool {
    e[11] & 0x3F == ATTR_LONG_NAME
}

/// The checksum of a short name stored in every LFN slot.
pub fn lfn_checksum(short: &[u8; 11]) -> u8 {
    short.iter().fold(0u8, |sum, &b| {
        ((sum & 1) << 7).wrapping_add(sum >> 1).wrapping_add(b)
    })
}

fn oem_char(b: u8) -> char {
    if b < 0x80 {
        b as char
    } else {
        CP437_HIGH[(b - 0x80) as usize]
    }
}

/// Render a short entry name the way it should be displayed, honoring the
/// NT lower case flags.
pub fn display_short(short: &[u8; 11], nt: u8) -> String {
    let mut base: Vec<u8> = short[0..8].to_vec();
    if base[0] == 0x05 {
        base[0] = DELETED;
    }
    while base.last() == Some(&b' ') {
        base.pop();
    }
    let mut ext: Vec<u8> = short[8..11].to_vec();
    while ext.last() == Some(&b' ') {
        ext.pop();
    }
    let conv = |bytes: &[u8], lower: bool| -> String {
        bytes
            .iter()
            .map(|&b| {
                let c = oem_char(b);
                if lower { c.to_ascii_lowercase() } else { c }
            })
            .collect()
    };
    let mut s = conv(&base, nt & NT_LOWER_BASE != 0);
    if !ext.is_empty() {
        s.push('.');
        s.push_str(&conv(&ext, nt & NT_LOWER_EXT != 0));
    }
    s
}

/// Decode every live entry of a directory whose raw contents are `buf`.
/// `.` and `..`, volume labels, deleted slots and orphaned LFN slots are
/// skipped; parsing stops at the end-of-directory marker.
pub fn parse(buf: &[u8]) -> Vec<RawEntry> {
    let mut out = Vec::new();
    // LFN accumulator.
    let mut units: Vec<u16> = Vec::new();
    let mut active = false;
    let mut expect = 0u8;
    let mut chk = 0u8;
    let mut start = 0usize;

    for (i, e) in buf.as_chunks::<SLOT>().0.iter().enumerate() {
        if e[0] == 0 {
            break;
        }
        if e[0] == DELETED {
            active = false;
            continue;
        }
        if is_lfn(e) {
            let ord = e[0];
            let seq = ord & 0x1F;
            if ord & 0x40 != 0 {
                if seq == 0 || seq as usize > MAX_NAME_UNITS.div_ceil(LFN_CHARS) {
                    active = false;
                    continue;
                }
                active = true;
                expect = seq;
                chk = e[13];
                start = i;
                units = vec![0xFFFF; seq as usize * LFN_CHARS];
            } else if active && seq != 0 && seq + 1 == expect && e[13] == chk && ord & 0xA0 == 0 {
                expect = seq;
            } else {
                active = false;
                continue;
            }
            let base = (seq as usize - 1) * LFN_CHARS;
            for (k, &off) in LFN_OFFSETS.iter().enumerate() {
                units[base + k] = u16::from_le_bytes([e[off], e[off + 1]]);
            }
            continue;
        }
        let mut data = [0u8; SLOT];
        data.copy_from_slice(e);
        if data[11] & ATTR_VOLUME_ID != 0 || data[0] == b'.' {
            active = false;
            continue;
        }
        let short = short_name_of(&data);
        let mut name = None;
        if active && expect == 1 && lfn_checksum(&short) == chk {
            let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
            let mut slice = &units[..end];
            // Unterminated names that fill the last slot are padded with
            // 0xFFFF by some implementations; trim them.
            while slice.last() == Some(&0xFFFF) {
                slice = &slice[..slice.len() - 1];
            }
            if !slice.is_empty() {
                name = Some(String::from_utf16_lossy(slice));
            }
        }
        let first_slot = if name.is_some() { start } else { i };
        let name = name.unwrap_or_else(|| display_short(&short, data[12]));
        active = false;
        out.push(RawEntry {
            name,
            first_slot,
            short_slot: i,
            data,
        });
    }
    out
}

/// Compare two names the way FAT does (case-insensitively).
pub fn names_equal(a: &str, b: &str) -> bool {
    a == b || a.to_uppercase() == b.to_uppercase()
}

/// Validate a long file name and return its UTF-16 encoding.
pub fn validate_name(name: &str) -> io::Result<Vec<u16>> {
    let bad = |msg: String| Err(io::Error::new(io::ErrorKind::InvalidInput, msg));
    if name.is_empty() || name == "." || name == ".." {
        return bad(format!("{}: invalid file name", name));
    }
    if let Some(c) = name
        .chars()
        .find(|&c| (c as u32) < 0x20 || c == '\u{7F}' || "\"*/:<>?\\|".contains(c))
    {
        return bad(format!(
            "{}: the character {:?} is not allowed in FAT file names",
            name, c
        ));
    }
    if name.ends_with(' ') || name.ends_with('.') {
        return bad(format!(
            "{}: FAT file names cannot end with a space or a period",
            name
        ));
    }
    let units: Vec<u16> = name.encode_utf16().collect();
    if units.len() > MAX_NAME_UNITS {
        return bad(format!(
            "{}: file name is longer than {} characters",
            name, MAX_NAME_UNITS
        ));
    }
    Ok(units)
}

/// Whether `c` may appear in a short name (after upper casing).
fn short_char_ok(c: char) -> bool {
    c.is_ascii_uppercase() || c.is_ascii_digit() || "!#$%&'()-@^_`{}~".contains(c)
}

/// If `name` can be stored as a short entry alone, return the 11-byte name
/// and the NT case flags. This requires a valid 8.3 name whose base and
/// extension are each uniformly upper or lower case.
pub fn short_only(name: &str) -> Option<([u8; 11], u8)> {
    if !name.is_ascii() {
        return None;
    }
    let (base, ext) = match name.rfind('.') {
        Some(p) => (&name[..p], &name[p + 1..]),
        None => (name, ""),
    };
    if base.is_empty() || base.len() > 8 || ext.len() > 3 || (name.contains('.') && ext.is_empty())
    {
        return None;
    }
    let mut flags = 0u8;
    for (part, flag) in [(base, NT_LOWER_BASE), (ext, NT_LOWER_EXT)] {
        let has_upper = part.chars().any(|c| c.is_ascii_uppercase());
        let has_lower = part.chars().any(|c| c.is_ascii_lowercase());
        if has_upper && has_lower {
            return None;
        }
        if has_lower {
            flags |= flag;
        }
        if !part.chars().all(|c| short_char_ok(c.to_ascii_uppercase())) {
            return None;
        }
    }
    let mut short = [b' '; 11];
    for (i, b) in base.bytes().enumerate() {
        short[i] = b.to_ascii_uppercase();
    }
    for (i, b) in ext.bytes().enumerate() {
        short[8 + i] = b.to_ascii_uppercase();
    }
    Some((short, flags))
}

/// Generate a unique short alias for a long name, Windows style: the upper
/// cased basis name (spaces and leading periods removed, invalid characters
/// replaced by `_`), followed by a numeric tail `~N` when the basis is lossy
/// or already taken.
pub fn generate_short(name: &str, existing: &HashSet<[u8; 11]>) -> io::Result<[u8; 11]> {
    let trimmed = name.trim_start_matches('.');
    let mut lossy = trimmed.len() != name.len();
    let mut convert = |s: &str, max: usize, out: &mut Vec<u8>| {
        for c in s.chars() {
            if c == ' ' || c == '.' {
                lossy = true;
                continue;
            }
            if out.len() == max {
                lossy = true;
                break;
            }
            let mut up = c.to_uppercase();
            let u = match (up.next(), up.next()) {
                (Some(u), None) => u,
                _ => '_',
            };
            if short_char_ok(u) {
                out.push(u as u8);
            } else {
                lossy = true;
                out.push(b'_');
            }
        }
    };
    let (base_s, ext_s) = match trimmed.rfind('.') {
        Some(p) => (&trimmed[..p], &trimmed[p + 1..]),
        None => (trimmed, ""),
    };
    let mut base = Vec::new();
    let mut ext = Vec::new();
    convert(base_s, 8, &mut base);
    convert(ext_s, 3, &mut ext);
    if base.is_empty() {
        base.push(b'_');
        lossy = true;
    }
    let make = |base: &[u8], tail: &[u8]| {
        let mut short = [b' '; 11];
        let keep = usize::min(base.len(), 8 - tail.len());
        short[..keep].copy_from_slice(&base[..keep]);
        short[keep..keep + tail.len()].copy_from_slice(tail);
        short[8..8 + ext.len()].copy_from_slice(&ext);
        short
    };
    if !lossy {
        let short = make(&base, b"");
        if !existing.contains(&short) {
            return Ok(short);
        }
    }
    for n in 1u32..1_000_000 {
        let tail = format!("~{}", n);
        let short = make(&base, tail.as_bytes());
        if !existing.contains(&short) {
            return Ok(short);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::StorageFull,
        format!("{}: could not generate a unique short name", name),
    ))
}

/// Build the LFN slots for `units` (already validated), in on-disk order:
/// the slot with the highest ordinal comes first.
pub fn build_lfn(units: &[u16], checksum: u8) -> Vec<[u8; SLOT]> {
    let count = units.len().div_ceil(LFN_CHARS);
    let mut slots = Vec::with_capacity(count);
    for seq in (1..=count).rev() {
        let mut e = [0u8; SLOT];
        e[0] = seq as u8 | if seq == count { 0x40 } else { 0 };
        e[11] = ATTR_LONG_NAME;
        e[12] = 0;
        e[13] = checksum;
        for (k, &off) in LFN_OFFSETS.iter().enumerate() {
            let idx = (seq - 1) * LFN_CHARS + k;
            let u = match idx.cmp(&units.len()) {
                std::cmp::Ordering::Less => units[idx],
                std::cmp::Ordering::Equal => 0x0000,
                std::cmp::Ordering::Greater => 0xFFFF,
            };
            e[off..off + 2].copy_from_slice(&u.to_le_bytes());
        }
        slots.push(e);
    }
    slots
}

/// Build the complete slot set (LFN slots followed by the short entry) for
/// `name`. `template` provides every short entry field except the name and
/// the NT case flags. `existing` holds the short names already used in the
/// target directory.
pub fn build_entry_set(
    name: &str,
    template: &[u8; SLOT],
    existing: &HashSet<[u8; 11]>,
) -> io::Result<Vec<[u8; SLOT]>> {
    let units = validate_name(name)?;
    let mut short_entry = *template;
    if let Some((short, flags)) = short_only(name)
        && !existing.contains(&short) {
            short_entry[0..11].copy_from_slice(&short);
            short_entry[12] = flags;
            return Ok(vec![short_entry]);
        }
    let short = generate_short(name, existing)?;
    short_entry[0..11].copy_from_slice(&short);
    short_entry[12] = 0;
    let mut slots = build_lfn(&units, lfn_checksum(&short));
    slots.push(short_entry);
    Ok(slots)
}
