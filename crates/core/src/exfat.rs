//! Read-only exFAT driver.
//!
//! exFAT is what makes the data partition "just a USB drive" on every OS, but
//! UEFI firmware can't read it, so the boot menu carries its own reader.
//! Only what we need: list directories, find files, and map a file to the
//! byte ranges it occupies on the volume.

use crate::io::{le16, le32, le64, Error, Result, Storage};
use alloc::string::String;
use alloc::vec::Vec;

const ATTR_HIDDEN: u16 = 0x02;
const ATTR_SYSTEM: u16 = 0x04;
const ATTR_DIR: u16 = 0x10;

#[derive(Debug, Clone)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub hidden: bool,
    pub size: u64,
    pub first_cluster: u32,
    /// `NoFatChain`: clusters are consecutive, the FAT is not consulted.
    pub contiguous: bool,
}

/// A run of bytes of a file that is stored contiguously on the volume.
#[derive(Debug, Clone, Copy)]
pub struct Extent {
    pub logical: u64,
    pub physical: u64,
    pub len: u64,
}

#[derive(Debug, Clone)]
pub struct FoundFile {
    /// Absolute path with leading '/', e.g. `/isos/arch.iso`.
    pub path: String,
    pub entry: DirEntry,
}

pub struct ExFat<S: Storage> {
    s: S,
    cluster_size: u64,
    fat_off: u64,
    heap_off: u64,
    cluster_count: u32,
    root_cluster: u32,
    pub serial: u32,
    pub label: String,
    fat_cache_start: u64,
    fat_cache: Vec<u8>,
}

impl<S: Storage> ExFat<S> {
    pub fn open(mut s: S) -> Result<Self> {
        let mut b = [0u8; 512];
        s.read_at(0, &mut b)?;
        if &b[3..11] != b"EXFAT   " || b[510] != 0x55 || b[511] != 0xAA {
            return Err(Error::Corrupt("not an exFAT volume"));
        }
        let bps_shift = b[108] as u32;
        let spc_shift = b[109] as u32;
        if !(9..=12).contains(&bps_shift) || spc_shift > 25 - bps_shift {
            return Err(Error::Corrupt("bad exFAT geometry"));
        }
        let bps = 1u64 << bps_shift;
        let mut me = ExFat {
            s,
            cluster_size: bps << spc_shift,
            fat_off: le32(&b, 80) as u64 * bps,
            heap_off: le32(&b, 88) as u64 * bps,
            cluster_count: le32(&b, 92),
            root_cluster: le32(&b, 96),
            serial: le32(&b, 100),
            label: String::new(),
            fat_cache_start: 0,
            fat_cache: Vec::new(),
        };
        if me.root_cluster < 2 || me.cluster_count == 0 {
            return Err(Error::Corrupt("bad exFAT root"));
        }
        me.label = me.read_label().unwrap_or_default();
        Ok(me)
    }

    pub fn into_inner(self) -> S {
        self.s
    }

    fn read_label(&mut self) -> Result<String> {
        let root = self.read_chain(self.root_cluster, None, false, 1 << 20)?;
        for e in root.chunks_exact(32) {
            match e[0] {
                0x00 => break,
                0x83 => {
                    let n = (e[1] as usize).min(11);
                    return Ok(utf16le(&e[2..2 + n * 2]));
                }
                _ => {}
            }
        }
        Ok(String::new())
    }

    fn cluster_offset(&self, c: u32) -> u64 {
        self.heap_off + (c as u64 - 2) * self.cluster_size
    }

    fn fat_next(&mut self, c: u32) -> Result<u32> {
        let off = self.fat_off + c as u64 * 4;
        let end = self.fat_cache_start + self.fat_cache.len() as u64;
        if self.fat_cache.is_empty() || off < self.fat_cache_start || off + 4 > end {
            let start = off & !0xFFFF;
            let mut buf = alloc::vec![0u8; 0x10000];
            // Don't read past the end of the FAT region/volume.
            let max = self.s.len().saturating_sub(start).min(0x10000) as usize;
            if max < 4 {
                return Err(Error::Io);
            }
            buf.truncate(max);
            self.s.read_at(start, &mut buf)?;
            self.fat_cache_start = start;
            self.fat_cache = buf;
        }
        Ok(le32(&self.fat_cache, (off - self.fat_cache_start) as usize))
    }

