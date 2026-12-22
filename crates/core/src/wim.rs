//! Adding files to one image of a `.wim` (`boot.wim`) without rewriting it.
//!
//! New file contents, a new copy of the image's directory tree and a new lookup table are
//! appended after the original bytes and the header is pointed at them; everything already in
//! the file stays where it is. Appended resources are stored uncompressed, which Windows' boot
//! loader accepts inside a compressed archive (the same trick `wimboot` uses).
//!
//! The only thing that has to be decompressed is the directory tree, so this carries a
//! decoder for the WIM flavour of LZX (what `boot.wim` uses).

use crate::io::{le16, le32, le64, Error, Result, Storage};
use alloc::string::String;
use alloc::vec::Vec;

pub const HEADER_LEN: usize = 208;
const CHUNK: usize = 32768;

const RES_METADATA: u8 = 0x02;
const RES_COMPRESSED: u8 = 0x04;
const RES_SPANNED_OR_SOLID: u8 = 0x18;

const FLAG_COMPRESSED: u32 = 0x2;
const FLAG_LZX: u32 = 0x0004_0000;

/// What the modified archive looks like: `header`, then the original from byte
/// [`HEADER_LEN`] to `base_len`, then `tail`.
pub struct Patch {
    pub header: [u8; HEADER_LEN],
    pub base_len: u64,
    pub tail: Vec<u8>,
}

impl Patch {
    pub fn len(&self) -> u64 {
        self.base_len + self.tail.len() as u64
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Clone, Copy)]
struct Res {
    size: u64,
    flags: u8,
    offset: u64,
    original: u64,
}

impl Res {
    fn parse(b: &[u8]) -> Res {
        let q = le64(b, 0);
        Res { size: q & 0x00FF_FFFF_FFFF_FFFF, flags: (q >> 56) as u8, offset: le64(b, 8), original: le64(b, 16) }
    }
    fn write(&self, b: &mut [u8]) {
        b[..8].copy_from_slice(&(self.size | (self.flags as u64) << 56).to_le_bytes());
        b[8..16].copy_from_slice(&self.offset.to_le_bytes());
        b[16..24].copy_from_slice(&self.original.to_le_bytes());
    }
}

