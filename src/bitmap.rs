//! Bitmap Data Structure
//!
//! Most file systems have bitmaps to keep track of taken/freed
//! and blocks, so have one we can use to quickly find, set, and clear
//! these bitmaps.
//!
//! Only bits `0..max` are meaningful; any extra bits in the final byte(s)
//! of `map` are ignored by every operation.
//!
//! © Stephen Marz
//! 8 June 2026
use std::io;

#[derive(Default)]
pub struct Bitmap {
    pub map: Vec<u8>,
    pub max: usize,
}

impl Bitmap {
    /// Take ownership of `map`, which tracks `max` bits. The number of bits
    /// is clamped to what `map` can hold.
    pub fn take(map: Vec<u8>, max: usize) -> Self {
        let max = usize::min(max, map.len() * 8);
        Self { map, max }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_index_ok(&self, index: usize) -> bool {
        index < self.max
    }

    fn bit(&self, index: usize) -> bool {
        (self.map[index / 8] & (1 << (index % 8))) != 0
    }

    fn out_of_bounds(index: usize) -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("bitmap index {} out of bounds", index),
        )
    }

    /// The index of the first clear bit, if any.
    pub fn next(&self) -> Option<usize> {
        for (i, &byte) in self.map.iter().enumerate() {
            if byte == 0xFF {
                continue;
            }
            for j in 0..8 {
                let index = i * 8 + j;
                if index >= self.max {
                    return None;
                }
                if byte & (1 << j) == 0 {
                    return Some(index);
                }
            }
        }
        None
    }

    pub fn take_next(&mut self) -> Option<usize> {
        let index = self.next()?;
        self.set(index).ok()?;
        Some(index)
    }

    pub fn is_set(&self, index: usize) -> io::Result<bool> {
        if !self.is_index_ok(index) {
            return Err(Self::out_of_bounds(index));
        }
        Ok(self.bit(index))
    }

    pub fn set(&mut self, index: usize) -> io::Result<()> {
        if !self.is_index_ok(index) {
            return Err(Self::out_of_bounds(index));
        }
        self.map[index / 8] |= 1 << (index % 8);
        Ok(())
    }

    pub fn clear(&mut self, index: usize) -> io::Result<()> {
        if !self.is_index_ok(index) {
            return Err(Self::out_of_bounds(index));
        }
        self.map[index / 8] &= !(1 << (index % 8));
        Ok(())
    }

    pub fn count_taken(&self) -> usize {
        let full_bytes = self.max / 8;
        let mut ret: usize = self.map[..full_bytes]
            .iter()
            .map(|b| b.count_ones() as usize)
            .sum();
        for index in full_bytes * 8..self.max {
            if self.bit(index) {
                ret += 1;
            }
        }
        ret
    }

    pub fn count_free(&self) -> usize {
        self.max - self.count_taken()
    }

    pub fn get_map(&self) -> &[u8] {
        &self.map
    }
}