    /// Read a whole cluster chain (or `size` bytes of it) into memory.
    fn read_chain(&mut self, first: u32, size: Option<u64>, contiguous: bool, cap: u64) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut c = first;
        let mut n = 0u32;
        loop {
            if c < 2 || c - 2 >= self.cluster_count {
                break;
            }
            if out.len() as u64 + self.cluster_size > cap {
                return Err(Error::Corrupt("directory too large"));
            }
            let at = out.len();
            out.resize(at + self.cluster_size as usize, 0);
            let off = self.cluster_offset(c);
            self.s.read_at(off, &mut out[at..])?;
            n += 1;
            if let Some(sz) = size {
                if out.len() as u64 >= sz {
                    break;
                }
            }
            c = if contiguous { c + 1 } else { self.fat_next(c)? };
            if n > self.cluster_count {
                return Err(Error::Corrupt("FAT loop"));
            }
            if !contiguous && c >= 0xFFFF_FFF7 {
                break;
            }
        }
        if let Some(sz) = size {
            out.truncate(sz as usize);
        }
        Ok(out)
    }

    pub fn read_root(&mut self) -> Result<Vec<DirEntry>> {
        let raw = self.read_chain(self.root_cluster, None, false, 64 << 20)?;
        Ok(parse_dir(&raw))
    }

    pub fn read_dir(&mut self, dir: &DirEntry) -> Result<Vec<DirEntry>> {
        if !dir.is_dir {
            return Err(Error::Corrupt("not a directory"));
        }
        let size = (dir.size > 0).then_some(dir.size);
        let raw = self.read_chain(dir.first_cluster, size, dir.contiguous, 64 << 20)?;
        Ok(parse_dir(&raw))
    }

    /// Look up a `/`-separated path, ASCII-case-insensitively.
    pub fn find(&mut self, path: &str) -> Result<DirEntry> {
        let mut entries = self.read_root()?;
        let mut parts = path.split('/').filter(|p| !p.is_empty()).peekable();
        while let Some(part) = parts.next() {
            let hit = entries.iter().find(|e| eq_ci(&e.name, part)).cloned().ok_or(Error::NotFound)?;
            if parts.peek().is_none() {
                return Ok(hit);
            }
            entries = self.read_dir(&hit)?;
        }
        Err(Error::NotFound)
    }

    /// Recursively collect files whose extension matches (case-insensitive,
    /// without the dot). Hidden/system entries and `$`/`.` prefixed
    /// directories are skipped.
    pub fn scan(&mut self, exts: &[&str], max_depth: usize) -> Result<Vec<FoundFile>> {
        let mut out = Vec::new();
        let root = self.read_root()?;
        self.scan_into(&root, "", exts, max_depth, &mut out);
        out.sort_by(|a, b| a.path.to_ascii_lowercase().cmp(&b.path.to_ascii_lowercase()));
        Ok(out)
    }

    fn scan_into(&mut self, entries: &[DirEntry], prefix: &str, exts: &[&str], depth: usize, out: &mut Vec<FoundFile>) {
        for e in entries {
            if e.hidden || e.name.starts_with('.') || e.name.starts_with('$') {
                continue;
            }
            if e.is_dir {
                if depth == 0 || e.name.eq_ignore_ascii_case("System Volume Information") {
                    continue;
                }
                if let Ok(sub) = self.read_dir(e) {
                    let p = alloc::format!("{prefix}/{}", e.name);
                    self.scan_into(&sub, &p, exts, depth - 1, out);
                }
            } else if let Some(ext) = e.name.rsplit_once('.').map(|x| x.1) {
                if exts.iter().any(|x| x.eq_ignore_ascii_case(ext)) {
                    out.push(FoundFile { path: alloc::format!("{prefix}/{}", e.name), entry: e.clone() });
                }
            }
        }
    }

    /// Byte ranges (relative to the volume start) that make up the file.
    pub fn extents(&mut self, e: &DirEntry) -> Result<Vec<Extent>> {
        let mut out: Vec<Extent> = Vec::new();
        if e.size == 0 {
            return Ok(out);
        }
        let clusters = e.size.div_ceil(self.cluster_size);
        if e.first_cluster < 2 || (e.contiguous && e.first_cluster as u64 - 2 + clusters > self.cluster_count as u64) {
            return Err(Error::Corrupt("file outside volume"));
        }
        if e.contiguous {
            out.push(Extent { logical: 0, physical: self.cluster_offset(e.first_cluster), len: e.size });
            return Ok(out);
        }
        let mut c = e.first_cluster;
        let mut logical = 0u64;
        for _ in 0..clusters {
            if c < 2 || c - 2 >= self.cluster_count {
                return Err(Error::Corrupt("bad FAT chain"));
            }
            let phys = self.cluster_offset(c);
            let len = self.cluster_size.min(e.size - logical);
            match out.last_mut() {
                Some(l) if l.physical + l.len == phys && l.len % self.cluster_size == 0 => l.len += len,
                _ => out.push(Extent { logical, physical: phys, len }),
            }
            logical += len;
            if logical >= e.size {
                break;
            }
            c = self.fat_next(c)?;
        }
        Ok(out)
    }

    /// Open a file as a [`Storage`] borrowing this volume.
    pub fn open_file(&mut self, e: &DirEntry) -> Result<FileStorage<'_, S>> {
        let extents = self.extents(e)?;
        Ok(FileStorage { vol: &mut self.s, extents, size: e.size })
    }

    pub fn volume_len(&self) -> u64 {
        self.s.len()
    }
}