fn read_resource<S: Storage>(s: &mut S, r: Res, compression: u32) -> Result<Vec<u8>> {
    if r.flags & RES_SPANNED_OR_SOLID != 0 {
        return Err(Error::Unsupported("split or solid WIM"));
    }
    if r.original > 256 << 20 || r.size > 256 << 20 {
        return Err(Error::Unsupported("WIM resource too large"));
    }
    let mut raw = alloc::vec![0u8; r.size as usize];
    s.read_at(r.offset, &mut raw)?;
    if r.flags & RES_COMPRESSED == 0 {
        return Ok(raw);
    }
    if compression & FLAG_LZX == 0 {
        return Err(Error::Unsupported("WIM compression other than LZX"));
    }
    let total = r.original as usize;
    let chunks = total.div_ceil(CHUNK);
    let table = chunks.saturating_sub(1) * 4;
    if table > raw.len() {
        return Err(Error::Corrupt("WIM chunk table"));
    }
    let start_of = |i: usize| if i == 0 { 0 } else { le32(&raw, (i - 1) * 4) as usize };
    let mut out = Vec::with_capacity(total);
    for i in 0..chunks {
        let from = table + start_of(i);
        let to = if i + 1 == chunks { raw.len() } else { table + start_of(i + 1) };
        let data = raw.get(from..to).ok_or(Error::Corrupt("WIM chunk offsets"))?;
        let want = CHUNK.min(total - i * CHUNK);
        if data.len() == want {
            out.extend_from_slice(data);
        } else {
            lzx_chunk(data, want, &mut out)?;
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- LZX

struct Bits<'a> {
    d: &'a [u8],
    p: usize,
    buf: u64,
    n: u32,
}

impl Bits<'_> {
    fn ensure(&mut self, k: u32) {
        while self.n < k {
            let lo = self.d.get(self.p).copied().unwrap_or(0) as u64;
            let hi = self.d.get(self.p + 1).copied().unwrap_or(0) as u64;
            self.p += 2;
            self.buf |= (hi << 8 | lo) << (48 - self.n);
            self.n += 16;
        }
    }
    fn read(&mut self, k: u32) -> u32 {
        if k == 0 {
            return 0;
        }
        self.ensure(k);
        let r = (self.buf >> (64 - k)) as u32;
        self.buf <<= k;
        self.n -= k;
        r
    }
}

/// Canonical Huffman code, codes up to 16 bits.
struct Huff {
    count: [u16; 17],
    symbols: Vec<u16>,
}

impl Huff {
    fn new(lens: &[u8]) -> Huff {
        let mut count = [0u16; 17];
        for &l in lens {
            count[l as usize] += 1;
        }
        count[0] = 0;
        let mut at = [0usize; 17];
        for l in 1..17 {
            at[l] = at[l - 1] + count[l - 1] as usize;
        }
        let mut symbols = alloc::vec![0u16; lens.iter().filter(|&&l| l > 0).count()];
        for (sym, &l) in lens.iter().enumerate() {
            if l > 0 {
                symbols[at[l as usize]] = sym as u16;
                at[l as usize] += 1;
            }
        }
        Huff { count, symbols }
    }

    fn decode(&self, b: &mut Bits) -> Result<usize> {
        let (mut code, mut first, mut index) = (0u32, 0u32, 0u32);
        for len in 1..17 {
            code |= b.read(1);
            let n = self.count[len] as u32;
            if code.wrapping_sub(first) < n {
                return self.symbols.get((index + code - first) as usize).map(|&s| s as usize).ok_or(Error::Corrupt("LZX code"));
            }
            index += n;
            first = (first + n) << 1;
            code <<= 1;
        }
        Err(Error::Corrupt("LZX code"))
    }
}

/// Code lengths, sent as differences from the previous block's using a small "pretree".
fn read_lens(b: &mut Bits, lens: &mut [u8]) -> Result<()> {
    let mut pre = [0u8; 20];
    for l in pre.iter_mut() {
        *l = b.read(4) as u8;
    }
    let pre = Huff::new(&pre);
    let mut i = 0;
    while i < lens.len() {
        let z = pre.decode(b)?;
        let (value, run) = match z {
            17 => (0, 4 + b.read(4) as usize),
            18 => (0, 20 + b.read(5) as usize),
            19 => {
                let run = 4 + b.read(1) as usize;
                let z = pre.decode(b)?;
                if z > 16 {
                    return Err(Error::Corrupt("LZX lengths"));
                }
                (((lens[i] as usize + 17 - z) % 17) as u8, run)
            }
            _ => (((lens[i] as usize + 17 - z) % 17) as u8, 1),
        };
        let end = (i + run).min(lens.len());
        lens[i..end].fill(value);
        i = end;
    }
    Ok(())
}

/// Decompress one 32 KiB (or shorter, last) chunk and append it to `out`.
fn lzx_chunk(data: &[u8], want: usize, out: &mut Vec<u8>) -> Result<()> {
    const SLOTS: usize = 30;
    const MAIN: usize = 256 + SLOTS * 8;
    let base_out = out.len();
    let mut b = Bits { d: data, p: 0, buf: 0, n: 0 };
    let mut main = [0u8; MAIN];
    let mut length = [0u8; 249];
    let mut r = [1usize; 3];
    let extra = |slot: usize| if slot < 4 { 0 } else { slot as u32 / 2 - 1 };
    let mut position = [0usize; SLOTS];
    for i in 1..SLOTS {
        position[i] = position[i - 1] + (1 << extra(i - 1));
    }
    while out.len() - base_out < want {
        let kind = b.read(3);
        let size = if b.read(1) == 1 { CHUNK } else { b.read(16) as usize };
        let end = (out.len() - base_out + size).min(want);
        if size == 0 {
            return Err(Error::Corrupt("LZX block size"));
        }
        match kind {
            1 | 2 => {
                let aligned = (kind == 2).then(|| {
                    let mut l = [0u8; 8];
                    for x in l.iter_mut() {
                        *x = b.read(3) as u8;
                    }
                    Huff::new(&l)
                });
                read_lens(&mut b, &mut main[..256])?;
                read_lens(&mut b, &mut main[256..])?;
                read_lens(&mut b, &mut length)?;
                let main_tree = Huff::new(&main);
                let len_tree = Huff::new(&length);
                while out.len() - base_out < end {
                    let sym = main_tree.decode(&mut b)?;
                    if sym < 256 {
                        out.push(sym as u8);
                        continue;
                    }
                    let (slot, mut len) = ((sym - 256) >> 3, (sym - 256) & 7);
                    if len == 7 {
                        len += len_tree.decode(&mut b)?;
                    }
                    len += 2;
                    let offset = match slot {
                        0 => r[0],
                        1 | 2 => {
                            let o = r[slot];
                            r[slot] = r[0];
                            r[0] = o;
                            o
                        }
                        _ => {
                            let e = extra(slot);
                            let rest = match &aligned {
                                Some(a) if e >= 3 => {
                                    let high = (b.read(e - 3) as usize) << 3;
                                    high + a.decode(&mut b)?
                                }
                                _ => b.read(e) as usize,
                            };
                            let o = position[slot] + rest - 2;
                            r = [o, r[0], r[1]];
                            o
                        }
                    };
                    if offset == 0 || offset > out.len() - base_out {
                        return Err(Error::Corrupt("LZX match offset"));
                    }
                    for _ in 0..len {
                        let c = out[out.len() - offset];
                        out.push(c);
                    }
                }
            }
            3 => {
                // Uncompressed: realign to 16 bits (a whole word is skipped if already aligned).
                b.ensure(16);
                if b.n > 16 {
                    b.p -= 2;
                }
                b.n = 0;
                b.buf = 0;
                let head = data.get(b.p..b.p + 12).ok_or(Error::Corrupt("LZX block"))?;
                r = [le32(head, 0) as usize, le32(head, 4) as usize, le32(head, 8) as usize];
                b.p += 12;
                let n = end - (out.len() - base_out);
                out.extend_from_slice(data.get(b.p..b.p + n).ok_or(Error::Corrupt("LZX block"))?);
                b.p += n + (size & 1);
            }
            _ => return Err(Error::Corrupt("LZX block type")),
        }
    }
    if out.len() - base_out != want {
        return Err(Error::Corrupt("LZX chunk length"));
    }
    undo_call_translation(&mut out[base_out..]);
    Ok(())
}

/// The compressor turns x86 CALL targets into absolute ones; turn them back.
fn undo_call_translation(d: &mut [u8]) {
    const SIZE: i32 = 12_000_000;
    let mut i = 0;
    while i + 10 < d.len() {
        if d[i] != 0xE8 {
            i += 1;
            continue;
        }
        let abs = le32(d, i + 1) as i32;
        let here = i as i32;
        let rel = if abs >= 0 { (abs < SIZE).then(|| abs - here) } else { (abs >= -here).then(|| abs + SIZE) };
        if let Some(rel) = rel {
            d[i + 1..i + 5].copy_from_slice(&rel.to_le_bytes());
        }
        i += 5;
    }
}

// ---------------------------------------------------------------- SHA-1

pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut block = |b: &[u8]| {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(word);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    };
    let mut chunks = data.chunks_exact(64);
    for c in chunks.by_ref() {
        block(c);
    }
    let rest = chunks.remainder();
    let mut last = [0u8; 128];
    last[..rest.len()].copy_from_slice(rest);
    last[rest.len()] = 0x80;
    let n = if rest.len() < 56 { 64 } else { 128 };
    last[n - 8..n].copy_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    for c in last[..n].chunks_exact(64) {
        block(c);
    }
    let mut out = [0u8; 20];
    for (o, v) in out.chunks_exact_mut(4).zip(h) {
        o.copy_from_slice(&v.to_be_bytes());
    }
    out
}

