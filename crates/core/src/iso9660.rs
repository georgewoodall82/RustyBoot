//! Minimal ISO9660 reader with Rock Ridge long names.
//!
//! Enough to poke around a distro ISO: list directories, read small files
//! (configs), and locate the kernel and initrd so the boot menu can load them
//! straight out of the image.

use crate::io::{le32, Error, Result, Storage};
use alloc::string::String;
use alloc::vec::Vec;

const SECTOR: u64 = 2048;

#[derive(Debug, Clone)]
pub struct IsoEntry {
    pub name: String,
    pub is_dir: bool,
    pub lba: u32,
    pub size: u64,
}

pub struct Iso<S: Storage> {
    s: S,
    pub volume_id: String,
    root: IsoEntry,
    /// Bytes to skip at the start of each system-use area (SUSP `SP` entry).
    susp_skip: usize,
}

impl<S: Storage> Iso<S> {
    pub fn open(mut s: S) -> Result<Self> {
        let mut sec = [0u8; SECTOR as usize];
        let mut lba = 16u64;
        loop {
            if lba > 64 {
                return Err(Error::Corrupt("no ISO9660 volume descriptor"));
            }
            s.read_at(lba * SECTOR, &mut sec)?;
            if &sec[1..6] != b"CD001" {
                return Err(Error::Corrupt("not an ISO9660 image"));
            }
            match sec[0] {
                1 => break,
                255 => return Err(Error::Corrupt("no primary volume descriptor")),
                _ => lba += 1,
            }
        }
        let volume_id = ascii(&sec[40..72]).trim_end().into();
        let root_rec = &sec[156..190];
        let root = IsoEntry { name: String::new(), is_dir: true, lba: le32(root_rec, 2), size: le32(root_rec, 10) as u64 };
        let mut me = Iso { s, volume_id, root, susp_skip: 0 };
        me.detect_susp()?;
        Ok(me)
    }

    pub fn into_inner(self) -> S {
        self.s
    }

    pub fn storage_mut(&mut self) -> &mut S {
        &mut self.s
    }

    fn detect_susp(&mut self) -> Result<()> {
        let mut sec = [0u8; SECTOR as usize];
        self.s.read_at(self.root.lba as u64 * SECTOR, &mut sec)?;
        let len_dr = sec[0] as usize;
        let mut su = 33 + sec[32] as usize;
        if su % 2 == 1 {
            su += 1; // padding after an even-length identifier
        }
        if su + 7 <= len_dr && &sec[su..su + 2] == b"SP" && sec[su + 4] == 0xBE && sec[su + 5] == 0xEF {
            self.susp_skip = sec[su + 6] as usize;
        }
        Ok(())
    }

    pub fn root(&self) -> IsoEntry {
        self.root.clone()
    }

    pub fn read_dir(&mut self, dir: &IsoEntry) -> Result<Vec<IsoEntry>> {
        if !dir.is_dir {
            return Err(Error::Corrupt("not a directory"));
        }
        let mut raw = alloc::vec![0u8; dir.size as usize];
        self.s.read_at(dir.lba as u64 * SECTOR, &mut raw)?;
        let mut out = Vec::new();
        let mut i = 0usize;
        while i < raw.len() {
            let len = raw[i] as usize;
            if len == 0 {
                // Records never straddle sectors; skip to the next one.
                i = (i / SECTOR as usize + 1) * SECTOR as usize;
                continue;
            }
            if i + len > raw.len() || len < 34 {
                break;
            }
            let rec = &raw[i..i + len];
            i += len;
            let nlen = rec[32] as usize;
            if 33 + nlen > len {
                continue;
            }
            let nm = &rec[33..33 + nlen];
            if nm == [0] || nm == [1] {
                continue; // '.' and '..'
            }
            let su_start = {
                let p = 33 + nlen;
                if p % 2 == 1 { p + 1 } else { p }
            };
            let rr_name = if su_start + self.susp_skip < len { self.rock_ridge_name(&rec[su_start + self.susp_skip..]) } else { None };
            let name = match rr_name {
                Some(n) if !n.is_empty() => n,
                _ => {
                    let mut n = ascii(nm);
                    if let Some(p) = n.rfind(';') {
                        n.truncate(p);
                    }
                    if n.ends_with('.') {
                        n.pop();
                    }
                    n
                }
            };
            out.push(IsoEntry { name, is_dir: rec[25] & 2 != 0, lba: le32(rec, 2), size: le32(rec, 10) as u64 });
        }
        Ok(out)
    }