/// A file on the volume, readable at arbitrary offsets.
pub struct FileStorage<'a, S: Storage> {
    vol: &'a mut S,
    pub extents: Vec<Extent>,
    size: u64,
}

impl<S: Storage> Storage for FileStorage<'_, S> {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        if offset.checked_add(buf.len() as u64).ok_or(Error::Io)? > self.size {
            return Err(Error::Io);
        }
        let mut done = 0usize;
        // Extents are sorted by `logical`; binary search for the first hit.
        let mut idx = self.extents.partition_point(|x| x.logical + x.len <= offset);
        while done < buf.len() {
            let x = self.extents.get(idx).ok_or(Error::Io)?;
            let pos = offset + done as u64;
            let into = pos - x.logical;
            let n = ((x.len - into) as usize).min(buf.len() - done);
            self.vol.read_at(x.physical + into, &mut buf[done..done + n])?;
            done += n;
            idx += 1;
        }
        Ok(())
    }
    fn len(&self) -> u64 {
        self.size
    }
}

fn utf16le(b: &[u8]) -> String {
    let units = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]));
    char::decode_utf16(units).map(|r| r.unwrap_or('\u{FFFD}')).collect()
}

fn eq_ci(a: &str, b: &str) -> bool {
    a.chars().flat_map(char::to_lowercase).eq(b.chars().flat_map(char::to_lowercase))
}

fn parse_dir(raw: &[u8]) -> Vec<DirEntry> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 32 <= raw.len() {
        let t = raw[i];
        if t == 0x00 {
            break;
        }
        if t != 0x85 {
            i += 32;
            continue;
        }
        let secondary = raw[i + 1] as usize;
        let attrs = le16(raw, i + 4);
        let set_end = i + 32 * (secondary + 1);
        if secondary < 2 || set_end > raw.len() || raw[i + 32] != 0xC0 {
            i += 32;
            continue;
        }
        let st = &raw[i + 32..i + 64];
        let name_len = st[3] as usize;
        let mut units: Vec<u16> = Vec::with_capacity(name_len);
        for n in 0..secondary - 1 {
            let ne = &raw[i + 64 + n * 32..i + 96 + n * 32];
            if ne[0] != 0xC1 {
                break;
            }
            for k in 0..15 {
                if units.len() < name_len {
                    units.push(le16(ne, 2 + k * 2));
                }
            }
        }
        let name: String = char::decode_utf16(units).map(|r| r.unwrap_or('\u{FFFD}')).collect();
        out.push(DirEntry {
            name,
            is_dir: attrs & ATTR_DIR != 0,
            hidden: attrs & (ATTR_HIDDEN | ATTR_SYSTEM) != 0,
            size: le64(st, 24),
            first_cluster: le32(st, 20),
            contiguous: st[1] & 0x02 != 0,
        });
        i = set_end;
    }
    out
}