// ---------------------------------------------------------------- directory tree

const DENTRY_FIXED: usize = 102;
const ATTR_DIRECTORY: u32 = 0x10;
const ATTR_ARCHIVE: u32 = 0x20;

fn align8(n: usize) -> usize {
    (n + 7) & !7
}

/// Offsets and lengths (including alternate stream records) of the entries of one directory.
fn entries(md: &[u8], mut at: usize) -> Result<Vec<(usize, usize)>> {
    let mut out = Vec::new();
    if at == 0 {
        return Ok(out);
    }
    let bad = Error::Corrupt("WIM directory tree");
    loop {
        if at + 8 > md.len() {
            return Err(bad);
        }
        let len = le64(md, at) as usize;
        if len < DENTRY_FIXED {
            return Ok(out);
        }
        if len > md.len() - at || out.len() > 100_000 {
            return Err(bad);
        }
        let mut end = at + align8(len);
        for _ in 0..le16(md, at + 96) {
            if end + 8 > md.len() {
                return Err(bad);
            }
            let l = le64(md, end) as usize;
            if l < 8 || l > md.len() - end {
                return Err(bad);
            }
            end += align8(l);
        }
        out.push((at, end - at));
        at = end;
    }
}

/// One file or directory: its on-disk record (with stream records) and, for directories, what's in it.
struct Node {
    raw: Vec<u8>,
    children: Option<Vec<Node>>,
}

