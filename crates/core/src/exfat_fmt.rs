//! exFAT formatter. Writes a fresh, empty volume into a byte range of a
//! file or block device. No external tools required.

use std::io::{self, Seek, SeekFrom, Write};

const BPS_SHIFT: u32 = 9;
const BPS: u64 = 1 << BPS_SHIFT;

fn checksum32(data: &[u8], skip: &[usize]) -> u32 {
    let mut sum = 0u32;
    for (i, &b) in data.iter().enumerate() {
        if skip.contains(&i) {
            continue;
        }
        sum = (sum << 31 | sum >> 1).wrapping_add(b as u32);
    }
    sum
}

fn cluster_shift_for(len: u64) -> u32 {
    // sectors-per-cluster shift: 4 KiB / 32 KiB / 128 KiB clusters
    if len < 256 << 20 {
        3
    } else if len < 32 << 30 {
        6
    } else {
        8
    }
}

fn upper(c: u16) -> u16 {
    char::from_u32(c as u32)
        .and_then(|ch| {
            let mut up = ch.to_uppercase();
            match (up.next(), up.next()) {
                (Some(u), None) => u16::try_from(u as u32).ok(),
                _ => None,
            }
        })
        .unwrap_or(c)
}

/// Up-case table for all 65536 UTF-16 units, in exFAT's compressed form (`0xFFFF, n` stands
/// for `n` characters that map to themselves). It has to cover every unit: Windows mounts a
/// volume with a shorter table read-only.
fn upcase_table() -> Vec<u8> {
    let mut out: Vec<u16> = Vec::new();
    let mut c = 0u32;
    while c <= 0xFFFF {
        let mut same = 0u32;
        while c + same <= 0xFFFF && upper((c + same) as u16) as u32 == c + same {
            same += 1;
        }
        // The first 128 are spelled out, as in Microsoft's own table. A lone 0xFFFF can't be.
        if c >= 128 && (same > 2 || (same > 0 && c + same > 0xFFFF)) {
            out.extend([0xFFFF, same as u16]);
            c += same;
        } else {
            out.push(upper(c as u16));
            c += 1;
        }
    }
    out.iter().flat_map(|u| u.to_le_bytes()).collect()
}

/// Undo the compression; older volumes made by RustyBoot have a plain table, which passes through.
fn expand_upcase(data: &[u8]) -> Vec<u16> {
    let mut units = data.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]));
    let mut table = Vec::new();
    while let Some(u) = units.next() {
        if u == 0xFFFF {
            let n = units.next().unwrap_or(0) as usize;
            let start = table.len();
            table.extend((start..(start + n).min(0x10000)).map(|i| i as u16));
        } else {
            table.push(u);
        }
    }
    table
}

pub struct Format<'a> {
    pub label: &'a str,
    pub serial: u32,
    /// Where the partition starts on the disk, in 512-byte sectors (informational).
    pub partition_sector: u64,
}

