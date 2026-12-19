//! Buffered Image Access
//!
//! [`Image`] wraps the file holding a file system image and gives drivers
//! byte-addressed reads and writes. Writes are kept in an in-memory overlay
//! and only reach the file on [`Image::flush`], which is what lets fstool
//! defer every change until the user saves. Reads see the overlay first.
//!
//! © Stephen Marz
//! 8 June 2026
use std::{
    collections::{BTreeMap, HashMap},
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
};

/// Granularity of the overlay and of the read cache.
const CHUNK: u64 = 4096;
/// Maximum number of clean chunks cached before the read cache is dropped.
const MAX_CLEAN_CHUNKS: usize = 8192;

pub struct Image {
    file: File,
    len: u64,
    dirty: BTreeMap<u64, Box<[u8]>>,
    clean: HashMap<u64, Box<[u8]>>,
}

impl Image {
    pub fn new(mut file: File) -> io::Result<Self> {
        let len = file.seek(SeekFrom::End(0))?;
        Ok(Self {
            file,
            len,
            dirty: BTreeMap::new(),
            clean: HashMap::new(),
        })
    }

    /// Size of the image in bytes.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether there are writes that have not been flushed.
    pub fn is_dirty(&self) -> bool {
        !self.dirty.is_empty()
    }

    /// Direct access to the underlying file. Bypasses the overlay; only use
    /// this when there are no pending writes.
    pub fn file_mut(&mut self) -> &mut File {
        &mut self.file
    }

    fn check_range(&self, offset: u64, len: usize) -> io::Result<()> {
        match offset.checked_add(len as u64) {
            Some(end) if end <= self.len => Ok(()),
            _ => {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!(
                        "access of {} bytes at offset {} is beyond the end of the image ({} bytes)",
                        len, offset, self.len
                    ),
                ))
            }
        }
    }

    /// Read a whole chunk from the file (the last chunk may be short and is
    /// zero padded).
    fn load_chunk(&mut self, idx: u64) -> io::Result<Box<[u8]>> {
        let mut buf = vec![0u8; CHUNK as usize].into_boxed_slice();
        let start = idx * CHUNK;
        let n = u64::min(CHUNK, self.len - start) as usize;
        self.file.seek(SeekFrom::Start(start))?;
        self.file.read_exact(&mut buf[..n])?;
        Ok(buf)
    }

    /// Read `buf.len()` bytes at `offset`.
    pub fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.check_range(offset, buf.len())?;
        let mut done = 0usize;
        while done < buf.len() {
            let pos = offset + done as u64;
            let idx = pos / CHUNK;
            let within = (pos % CHUNK) as usize;
            let n = usize::min(CHUNK as usize - within, buf.len() - done);
            if let Some(chunk) = self.dirty.get(&idx).or_else(|| self.clean.get(&idx)) {
                buf[done..done + n].copy_from_slice(&chunk[within..within + n]);
            }
            else {
                let chunk = self.load_chunk(idx)?;
                buf[done..done + n].copy_from_slice(&chunk[within..within + n]);
                if self.clean.len() >= MAX_CLEAN_CHUNKS {
                    self.clean.clear();
                }
                self.clean.insert(idx, chunk);
            }
            done += n;
        }
        Ok(())
    }

    /// Convenience wrapper that allocates the buffer.
    pub fn read_vec(&mut self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut v = vec![0u8; len];
        self.read_at(offset, &mut v)?;
        Ok(v)
    }

    /// Write `data` at `offset` into the overlay.
    pub fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.check_range(offset, data.len())?;
        let mut done = 0usize;
        while done < data.len() {
            let pos = offset + done as u64;
            let idx = pos / CHUNK;
            let within = (pos % CHUNK) as usize;
            let n = usize::min(CHUNK as usize - within, data.len() - done);
            if !self.dirty.contains_key(&idx) {
                let chunk = match self.clean.remove(&idx) {
                    Some(c) => c,
                    None if n == CHUNK as usize => vec![0u8; CHUNK as usize].into_boxed_slice(),
                    None => self.load_chunk(idx)?,
                };
                self.dirty.insert(idx, chunk);
            }
            let chunk = self.dirty.get_mut(&idx).unwrap();
            chunk[within..within + n].copy_from_slice(&data[done..done + n]);
            done += n;
        }
        Ok(())
    }

    /// Fill `len` bytes at `offset` with zeros.
    pub fn zero(&mut self, offset: u64, len: u64) -> io::Result<()> {
        let zeros = [0u8; CHUNK as usize];
        let mut done = 0u64;
        while done < len {
            let n = u64::min(CHUNK, len - done);
            self.write_at(offset + done, &zeros[..n as usize])?;
            done += n;
        }
        Ok(())
    }

    /// Write every pending change to the file.
    pub fn flush(&mut self) -> io::Result<()> {
        let dirty = std::mem::take(&mut self.dirty);
        for (idx, chunk) in dirty {
            let start = idx * CHUNK;
            let n = u64::min(CHUNK, self.len - start) as usize;
            self.file.seek(SeekFrom::Start(start))?;
            self.file.write_all(&chunk[..n])?;
            self.clean.insert(idx, chunk);
        }
        self.file.flush()?;
        self.file.sync_data()
    }

    /// Forget every pending change.
    pub fn discard(&mut self) {
        self.dirty.clear();
    }
}

/// Little-endian field helpers for drivers that keep on-disk structures as
/// raw byte buffers.
pub mod le {
    #[inline]
    pub fn u16_at(b: &[u8], off: usize) -> u16 {
        u16::from_le_bytes([b[off], b[off + 1]])
    }
    #[inline]
    pub fn u32_at(b: &[u8], off: usize) -> u32 {
        u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
    }
    #[inline]
    pub fn u64_at(b: &[u8], off: usize) -> u64 {
        u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
    }
    #[inline]
    pub fn put_u16(b: &mut [u8], off: usize, v: u16) {
        b[off..off + 2].copy_from_slice(&v.to_le_bytes());
    }
    #[inline]
    pub fn put_u32(b: &mut [u8], off: usize, v: u32) {
        b[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
    #[inline]
    pub fn put_u64(b: &mut [u8], off: usize, v: u64) {
        b[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }
}
