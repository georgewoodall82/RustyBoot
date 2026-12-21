//! Read-only UDF reader (ECMA-167 / UDF 1.02 - 2.01 with plain partitions).
//!
//! Windows install media is UDF: the ISO9660 side holds a stub README and the
//! real tree (`efi/boot/bootx64.efi`, `sources/boot.wim`, ...) only exists here.

use crate::io::{le16, le32, le64, Error, Result, Storage};
use alloc::string::String;
use alloc::vec::Vec;

const SECTOR: u64 = 2048;

#[derive(Debug, Clone)]
struct Ext {
    file_off: u64,
    /// Byte offset on the device, or `None` for sparse / unrecorded ranges (read as zeros).
    disk_off: Option<u64>,
    len: u64,
}

#[derive(Debug, Clone)]
pub struct Node {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    extents: Vec<Ext>,
    inline: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct DirEnt {
    pub name: String,
    pub is_dir: bool,
    part: u16,
    lbn: u32,
}

pub struct Udf<S: Storage> {
    s: S,
    /// Start sector of the partition behind each partition reference number.
    parts: Vec<u64>,
    root_part: u16,
    root_lbn: u32,
    pub volume_id: String,
}

fn tag_id(b: &[u8]) -> u16 {
    le16(b, 0)
}

/// Recompute a descriptor tag after editing: CRC over bytes `16..end`, then the header checksum.
fn retag(d: &mut [u8], end: usize) {
    let end = end.min(d.len());
    let mut crc = 0u16;
    for &b in &d[16..end] {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { crc << 1 ^ 0x1021 } else { crc << 1 };
        }
    }
    d[8..10].copy_from_slice(&crc.to_le_bytes());
    d[10..12].copy_from_slice(&((end - 16) as u16).to_le_bytes());
    d[4] = 0;
    d[4] = d[..16].iter().fold(0u8, |a, &b| a.wrapping_add(b));
}

fn dstring(b: &[u8]) -> String {
    // Compression id 8 = bytes, 16 = UTF-16BE.
    match b.first() {
        Some(8) => b[1..].iter().map(|&c| c as char).collect(),
        Some(16) => char::decode_utf16(b[1..].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]]))).map(|r| r.unwrap_or('?')).collect(),
        _ => String::new(),
    }
}

impl<S: Storage> Udf<S> {
    pub fn open(mut s: S) -> Result<Self> {
        let mut sec = [0u8; SECTOR as usize];
        // Anchor volume descriptor pointer: sector 256 (or the end of the medium).
        let mut found = None;
        for at in [256u64, s.len() / SECTOR - 257, s.len() / SECTOR - 1] {
            if s.read_at(at * SECTOR, &mut sec).is_ok() && tag_id(&sec) == 2 {
                found = Some((le32(&sec, 20) as u64, le32(&sec, 16) as u64));
                break;
            }
        }
        let (vds_loc, vds_len) = found.ok_or(Error::Corrupt("no UDF anchor"))?;

        // Walk the volume descriptor sequence.
        let mut part_start: Vec<(u16, u64)> = Vec::new();
        let mut maps: Vec<u16> = Vec::new(); // partition number per partition reference
        let mut fsd: Option<(u16, u32)> = None;
        let mut volume_id = String::new();
        let mut bs = SECTOR;
        let mut cur = vds_loc;
        let end = vds_loc + (vds_len / SECTOR).max(1);
        while cur < end {
            s.read_at(cur * SECTOR, &mut sec)?;
            match tag_id(&sec) {
                1 => volume_id = dstring(&sec[24..56]),
                5 => part_start.push((le16(&sec, 22), le32(&sec, 188) as u64)),
                6 => {
                    bs = le32(&sec, 212) as u64;
                    // Logical volume contents use: long_ad of the file set descriptor.
                    fsd = Some((le16(&sec, 248 + 8), le32(&sec, 248 + 4)));
                    let n = le32(&sec, 268) as usize;
                    let mut o = 440;
                    for _ in 0..n {
                        if o + 2 > sec.len() {
                            break;
                        }
                        let (ty, len) = (sec[o], sec[o + 1] as usize);
                        if ty == 1 {
                            maps.push(le16(&sec, o + 4));
                        } else {
                            // Virtual / sparable / metadata partitions (UDF 1.5+): not needed for install media.
                            return Err(Error::Unsupported("UDF partition map type"));
                        }
                        o += len.max(2);
                    }
                }
                8 => break,
                _ => {}
            }
            cur += 1;
        }
        if bs != SECTOR {
            return Err(Error::Unsupported("UDF block size"));
        }
        let parts: Vec<u64> = maps.iter().map(|n| part_start.iter().find(|(p, _)| p == n).map(|x| x.1).unwrap_or(0)).collect();
        let (fpart, flbn) = fsd.ok_or(Error::Corrupt("no UDF logical volume"))?;
        let mut me = Udf { s, parts, root_part: 0, root_lbn: 0, volume_id };
        let off = me.block(fpart, flbn)?;
        me.s.read_at(off, &mut sec)?;
        if tag_id(&sec) != 256 {
            return Err(Error::Corrupt("no UDF file set descriptor"));
        }
        me.root_part = le16(&sec, 400 + 8);
        me.root_lbn = le32(&sec, 400 + 4);
        Ok(me)
    }