/// Format `[base, base + len)` of `dev` as exFAT.
pub fn format<D: Write + Seek>(dev: &mut D, base: u64, len: u64, f: &Format) -> io::Result<()> {
    let total_sectors = len / BPS;
    let shift = cluster_shift_for(len);
    let spc = 1u64 << shift;
    let cluster_bytes = BPS * spc;

    let fat_off = 128u64.max(spc); // sectors; leaves room for the 24-sector boot region
    let mut fat_len = 1u64;
    let mut heap_off;
    let mut clusters;
    loop {
        heap_off = (fat_off + fat_len).div_ceil(spc) * spc;
        clusters = (total_sectors - heap_off) / spc;
        let need = ((clusters + 2) * 4).div_ceil(BPS);
        if need == fat_len {
            break;
        }
        fat_len = need;
    }
    if clusters < 64 || clusters > 0xFFFF_FFF5 {
        return Err(io::Error::other("volume size out of range for exFAT"));
    }

    let bitmap_bytes = clusters.div_ceil(8);
    let bitmap_clusters = bitmap_bytes.div_ceil(cluster_bytes);
    let upcase = upcase_table();
    let upcase_clusters = (upcase.len() as u64).div_ceil(cluster_bytes);
    let bitmap_first = 2u64;
    let upcase_first = bitmap_first + bitmap_clusters;
    let root_first = upcase_first + upcase_clusters;
    let used_clusters = root_first + 1 - 2;

    let at = |dev: &mut D, sector: u64, data: &[u8]| -> io::Result<()> {
        dev.seek(SeekFrom::Start(base + sector * BPS))?;
        dev.write_all(data)
    };
    let cluster_sector = |c: u64| heap_off + (c - 2) * spc;

    // --- main boot region ---------------------------------------------------
    let mut region = vec![0u8; 12 * BPS as usize];
    {
        let b = &mut region[..BPS as usize];
        b[0..3].copy_from_slice(&[0xEB, 0x76, 0x90]);
        b[3..11].copy_from_slice(b"EXFAT   ");
        b[64..72].copy_from_slice(&f.partition_sector.to_le_bytes());
        b[72..80].copy_from_slice(&total_sectors.to_le_bytes());
        b[80..84].copy_from_slice(&(fat_off as u32).to_le_bytes());
        b[84..88].copy_from_slice(&(fat_len as u32).to_le_bytes());
        b[88..92].copy_from_slice(&(heap_off as u32).to_le_bytes());
        b[92..96].copy_from_slice(&(clusters as u32).to_le_bytes());
        b[96..100].copy_from_slice(&(root_first as u32).to_le_bytes());
        b[100..104].copy_from_slice(&f.serial.to_le_bytes());
        b[104..106].copy_from_slice(&0x0100u16.to_le_bytes());
        b[108] = BPS_SHIFT as u8;
        b[109] = shift as u8;
        b[110] = 1;
        b[111] = 0x80;
        b[112] = (used_clusters * 100 / clusters).min(100) as u8;
        b[120..510].fill(0xF4);
        b[510] = 0x55;
        b[511] = 0xAA;
    }
    for s in 1..9 {
        let o = s * BPS as usize;
        region[o + 508..o + 512].copy_from_slice(&[0, 0, 0x55, 0xAA]);
    }
    let sum = checksum32(&region[..11 * BPS as usize], &[106, 107, 112]);
    for i in 0..(BPS as usize / 4) {
        let o = 11 * BPS as usize + i * 4;
        region[o..o + 4].copy_from_slice(&sum.to_le_bytes());
    }
    at(dev, 0, &region)?;
    at(dev, 12, &region)?; // backup boot region

    // --- FAT ----------------------------------------------------------------
    let mut fat = vec![0u8; (fat_len * BPS) as usize];
    let mut set = |c: u64, v: u32| fat[c as usize * 4..c as usize * 4 + 4].copy_from_slice(&v.to_le_bytes());
    set(0, 0xFFFF_FFF8);
    set(1, 0xFFFF_FFFF);
    for (first, n) in [(bitmap_first, bitmap_clusters), (upcase_first, upcase_clusters), (root_first, 1)] {
        for i in 0..n {
            set(first + i, if i + 1 == n { 0xFFFF_FFFF } else { (first + i + 1) as u32 });
        }
    }
    at(dev, fat_off, &fat)?;

    // --- allocation bitmap ---------------------------------------------------
    let mut bitmap = vec![0u8; (bitmap_clusters * cluster_bytes) as usize];
    for c in 0..used_clusters as usize {
        bitmap[c / 8] |= 1 << (c % 8);
    }
    at(dev, cluster_sector(bitmap_first), &bitmap)?;

    // --- upcase table --------------------------------------------------------
    let mut up = upcase.clone();
    up.resize((upcase_clusters * cluster_bytes) as usize, 0);
    at(dev, cluster_sector(upcase_first), &up)?;

    // --- root directory ------------------------------------------------------
    let mut root = vec![0u8; cluster_bytes as usize];
    let label: Vec<u16> = f.label.encode_utf16().take(11).collect();
    root[0] = 0x83;
    root[1] = label.len() as u8;
    for (i, u) in label.iter().enumerate() {
        root[2 + i * 2..4 + i * 2].copy_from_slice(&u.to_le_bytes());
    }
    root[32] = 0x81;
    root[32 + 20..32 + 24].copy_from_slice(&(bitmap_first as u32).to_le_bytes());
    root[32 + 24..32 + 32].copy_from_slice(&bitmap_bytes.to_le_bytes());
    root[64] = 0x82;
    root[64 + 4..64 + 8].copy_from_slice(&checksum32(&upcase, &[]).to_le_bytes());
    root[64 + 20..64 + 24].copy_from_slice(&(upcase_first as u32).to_le_bytes());
    root[64 + 24..64 + 32].copy_from_slice(&(upcase.len() as u64).to_le_bytes());
    at(dev, cluster_sector(root_first), &root)?;
    dev.flush()
}