impl Node {
    fn name(&self) -> String {
        let n = le16(&self.raw, 100) as usize;
        let b = self.raw.get(DENTRY_FIXED..DENTRY_FIXED + n).unwrap_or(&[]);
        char::decode_utf16(b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]))).map(|r| r.unwrap_or('?')).collect()
    }
}

fn parse(md: &[u8], list: usize, depth: u32, count: &mut usize) -> Result<Vec<Node>> {
    let mut out = Vec::new();
    for (at, len) in entries(md, list)? {
        *count += 1;
        if depth > 64 || *count > 500_000 {
            return Err(Error::Corrupt("WIM directory tree"));
        }
        let sub = le64(md, at + 16) as usize;
        let children = if sub != 0 && le32(md, at + 8) & ATTR_DIRECTORY != 0 { Some(parse(md, sub, depth + 1, count)?) } else { None };
        out.push(Node { raw: md[at..at + len].to_vec(), children });
    }
    Ok(out)
}

/// Lay a directory's records out at the end of `out`, then those of its subdirectories.
fn serialize(out: &mut Vec<u8>, parent: usize, children: &[Node]) {
    let list = out.len();
    out[parent + 16..parent + 24].copy_from_slice(&(list as u64).to_le_bytes());
    let mut at = Vec::with_capacity(children.len());
    for c in children {
        at.push(out.len());
        out.extend_from_slice(&c.raw);
        out.resize(align8(out.len()), 0);
    }
    out.extend_from_slice(&[0; 8]);
    for (c, at) in children.iter().zip(at) {
        if let Some(sub) = &c.children {
            serialize(out, at, sub);
        }
    }
}

fn dentry(name: &str, attributes: u32, times: &[u8], hash: &[u8; 20]) -> Vec<u8> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let len = align8(DENTRY_FIXED + units.len() * 2 + 2);
    let mut d = alloc::vec![0u8; len];
    d[..8].copy_from_slice(&(len as u64).to_le_bytes());
    d[8..12].copy_from_slice(&attributes.to_le_bytes());
    d[12..16].copy_from_slice(&u32::MAX.to_le_bytes()); // no security descriptor
    d[40..64].copy_from_slice(times);
    d[64..84].copy_from_slice(hash);
    d[100..102].copy_from_slice(&((units.len() * 2) as u16).to_le_bytes());
    for (i, u) in units.iter().enumerate() {
        d[DENTRY_FIXED + i * 2..DENTRY_FIXED + i * 2 + 2].copy_from_slice(&u.to_le_bytes());
    }
    d
}

