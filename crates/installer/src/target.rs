//! The thing being written to: a drive or an image file.
//!
//! Windows only accepts whole, aligned sectors on a raw drive, and the
//! filesystem writers make lots of small writes, so everything goes through a
//! one-block write-back cache. The same code runs on Linux.

use rb_core::io::{Error, Storage};
use std::cell::RefCell;
use std::fs::File;
use std::io;

const BLOCK: u64 = 256 * 1024;

struct Cache {
    /// Offset of the cached block; `u64::MAX` when empty.
    start: u64,
    data: Vec<u8>,
    dirty: bool,
}

pub struct Target {
    file: File,
    len: u64,
    cache: RefCell<Cache>,
    /// Handles that must stay open while we write (locked volumes on Windows).
    _guards: Vec<File>,
}

#[cfg(unix)]
fn read_raw(f: &File, buf: &mut [u8], off: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(f, buf, off)
}
#[cfg(unix)]
fn write_raw(f: &File, buf: &[u8], off: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(f, buf, off)
}
#[cfg(windows)]
fn read_raw(f: &File, mut buf: &mut [u8], mut off: u64) -> io::Result<()> {
    while !buf.is_empty() {
        match std::os::windows::fs::FileExt::seek_read(f, buf, off)? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            n => {
                buf = &mut buf[n..];
                off += n as u64;
            }
        }
    }
    Ok(())
}
#[cfg(windows)]
fn write_raw(f: &File, mut buf: &[u8], mut off: u64) -> io::Result<()> {
    while !buf.is_empty() {
        match std::os::windows::fs::FileExt::seek_write(f, buf, off)? {
            0 => return Err(io::ErrorKind::WriteZero.into()),
            n => {
                buf = &buf[n..];
                off += n as u64;
            }
        }
    }
    Ok(())
}

impl Target {
    /// `len` is the size of the drive or image in bytes (a whole number of sectors for drives).
    pub fn new(file: File, len: u64, guards: Vec<File>) -> Self {
        Self { file, len, cache: RefCell::new(Cache { start: u64::MAX, data: Vec::new(), dirty: false }), _guards: guards }
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn file(&self) -> &File {
        &self.file
    }

    fn write_back(&self, c: &mut Cache) -> io::Result<()> {
        if c.dirty {
            write_raw(&self.file, &c.data, c.start)?;
            c.dirty = false;
        }
        Ok(())
    }

    /// Make `start` the cached block. `overwrite` skips reading data that is about to be replaced.
    fn load(&self, c: &mut Cache, start: u64, overwrite: bool) -> io::Result<()> {
        if c.start == start {
            return Ok(());
        }
        self.write_back(c)?;
        c.start = u64::MAX;
        c.data.resize(BLOCK.min(self.len - start) as usize, 0);
        if !overwrite {
            read_raw(&self.file, &mut c.data, start)?;
        }
        c.start = start;
        Ok(())
    }

    fn check(&self, off: u64, len: usize) -> io::Result<()> {
        match off.checked_add(len as u64) {
            Some(end) if end <= self.len => Ok(()),
            _ => Err(io::Error::new(io::ErrorKind::InvalidInput, "access past the end of the drive")),
        }
    }

    pub fn read_exact_at(&self, buf: &mut [u8], off: u64) -> io::Result<()> {
        self.check(off, buf.len())?;
        let c = &mut *self.cache.borrow_mut();
        let mut done = 0;
        while done < buf.len() {
            let pos = off + done as u64;
            let start = pos / BLOCK * BLOCK;
            self.load(c, start, false)?;
            let at = (pos - start) as usize;
            let n = (c.data.len() - at).min(buf.len() - done);
            buf[done..done + n].copy_from_slice(&c.data[at..at + n]);
            done += n;
        }
        Ok(())
    }

    pub fn write_all_at(&self, data: &[u8], off: u64) -> io::Result<()> {
        self.check(off, data.len())?;
        let c = &mut *self.cache.borrow_mut();
        let mut done = 0;
        while done < data.len() {
            let pos = off + done as u64;
            let start = pos / BLOCK * BLOCK;
            let at = (pos - start) as usize;
            let whole = at == 0 && (data.len() - done) as u64 >= BLOCK.min(self.len - start);
            self.load(c, start, whole)?;
            let n = (c.data.len() - at).min(data.len() - done);
            c.data[at..at + n].copy_from_slice(&data[done..done + n]);
            c.dirty = true;
            done += n;
        }
        Ok(())
    }

    /// Flush to the drive, and forget the cache so later reads really come from it.
    pub fn sync_all(&self) -> io::Result<()> {
        let c = &mut *self.cache.borrow_mut();
        self.write_back(c)?;
        c.start = u64::MAX;
        self.file.sync_all()
    }
}

impl Storage for &Target {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> rb_core::io::Result<()> {
        self.read_exact_at(buf, offset).map_err(|_| Error::Io)
    }
    fn len(&self) -> u64 {
        Target::len(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unaligned_writes_survive_the_cache() {
        let path = std::env::temp_dir().join(format!("rb-target-{}", std::process::id()));
        let f = File::options().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        let len = BLOCK * 2 + 4096;
        f.set_len(len).unwrap();
        let t = Target::new(f, len, Vec::new());
        t.write_all_at(&[7; 100], BLOCK - 50).unwrap();
        t.write_all_at(&[9; 10], len - 10).unwrap();
        t.sync_all().unwrap();
        let on_disk = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(on_disk.len() as u64, len);
        assert_eq!(&on_disk[BLOCK as usize - 50..BLOCK as usize + 50], &[7; 100]);
        assert_eq!(&on_disk[len as usize - 10..], &[9; 10]);
        assert!(t.write_all_at(&[0; 2], len - 1).is_err());
    }
}