// ---------------------------------------------------------------------------
// Minimal file writer: contiguous files and one-cluster directories.
// Used by the `put` worker command for tests and for seeding a fresh stick
// from the command line; day-to-day you just copy files with your file manager.
// ---------------------------------------------------------------------------

use std::io::Read;

pub struct Volume<'a, D: std::io::Read + Write + Seek> {
    dev: &'a mut D,
    base: u64,
    spc: u64,
    heap_off: u64,
    clusters: u64,
    root: u64,
    bitmap_first: u64,
    bitmap_bytes: u64,
    upcase: Vec<u16>,
}

fn hash16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0u16, |h, &b| ((h << 15) | (h >> 1)).wrapping_add(b as u16))
}

impl<'a, D: Read + Write + Seek> Volume<'a, D> {
    pub fn open(dev: &'a mut D, base: u64) -> io::Result<Self> {
        let mut b = [0u8; 512];
        dev.seek(SeekFrom::Start(base))?;
        dev.read_exact(&mut b)?;
        if &b[3..11] != b"EXFAT   " {
            return Err(io::Error::other("not an exFAT volume"));
        }
        let le32 = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as u64;
        let spc = 1u64 << b[109];
        let (heap_off, clusters, root) = (le32(88), le32(92), le32(96));
        let mut v = Volume { dev, base, spc, heap_off, clusters, root, bitmap_first: 2, bitmap_bytes: clusters.div_ceil(8), upcase: Vec::new() };
        // Locate the bitmap and upcase table through the root directory.
        let raw = v.read_cluster(root)?;
        for e in raw.chunks_exact(32) {
            match e[0] {
                0x81 => {
                    v.bitmap_first = u32::from_le_bytes(e[20..24].try_into().unwrap()) as u64;
                    v.bitmap_bytes = u64::from_le_bytes(e[24..32].try_into().unwrap());
                }
                0x82 => {
                    let first = u32::from_le_bytes(e[20..24].try_into().unwrap()) as u64;
                    let size = u64::from_le_bytes(e[24..32].try_into().unwrap()) as usize;
                    let mut data = vec![0u8; size];
                    let off = v.cluster_off(first);
                    v.dev.seek(SeekFrom::Start(off))?;
                    v.dev.read_exact(&mut data)?;
                    v.upcase = expand_upcase(&data);
                }
                _ => {}
            }
        }
        Ok(v)
    }