    pub fn storage_mut(&mut self) -> &mut S {
        &mut self.s
    }

    fn block(&self, part: u16, lbn: u32) -> Result<u64> {
        let base = *self.parts.get(part as usize).ok_or(Error::Corrupt("bad UDF partition reference"))?;
        Ok((base + lbn as u64) * SECTOR)
    }

    pub fn root(&mut self) -> Result<Node> {
        let mut n = self.node(self.root_part, self.root_lbn)?;
        n.is_dir = true;
        Ok(n)
    }

    fn node(&mut self, part: u16, lbn: u32) -> Result<Node> {
        let mut fe = alloc::vec![0u8; SECTOR as usize];
        let off = self.block(part, lbn)?;
        self.s.read_at(off, &mut fe)?;
        let id = tag_id(&fe);
        let (ad_len_off, ad_off) = match id {
            261 => (172, 176 + le32(&fe, 168) as usize),
            266 => (212, 216 + le32(&fe, 208) as usize),
            _ => return Err(Error::Corrupt("not a UDF file entry")),
        };
        let kind = fe[16 + 11];
        let flags = le16(&fe, 16 + 18);
        let size = le64(&fe, 56);
        let l_ad = le32(&fe, ad_len_off) as usize;
        let ads = fe.get(ad_off..(ad_off + l_ad).min(fe.len())).ok_or(Error::Corrupt("UDF allocation descriptors"))?.to_vec();
        let mut node = Node { name: String::new(), is_dir: kind == 4, size, extents: Vec::new(), inline: None };
        match flags & 7 {
            3 => node.inline = Some(ads),
            0 | 1 => {
                let long = flags & 7 == 1;
                self.collect(&mut node, &ads, long, part)?;
            }
            _ => return Err(Error::Unsupported("UDF allocation type")),
        }
        Ok(node)
    }

    fn collect(&mut self, node: &mut Node, ads: &[u8], long: bool, part: u16) -> Result<()> {
        let step = if long { 16 } else { 8 };
        let mut pos = node.extents.last().map(|e| e.file_off + e.len).unwrap_or(0);
        let mut i = 0;
        while i + step <= ads.len() {
            let raw = le32(ads, i);
            let (kind, len) = ((raw >> 30) as u8, (raw & 0x3FFF_FFFF) as u64);
            if len == 0 {
                break;
            }
            let (p, lbn) = if long { (le16(ads, i + 8), le32(ads, i + 4)) } else { (part, le32(ads, i + 4)) };
            i += step;
            match kind {
                3 => {
                    // Continuation: points at an allocation extent descriptor holding more ADs.
                    let mut b = alloc::vec![0u8; len as usize];
                    let off = self.block(p, lbn)?;
                    self.s.read_at(off, &mut b)?;
                    let l = le32(&b, 20) as usize;
                    let more = b[24..(24 + l).min(b.len())].to_vec();
                    return self.collect(node, &more, long, part);
                }
                0 => {
                    let d = self.block(p, lbn)?;
                    node.extents.push(Ext { file_off: pos, disk_off: Some(d), len });
                }
                _ => node.extents.push(Ext { file_off: pos, disk_off: None, len }),
            }
            pos += len;
        }
        Ok(())
    }