/// Put the file `path` (parts) into a directory, replacing one of the same name.
fn add(dir: &mut Vec<Node>, path: &[&str], times: &[u8; 24], hash: &[u8; 20]) -> Result<()> {
    let (name, rest) = path.split_first().ok_or(Error::Corrupt("empty path"))?;
    let existing = dir.iter().position(|n| n.name().eq_ignore_ascii_case(name));
    if rest.is_empty() {
        let node = Node { raw: dentry(name, ATTR_ARCHIVE, times, hash), children: None };
        match existing {
            Some(i) => dir[i] = node,
            None => dir.push(node),
        }
        return Ok(());
    }
    let i = existing.unwrap_or_else(|| {
        dir.push(Node { raw: dentry(name, ATTR_DIRECTORY, times, &[0; 20]), children: Some(Vec::new()) });
        dir.len() - 1
    });
    let children = dir[i].children.as_mut().ok_or(Error::Corrupt("a file is in the way"))?;
    add(children, rest, times, hash)
}

// ---------------------------------------------------------------- reading

/// The boot image of an archive, opened up.
struct Image {
    header: [u8; HEADER_LEN],
    compression: u32,
    table: Vec<u8>,
    /// Where the image's metadata is listed in `table`.
    metadata_entry: usize,
    md: Vec<u8>,
    root: usize,
    tree: Vec<Node>,
    /// The lookup table's own header entry, and whether the image is the one marked as bootable.
    lookup: Res,
    is_boot: bool,
}

fn open_image<S: Storage>(wim: &mut S) -> Result<Image> {
    let mut header = [0u8; HEADER_LEN];
    wim.read_at(0, &mut header)?;
    if &header[..8] != b"MSWIM\0\0\0" {
        return Err(Error::Corrupt("not a WIM file"));
    }
    let flags = le32(&header, 16);
    let compression = if flags & FLAG_COMPRESSED != 0 { flags } else { 0 };
    if le16(&header, 40) != 1 || le16(&header, 42) != 1 {
        return Err(Error::Unsupported("split WIM"));
    }
    let images = le32(&header, 44);
    let boot = le32(&header, 120);
    let target = if boot != 0 { boot } else { images.min(2) };

    let lookup = Res::parse(&header[48..72]);
    let table = read_resource(wim, lookup, compression)?;
    let metadata_entry = table
        .chunks_exact(50)
        .enumerate()
        .filter(|(_, e)| e[7] & RES_METADATA != 0)
        .nth(target.saturating_sub(1) as usize)
        .map(|(i, _)| i * 50)
        .ok_or(Error::Corrupt("WIM has no such image"))?;
    let md = read_resource(wim, Res::parse(&table[metadata_entry..]), compression)?;
    if md.len() < 8 {
        return Err(Error::Corrupt("WIM metadata"));
    }
    let root = align8((le32(&md, 0) as usize).max(8));
    if root + DENTRY_FIXED > md.len() {
        return Err(Error::Corrupt("WIM metadata"));
    }
    let tree = parse(&md, le64(&md, root + 16) as usize, 0, &mut 0)?;

    Ok(Image { header, compression, table, metadata_entry, md, root, tree, lookup, is_boot: target == boot })
}