    /// RustyBoot 0.1.0 pre-releases wrote a table that stopped short, which makes Windows mount
    /// the volume read-only. Rewrite it in place (it only gets smaller, and maps every character
    /// as before, so existing files are unaffected). Returns whether anything changed.
    pub fn repair_upcase(&mut self) -> io::Result<bool> {
        if self.upcase.is_empty() || self.upcase.len() >= 0x10000 {
            return Ok(false);
        }
        let mut root = self.read_cluster(self.root)?;
        let Some(at) = (0..root.len()).step_by(32).find(|&i| root[i] == 0x82) else { return Ok(false) };
        let first = u32::from_le_bytes(root[at + 20..at + 24].try_into().unwrap()) as u64;
        let old = u64::from_le_bytes(root[at + 24..at + 32].try_into().unwrap());
        let table = upcase_table();
        if table.len() as u64 > old {
            return Ok(false);
        }
        let off = self.cluster_off(first);
        self.dev.seek(SeekFrom::Start(off))?;
        self.dev.write_all(&table)?;
        root[at + 4..at + 8].copy_from_slice(&checksum32(&table, &[]).to_le_bytes());
        root[at + 24..at + 32].copy_from_slice(&(table.len() as u64).to_le_bytes());
        let off = self.cluster_off(self.root);
        self.dev.seek(SeekFrom::Start(off))?;
        self.dev.write_all(&root)?;
        self.dev.flush()?;
        self.upcase = expand_upcase(&table);
        Ok(true)
    }

    fn cluster_bytes(&self) -> u64 {
        self.spc * BPS
    }
    fn cluster_off(&self, c: u64) -> u64 {
        self.base + (self.heap_off + (c - 2) * self.spc) * BPS
    }
    fn read_cluster(&mut self, c: u64) -> io::Result<Vec<u8>> {
        let mut v = vec![0u8; self.cluster_bytes() as usize];
        let off = self.cluster_off(c);
        self.dev.seek(SeekFrom::Start(off))?;
        self.dev.read_exact(&mut v)?;
        Ok(v)
    }

    fn bitmap(&mut self) -> io::Result<Vec<u8>> {
        let mut v = vec![0u8; self.bitmap_bytes as usize];
        let off = self.cluster_off(self.bitmap_first);
        self.dev.seek(SeekFrom::Start(off))?;
        self.dev.read_exact(&mut v)?;
        Ok(v)
    }

    fn alloc(&mut self, n: u64) -> io::Result<u64> {
        let mut bm = self.bitmap()?;
        let (mut run, mut start) = (0u64, 0u64);
        for c in 0..self.clusters {
            if bm[c as usize / 8] & (1 << (c % 8)) == 0 {
                if run == 0 {
                    start = c;
                }
                run += 1;
                if run == n {
                    for k in start..start + n {
                        bm[k as usize / 8] |= 1 << (k % 8);
                    }
                    let off = self.cluster_off(self.bitmap_first);
                    self.dev.seek(SeekFrom::Start(off))?;
                    self.dev.write_all(&bm)?;
                    return Ok(start + 2);
                }
            } else {
                run = 0;
            }
        }
        Err(io::Error::other("no space left on the data partition"))
    }

    fn upper(&self, u: u16) -> u16 {
        self.upcase.get(u as usize).copied().unwrap_or(u)
    }