    /// Read part of a file. Returns the number of bytes read (short at end of file).
    pub fn read(&mut self, n: &Node, offset: u64, buf: &mut [u8]) -> Result<usize> {
        if offset >= n.size {
            return Ok(0);
        }
        let want = (buf.len() as u64).min(n.size - offset) as usize;
        if let Some(d) = &n.inline {
            let o = offset as usize;
            let end = (o + want).min(d.len());
            let k = end.saturating_sub(o);
            buf[..k].copy_from_slice(&d[o..end]);
            buf[k..want].fill(0);
            return Ok(want);
        }
        let mut done = 0usize;
        while done < want {
            let pos = offset + done as u64;
            let Some(e) = n.extents.iter().find(|e| pos >= e.file_off && pos < e.file_off + e.len) else {
                buf[done..want].fill(0);
                break;
            };
            let k = ((e.file_off + e.len - pos) as usize).min(want - done);
            match e.disk_off {
                Some(d) => self.s.read_at(d + (pos - e.file_off), &mut buf[done..done + k])?,
                None => buf[done..done + k].fill(0),
            }
            done += k;
        }
        Ok(want)
    }

    pub fn read_all(&mut self, n: &Node, max: u64) -> Result<Vec<u8>> {
        if n.size > max {
            return Err(Error::Unsupported("file too large"));
        }
        let mut v = alloc::vec![0u8; n.size as usize];
        self.read(n, 0, &mut v)?;
        Ok(v)
    }

    /// Entries of a directory (names only; file entries are read on demand).
    pub fn list(&mut self, dir: &Node) -> Result<Vec<DirEnt>> {
        let data = self.read_all(dir, 64 << 20)?;
        let mut out = Vec::new();
        let mut o = 0usize;
        while o + 38 <= data.len() {
            if tag_id(&data[o..]) != 257 {
                break;
            }
            let chars = data[o + 18];
            let l_fi = data[o + 19] as usize;
            let l_iu = le16(&data, o + 36) as usize;
            let total = (38 + l_iu + l_fi + 3) & !3;
            if o + total > data.len() {
                break;
            }
            // 0x04 deleted, 0x08 parent directory
            if chars & 0x0C == 0 && l_fi > 0 {
                let name = dstring(&data[o + 38 + l_iu..o + 38 + l_iu + l_fi]);
                out.push(DirEnt { name, is_dir: chars & 0x02 != 0, part: le16(&data, o + 20 + 8), lbn: le32(&data, o + 20 + 4) });
            }
            o += total;
        }
        Ok(out)
    }

    pub fn open_ent(&mut self, e: &DirEnt) -> Result<Node> {
        let mut n = self.node(e.part, e.lbn)?;
        n.name = e.name.clone();
        n.is_dir = e.is_dir;
        Ok(n)
    }

    /// Look up one name (case-insensitive) in a directory.
    pub fn lookup(&mut self, dir: &Node, name: &str) -> Result<Node> {
        let list = self.list(dir)?;
        let e = list.iter().find(|e| e.name.eq_ignore_ascii_case(name)).ok_or(Error::NotFound)?;
        self.open_ent(e)
    }

    /// Resolve a `/` or `\` separated path from the root.
    pub fn find(&mut self, path: &str) -> Result<Node> {
        let mut cur = self.root()?;
        for part in path.split(|c| c == '/' || c == '\\').filter(|p| !p.is_empty() && *p != ".") {
            if !cur.is_dir {
                return Err(Error::NotFound);
            }
            cur = self.lookup(&cur, part)?;
        }
        Ok(cur)
    }