/// The contents of `path` (`/`-separated, from the image root) in the boot image, if it's there.
/// Nothing but the directory tree is decompressed unless `contents` is set.
pub fn lookup<S: Storage>(wim: &mut S, path: &str, contents: bool) -> Result<Option<Vec<u8>>> {
    let img = open_image(wim)?;
    let mut dir = &img.tree;
    let mut parts = path.split('/').filter(|p| !p.is_empty()).peekable();
    while let Some(part) = parts.next() {
        let Some(node) = dir.iter().find(|n| n.name().eq_ignore_ascii_case(part)) else { return Ok(None) };
        if parts.peek().is_some() {
            let Some(children) = &node.children else { return Ok(None) };
            dir = children;
            continue;
        }
        let hash = &node.raw[64..84];
        if !contents || hash.iter().all(|&b| b == 0) {
            return Ok(Some(Vec::new()));
        }
        let entry = img.table.chunks_exact(50).find(|e| e[30..50] == *hash).ok_or(Error::Corrupt("WIM file without contents"))?;
        return read_resource(wim, Res::parse(entry), img.compression).map(Some);
    }
    Ok(None)
}

// ---------------------------------------------------------------- putting it together

/// Add `files` (`/`-separated paths from the image root, and their contents) to the boot image.
pub fn inject<S: Storage>(wim: &mut S, files: &[(String, Vec<u8>)]) -> Result<Patch> {
    let Image { mut header, mut table, metadata_entry, mut md, root, mut tree, lookup, is_boot, .. } = open_image(wim)?;
    let mut times = [0u8; 24];
    times.copy_from_slice(&md[root + 40..root + 64]);

    let base_len = wim.len();
    let mut tail = Vec::new();
    for (path, data) in files {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let hash = if data.is_empty() { [0; 20] } else { sha1(data) };
        add(&mut tree, &parts, &times, &hash)?;
        if data.is_empty() {
            continue;
        }
        // Content that's already in the archive is shared, with one more reference.
        if let Some(at) = table.chunks_exact(50).position(|e| e[30..50] == hash) {
            let at = at * 50 + 26;
            let n = le32(&table, at) + 1;
            table[at..at + 4].copy_from_slice(&n.to_le_bytes());
            continue;
        }
        let res = Res { size: data.len() as u64, flags: 0, offset: base_len + tail.len() as u64, original: data.len() as u64 };
        let mut e = [0u8; 50];
        res.write(&mut e[..24]);
        e[24..26].copy_from_slice(&1u16.to_le_bytes());
        e[26..30].copy_from_slice(&1u32.to_le_bytes());
        e[30..50].copy_from_slice(&hash);
        table.extend_from_slice(&e);
        tail.extend_from_slice(data);
        tail.resize(align8(tail.len()), 0);
    }

    // The security data and the root entry stay; everything below is laid out afresh.
    let root_len = le64(&md, root) as usize;
    if root_len < DENTRY_FIXED || root_len > md.len() - root {
        return Err(Error::Corrupt("WIM metadata"));
    }
    md.truncate(root + align8(root_len));
    md.extend_from_slice(&[0; 8]);
    serialize(&mut md, root, &tree);

    let md_res = Res { size: md.len() as u64, flags: RES_METADATA, offset: base_len + tail.len() as u64, original: md.len() as u64 };
    md_res.write(&mut table[metadata_entry..metadata_entry + 24]);
    table[metadata_entry + 30..metadata_entry + 50].copy_from_slice(&sha1(&md));
    tail.extend_from_slice(&md);
    tail.resize(align8(tail.len()), 0);

    let table_res = Res { size: table.len() as u64, flags: lookup.flags & !RES_COMPRESSED, offset: base_len + tail.len() as u64, original: table.len() as u64 };
    tail.extend_from_slice(&table);

    table_res.write(&mut header[48..72]);
    if is_boot {
        md_res.write(&mut header[96..120]);
    }
    header[124..148].fill(0); // the integrity table no longer matches
    Ok(Patch { header, base_len, tail })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_vectors() {
        let hex = |d: &[u8]| sha1(d).iter().map(|b| alloc::format!("{b:02x}")).collect::<String>();
        assert_eq!(hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(hex(&[b'a'; 1000]), "291e9a6c66994949b57ba5e650361e98fc36b1ba");
    }
}