    fn entry_set(&self, name: &str, attr: u16, first: u64, size: u64) -> Vec<u8> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let name_entries = units.len().div_ceil(15);
        let mut set = vec![0u8; 32 * (2 + name_entries)];
        set[0] = 0x85;
        set[1] = (1 + name_entries) as u8;
        set[4..6].copy_from_slice(&attr.to_le_bytes());
        let ts: u32 = (46 << 25) | (12 << 21) | (21 << 16) | (12 << 11); // 2026-12-21 12:00
        for o in [8, 12, 16] {
            set[o..o + 4].copy_from_slice(&ts.to_le_bytes());
        }
        set[32] = 0xC0;
        set[33] = 0x03; // AllocationPossible | NoFatChain
        set[35] = units.len() as u8;
        let upper: Vec<u8> = units.iter().flat_map(|&u| self.upper(u).to_le_bytes()).collect();
        set[36..38].copy_from_slice(&hash16(&upper).to_le_bytes());
        set[40..48].copy_from_slice(&size.to_le_bytes());
        set[52..56].copy_from_slice(&(first as u32).to_le_bytes());
        set[56..64].copy_from_slice(&size.to_le_bytes());
        for (i, chunk) in units.chunks(15).enumerate() {
            let o = 64 + i * 32;
            set[o] = 0xC1;
            for (j, u) in chunk.iter().enumerate() {
                set[o + 2 + j * 2..o + 4 + j * 2].copy_from_slice(&u.to_le_bytes());
            }
        }
        let mut sum = 0u16;
        for (i, &b) in set.iter().enumerate() {
            if i == 2 || i == 3 {
                continue;
            }
            sum = ((sum << 15) | (sum >> 1)).wrapping_add(b as u16);
        }
        set[2..4].copy_from_slice(&sum.to_le_bytes());
        set
    }

    /// Append an entry set to directory `dir_cluster` (single-cluster directories only).
    fn append(&mut self, dir_cluster: u64, set: &[u8]) -> io::Result<()> {
        let mut raw = self.read_cluster(dir_cluster)?;
        let mut i = 0;
        while i < raw.len() && raw[i] != 0 {
            i += 32;
        }
        if i + set.len() > raw.len() {
            return Err(io::Error::other("directory full"));
        }
        raw[i..i + set.len()].copy_from_slice(set);
        let off = self.cluster_off(dir_cluster);
        self.dev.seek(SeekFrom::Start(off))?;
        self.dev.write_all(&raw)
    }

    /// Find or create the directory chain for `parts`, returning its cluster.
    fn ensure_dir(&mut self, parts: &[&str]) -> io::Result<u64> {
        let mut cur = self.root;
        for name in parts {
            let raw = self.read_cluster(cur)?;
            let mut found = None;
            let mut i = 0;
            while i + 32 <= raw.len() && raw[i] != 0 {
                if raw[i] == 0x85 && raw[i + 4] & 0x10 != 0 {
                    let n = raw[i + 1] as usize;
                    let units: Vec<u16> = (0..n - 1)
                        .flat_map(|k| (0..15).map(move |j| (k, j)))
                        .map(|(k, j)| u16::from_le_bytes(raw[i + 64 + k * 32 + 2 + j * 2..i + 64 + k * 32 + 4 + j * 2].try_into().unwrap()))
                        .take(raw[i + 35] as usize)
                        .collect();
                    if String::from_utf16_lossy(&units).eq_ignore_ascii_case(name) {
                        found = Some(u32::from_le_bytes(raw[i + 52..i + 56].try_into().unwrap()) as u64);
                    }
                }
                i += if matches!(raw[i], 0x85 | 0x05) { 32 * (1 + raw[i + 1] as usize) } else { 32 };
            }
            cur = match found {
                Some(c) => c,
                None => {
                    let c = self.alloc(1)?;
                    let off = self.cluster_off(c);
                    self.dev.seek(SeekFrom::Start(off))?;
                    self.dev.write_all(&vec![0u8; self.cluster_bytes() as usize])?;
                    let set = self.entry_set(name, 0x10, c, self.cluster_bytes());
                    self.append(cur, &set)?;
                    c
                }
            };
        }
        Ok(cur)
    }

    /// Does `path` (a file in the root or in single-cluster sub-folders) exist?
    pub fn file_exists(&mut self, path: &str) -> io::Result<bool> {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let Some((name, dirs)) = parts.split_last() else { return Ok(false) };
        let mut cur = self.root;
        for d in dirs {
            let raw = self.read_cluster(cur)?;
            let mut next = None;
            let mut i = 0;
            while i + 32 <= raw.len() && raw[i] != 0 {
                if raw[i] == 0x85 && raw[i + 4] & 0x10 != 0 && Self::entry_name(&raw, i).eq_ignore_ascii_case(d) {
                    next = Some(u32::from_le_bytes(raw[i + 52..i + 56].try_into().unwrap()) as u64);
                }
                i += if matches!(raw[i], 0x85 | 0x05) { 32 * (1 + raw[i + 1] as usize) } else { 32 };
            }
            match next {
                Some(c) => cur = c,
                None => return Ok(false),
            }
        }
        let raw = self.read_cluster(cur)?;
        let mut i = 0;
        while i + 32 <= raw.len() && raw[i] != 0 {
            if raw[i] == 0x85 && raw[i + 4] & 0x10 == 0 && Self::entry_name(&raw, i).eq_ignore_ascii_case(name) {
                return Ok(true);
            }
            i += if matches!(raw[i], 0x85 | 0x05) { 32 * (1 + raw[i + 1] as usize) } else { 32 };
        }
        Ok(false)
    }

    fn entry_name(raw: &[u8], i: usize) -> String {
        let n = raw[i + 1] as usize;
        if n < 2 {
            return String::new();
        }
        let units: Vec<u16> = (0..n - 1)
            .flat_map(|k| (0..15).map(move |j| (k, j)))
            .map(|(k, j)| u16::from_le_bytes(raw[i + 64 + k * 32 + 2 + j * 2..i + 64 + k * 32 + 4 + j * 2].try_into().unwrap()))
            .take(raw[i + 35] as usize)
            .collect();
        String::from_utf16_lossy(&units)
    }

    /// Delete a file by name from a single-cluster directory (no-op if absent).
    fn remove_file_entry(&mut self, dir_cluster: u64, name: &str) -> io::Result<()> {
        let mut raw = self.read_cluster(dir_cluster)?;
        let mut i = 0;
        while i + 32 <= raw.len() && raw[i] != 0 {
            let n = raw[i + 1] as usize;
            if raw[i] == 0x85 && raw[i + 4] & 0x10 == 0 && n >= 2 {
                let units: Vec<u16> = (0..n - 1)
                    .flat_map(|k| (0..15).map(move |j| (k, j)))
                    .map(|(k, j)| u16::from_le_bytes(raw[i + 64 + k * 32 + 2 + j * 2..i + 64 + k * 32 + 4 + j * 2].try_into().unwrap()))
                    .take(raw[i + 35] as usize)
                    .collect();
                if String::from_utf16_lossy(&units).eq_ignore_ascii_case(name) {
                    let contiguous = raw[i + 33] & 2 != 0;
                    let first = u32::from_le_bytes(raw[i + 52..i + 56].try_into().unwrap()) as u64;
                    let size = u64::from_le_bytes(raw[i + 56..i + 64].try_into().unwrap());
                    for k in 0..=n {
                        raw[i + 32 * k] &= 0x7F;
                    }
                    let off = self.cluster_off(dir_cluster);
                    self.dev.seek(SeekFrom::Start(off))?;
                    self.dev.write_all(&raw)?;
                    if contiguous && first >= 2 && size > 0 {
                        let mut bm = self.bitmap()?;
                        for c in first - 2..first - 2 + size.div_ceil(self.cluster_bytes()) {
                            if (c / 8) as usize >= bm.len() {
                                break;
                            }
                            bm[c as usize / 8] &= !(1 << (c % 8));
                        }
                        let off = self.cluster_off(self.bitmap_first);
                        self.dev.seek(SeekFrom::Start(off))?;
                        self.dev.write_all(&bm)?;
                    }
                    return Ok(());
                }
            }
            i += if matches!(raw[i], 0x85 | 0x05) { 32 * (1 + n) } else { 32 };
        }
        Ok(())
    }

    /// Delete `name` from the root folder, but only if it still holds exactly `contents` (for
    /// taking back a file we put there, without touching one the user has made their own).
    /// Only handles files that fit in one cluster.
    pub fn remove_if_unchanged(&mut self, name: &str, contents: &[u8]) -> io::Result<bool> {
        if contents.len() as u64 > self.cluster_bytes() {
            return Ok(false);
        }
        let raw = self.read_cluster(self.root)?;
        let mut i = 0;
        while i + 32 <= raw.len() && raw[i] != 0 {
            if raw[i] == 0x85 && raw[i + 4] & 0x10 == 0 && Self::entry_name(&raw, i).eq_ignore_ascii_case(name) {
                let first = u32::from_le_bytes(raw[i + 52..i + 56].try_into().unwrap()) as u64;
                let size = u64::from_le_bytes(raw[i + 56..i + 64].try_into().unwrap());
                if size != contents.len() as u64 || first < 2 || self.read_cluster(first)?[..contents.len()] != *contents {
                    return Ok(false);
                }
                let root = self.root;
                self.remove_file_entry(root, name)?;
                self.dev.flush()?;
                return Ok(true);
            }
            i += if matches!(raw[i], 0x85 | 0x05) { 32 * (1 + raw[i + 1] as usize) } else { 32 };
        }
        Ok(false)
    }

    /// Copy a file onto the volume, replacing an existing file of the same name.
    pub fn put_file(&mut self, path: &str, src: &mut impl Read, size: u64) -> io::Result<()> {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let (name, dirs) = parts.split_last().ok_or_else(|| io::Error::other("empty path"))?;
        let dir = self.ensure_dir(dirs)?;
        self.remove_file_entry(dir, name)?;
        let n = size.div_ceil(self.cluster_bytes()).max(1);
        let first = self.alloc(n)?;
        let off = self.cluster_off(first);
        self.dev.seek(SeekFrom::Start(off))?;
        let mut buf = vec![0u8; 4 << 20];
        let mut left = size;
        while left > 0 {
            let k = left.min(buf.len() as u64) as usize;
            src.read_exact(&mut buf[..k])?;
            self.dev.write_all(&buf[..k])?;
            left -= k as u64;
        }
        let set = self.entry_set(name, 0x20, first, size);
        self.append(dir, &set)?;
        self.dev.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repairs_a_short_table() {
        let len = 64 << 20;
        let mut dev = std::io::Cursor::new(vec![0u8; len]);
        format(&mut dev, 0, len as u64, &Format { label: "t", serial: 1, partition_sector: 2048 }).unwrap();
        // Turn it into what early builds wrote: a plain table that stops after the last mapping.
        let short: Vec<u8> = (0..0xFF5Bu32).flat_map(|c| upper(c as u16).to_le_bytes()).collect();
        let mut v = Volume::open(&mut dev, 0).unwrap();
        assert!(!v.repair_upcase().unwrap());
        let mut root = v.read_cluster(v.root).unwrap();
        let first = u32::from_le_bytes(root[84..88].try_into().unwrap()) as u64;
        root[88..96].copy_from_slice(&(short.len() as u64).to_le_bytes());
        let (table_at, root_at) = (v.cluster_off(first), v.cluster_off(v.root));
        v.dev.seek(SeekFrom::Start(table_at)).unwrap();
        v.dev.write_all(&short).unwrap();
        v.dev.seek(SeekFrom::Start(root_at)).unwrap();
        v.dev.write_all(&root).unwrap();

        let mut v = Volume::open(&mut dev, 0).unwrap();
        assert!(v.repair_upcase().unwrap());
        let v = Volume::open(&mut dev, 0).unwrap();
        assert_eq!(v.upcase.len(), 0x10000);
    }

    #[test]
    fn removes_only_an_unchanged_file() {
        let len = 64 << 20;
        let mut dev = std::io::Cursor::new(vec![0u8; len]);
        format(&mut dev, 0, len as u64, &Format { label: "t", serial: 1, partition_sector: 2048 }).unwrap();
        let mut v = Volume::open(&mut dev, 0).unwrap();
        v.put_file("/a.xml", &mut &b"ours"[..], 4).unwrap();
        assert!(!v.remove_if_unchanged("a.xml", b"mine").unwrap());
        assert!(!v.remove_if_unchanged("a.xml", b"ours, edited").unwrap());
        assert!(v.file_exists("/a.xml").unwrap());
        assert!(v.remove_if_unchanged("A.XML", b"ours").unwrap());
        assert!(!v.file_exists("/a.xml").unwrap());
    }

    #[test]
    fn upcase_table_covers_every_unit() {
        let table = expand_upcase(&upcase_table());
        assert_eq!(table.len(), 0x10000);
        assert!(table.iter().enumerate().all(|(i, &u)| u == upper(i as u16)));
        assert_eq!((table['a' as usize], table[0xE9], table[0xFFFF]), ('A' as u16, 0xC9, 0xFFFF));
    }
}