    /// Concatenate Rock Ridge `NM` entries, following `CE` continuations.
    fn rock_ridge_name(&mut self, su: &[u8]) -> Option<String> {
        let mut name = Vec::new();
        let mut found = false;
        let mut cur = su.to_vec();
        let mut hops = 0;
        loop {
            let mut next_ce = None;
            let mut i = 0usize;
            while i + 4 <= cur.len() {
                let len = cur[i + 2] as usize;
                if len < 4 || i + len > cur.len() {
                    break;
                }
                match &cur[i..i + 2] {
                    b"NM" if len > 5 => {
                        found = true;
                        if cur[i + 4] & 0b110 == 0 {
                            name.extend_from_slice(&cur[i + 5..i + len]);
                        }
                    }
                    b"CE" if len >= 28 => next_ce = Some((le32(&cur, i + 4), le32(&cur, i + 12) as usize, le32(&cur, i + 20) as usize)),
                    _ => {}
                }
                i += len;
            }
            match next_ce {
                Some((lba, off, len)) if hops < 8 && off + len <= SECTOR as usize => {
                    let mut sec = alloc::vec![0u8; SECTOR as usize];
                    self.s.read_at(lba as u64 * SECTOR, &mut sec).ok()?;
                    cur = sec[off..off + len].to_vec();
                    hops += 1;
                }
                _ => break,
            }
        }
        found.then(|| String::from_utf8_lossy(&name).into_owned())
    }

    /// Look up a path (case-insensitive, `/`-separated).
    pub fn find(&mut self, path: &str) -> Result<IsoEntry> {
        let mut cur = self.root.clone();
        for part in path.split('/').filter(|p| !p.is_empty()) {
            if !cur.is_dir {
                return Err(Error::NotFound);
            }
            let list = self.read_dir(&cur)?;
            cur = list.into_iter().find(|e| e.name.eq_ignore_ascii_case(part)).ok_or(Error::NotFound)?;
        }
        Ok(cur)
    }

    pub fn exists(&mut self, path: &str) -> bool {
        self.find(path).is_ok()
    }

    /// Resolve a path where the final component may be a `*`-suffix pattern
    /// (`/live/vmlinuz*`): returns the first (sorted) match.
    pub fn find_glob(&mut self, path: &str) -> Result<IsoEntry> {
        let (dir, pat) = path.rsplit_once('/').unwrap_or(("", path));
        let Some(prefix) = pat.strip_suffix('*') else { return self.find(path) };
        let d = self.find(dir)?;
        let mut list: Vec<_> = self
            .read_dir(&d)?
            .into_iter()
            .filter(|e| !e.is_dir && e.name.len() >= prefix.len() && e.name[..prefix.len()].eq_ignore_ascii_case(prefix))
            .collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list.into_iter().next().ok_or(Error::NotFound)
    }

    pub fn read_file(&mut self, e: &IsoEntry, max: u64) -> Result<Vec<u8>> {
        if e.size > max {
            return Err(Error::Unsupported("file too large"));
        }
        let mut v = alloc::vec![0u8; e.size as usize];
        self.s.read_at(e.lba as u64 * SECTOR, &mut v)?;
        Ok(v)
    }

    /// Read part of a file into `out`; used for chunked, progress-reporting
    /// loads of large initrds.
    pub fn read_file_range(&mut self, e: &IsoEntry, offset: u64, out: &mut [u8]) -> Result<()> {
        if offset + out.len() as u64 > e.size {
            return Err(Error::Io);
        }
        self.s.read_at(e.lba as u64 * SECTOR + offset, out)
    }

    pub fn read_text(&mut self, path: &str) -> Option<String> {
        let e = self.find(path).ok()?;
        let b = self.read_file(&e, 4 << 20).ok()?;
        Some(String::from_utf8_lossy(&b).into_owned())
    }
}

fn ascii(b: &[u8]) -> String {
    b.iter().map(|&c| if c.is_ascii() && c != 0 { c as char } else { '?' }).collect()
}