    pub fn exists(&mut self, path: &str) -> bool {
        self.find(path).is_ok()
    }

    /// Replacement sectors that make the file at `path` consist of `new_len` bytes starting at
    /// `new_sector`, which may be past the end of the disc (the partition is extended to cover it).
    pub fn relocate(&mut self, path: &str, new_sector: u64, new_len: u64) -> Result<Vec<(u64, Vec<u8>)>> {
        let (dirs, name) = path.rsplit_once('/').ok_or(Error::NotFound)?;
        let dir = self.find(dirs)?;
        let ent = self.list(&dir)?.into_iter().find(|e| e.name.eq_ignore_ascii_case(name)).ok_or(Error::NotFound)?;
        let start = *self.parts.get(ent.part as usize).ok_or(Error::Corrupt("bad UDF partition reference"))?;
        let at = start + ent.lbn as u64;
        let lbn = new_sector.checked_sub(start).and_then(|l| u32::try_from(l).ok()).ok_or(Error::Unsupported("UDF file position"))?;
        // One short allocation descriptor covers just under 1 GiB.
        let len = u32::try_from(new_len).ok().filter(|&l| l < 0x3FFF_F800).ok_or(Error::Unsupported("file too large"))?;

        let mut fe = alloc::vec![0u8; SECTOR as usize];
        self.s.read_at(at * SECTOR, &mut fe)?;
        let (ea_at, ad_base, recorded_at) = match tag_id(&fe) {
            261 => (168, 176, 64),
            266 => (208, 216, 72),
            _ => return Err(Error::Corrupt("not a UDF file entry")),
        };
        let ad = ad_base + le32(&fe, ea_at) as usize;
        if ad + 8 > fe.len() {
            return Err(Error::Corrupt("UDF allocation descriptors"));
        }
        fe[34] &= !7; // short allocation descriptors
        fe[56..64].copy_from_slice(&new_len.to_le_bytes());
        if recorded_at == 72 {
            fe[64..72].copy_from_slice(&new_len.to_le_bytes()); // object size
        }
        fe[recorded_at..recorded_at + 8].copy_from_slice(&new_len.div_ceil(SECTOR).to_le_bytes());
        fe[ea_at + 4..ea_at + 8].copy_from_slice(&8u32.to_le_bytes());
        fe[ad..].fill(0);
        fe[ad..ad + 4].copy_from_slice(&len.to_le_bytes());
        fe[ad + 4..ad + 8].copy_from_slice(&lbn.to_le_bytes());
        retag(&mut fe, ad + 8);
        let mut out = alloc::vec![(at, fe)];

        // Both copies of the partition descriptor.
        let mut anchor = alloc::vec![0u8; SECTOR as usize];
        self.s.read_at(256 * SECTOR, &mut anchor)?;
        if tag_id(&anchor) != 2 {
            return Err(Error::Unsupported("UDF without an anchor at sector 256"));
        }
        let end = new_sector + new_len.div_ceil(SECTOR) - start;
        for (l, loc) in [(16, 20), (24, 28)] {
            let first = le32(&anchor, loc) as u64;
            for s in first..first + (le32(&anchor, l) as u64 / SECTOR).min(64) {
                let mut pd = alloc::vec![0u8; SECTOR as usize];
                if self.s.read_at(s * SECTOR, &mut pd).is_err() {
                    break;
                }
                if tag_id(&pd) == 5 && le32(&pd, 188) as u64 == start {
                    let n = (le32(&pd, 192) as u64).max(end) as u32;
                    pd[192..196].copy_from_slice(&n.to_le_bytes());
                    let crc_end = 16 + le16(&pd, 10) as usize;
                    retag(&mut pd, crc_end);
                    out.push((s, pd));
                }
            }
        }
        Ok(out)
    }
}
