//! GUID Partition Table writer/reader (just what RustyBoot needs).

use crate::io::{le32, le64, Error, Result};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

pub const GUID_ESP: &str = "C12A7328-F81F-11D2-BA4B-00A0C969E8F6";
pub const GUID_BASIC_DATA: &str = "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7";

const ENTRIES: usize = 128;
const ENTRY_SIZE: usize = 128;

#[derive(Debug, Clone)]
pub struct Part {
    pub type_guid: [u8; 16],
    pub guid: [u8; 16],
    pub first_lba: u64,
    pub last_lba: u64,
    pub name: String,
}

pub struct Table {
    pub protective_mbr: [u8; 512],
    pub primary_header: [u8; 512],
    /// 128 entries × 128 bytes (32 sectors), written at LBA 2 and, again, before the backup header.
    pub entries: Vec<u8>,
    pub backup_header: [u8; 512],
}

/// `"C12A7328-F81F-11D2-BA4B-00A0C969E8F6"` → on-disk (mixed-endian) bytes.
pub fn guid(s: &str) -> [u8; 16] {
    let hex: Vec<u8> = s
        .bytes()
        .filter(|b| *b != b'-')
        .map(|b| (b as char).to_digit(16).unwrap_or(0) as u8)
        .collect();
    let mut raw = [0u8; 16];
    for i in 0..16 {
        raw[i] = hex[i * 2] << 4 | hex[i * 2 + 1];
    }
    let mut g = raw;
    g[0..4].copy_from_slice(&[raw[3], raw[2], raw[1], raw[0]]);
    g[4..6].copy_from_slice(&[raw[5], raw[4]]);
    g[6..8].copy_from_slice(&[raw[7], raw[6]]);
    g
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (!(crc & 1)).wrapping_add(1));
        }
    }
    !crc
}

pub fn build(total_sectors: u64, disk_guid: [u8; 16], parts: &[Part]) -> Table {
    assert!(parts.len() <= ENTRIES);
    let mut entries = vec![0u8; ENTRIES * ENTRY_SIZE];
    for (i, p) in parts.iter().enumerate() {
        let e = &mut entries[i * ENTRY_SIZE..(i + 1) * ENTRY_SIZE];
        e[0..16].copy_from_slice(&p.type_guid);
        e[16..32].copy_from_slice(&p.guid);
        e[32..40].copy_from_slice(&p.first_lba.to_le_bytes());
        e[40..48].copy_from_slice(&p.last_lba.to_le_bytes());
        for (j, u) in p.name.encode_utf16().take(36).enumerate() {
            e[56 + j * 2..58 + j * 2].copy_from_slice(&u.to_le_bytes());
        }
    }
    let entries_crc = crc32(&entries);
    let header = |my: u64, alt: u64, table_lba: u64| {
        let mut h = [0u8; 512];
        h[0..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[24..32].copy_from_slice(&my.to_le_bytes());
        h[32..40].copy_from_slice(&alt.to_le_bytes());
        h[40..48].copy_from_slice(&34u64.to_le_bytes());
        h[48..56].copy_from_slice(&(total_sectors - 34).to_le_bytes());
        h[56..72].copy_from_slice(&disk_guid);
        h[72..80].copy_from_slice(&table_lba.to_le_bytes());
        h[80..84].copy_from_slice(&(ENTRIES as u32).to_le_bytes());
        h[84..88].copy_from_slice(&(ENTRY_SIZE as u32).to_le_bytes());
        h[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        let c = crc32(&h[..92]);
        h[16..20].copy_from_slice(&c.to_le_bytes());
        h
    };
    let mut mbr = [0u8; 512];
    // One partition spanning the disk, type 0xEE (GPT protective).
    mbr[446 + 2] = 0x02; // CHS start 0/0/2
    mbr[446 + 4] = 0xEE;
    mbr[446 + 5..446 + 8].copy_from_slice(&[0xFF, 0xFF, 0xFF]);
    mbr[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
    let span = (total_sectors - 1).min(0xFFFF_FFFF) as u32;
    mbr[446 + 12..446 + 16].copy_from_slice(&span.to_le_bytes());
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    Table {
        protective_mbr: mbr,
        primary_header: header(1, total_sectors - 1, 2),
        backup_header: header(total_sectors - 1, 1, total_sectors - 33),
        entries,
    }
}

/// Parse the primary GPT. `first_34_sectors` is LBA 0..34 (17408 bytes).
pub fn parse(first_34_sectors: &[u8]) -> Result<Vec<Part>> {
    if first_34_sectors.len() < 34 * 512 {
        return Err(Error::Corrupt("short GPT read"));
    }
    let h = &first_34_sectors[512..1024];
    if &h[0..8] != b"EFI PART" {
        return Err(Error::Corrupt("no GPT"));
    }
    let n = le32(h, 80) as usize;
    let sz = le32(h, 84) as usize;
    if sz < 128 || n > ENTRIES || le64(h, 72) != 2 {
        return Err(Error::Unsupported("unusual GPT layout"));
    }
    let table = &first_34_sectors[1024..1024 + n * sz];
    if crc32(table) != le32(h, 88) {
        return Err(Error::Corrupt("GPT entry CRC"));
    }
    let mut out = Vec::new();
    for e in table.chunks_exact(sz) {
        if e[0..16] == [0u8; 16] {
            continue;
        }
        let units: Vec<u16> = e[56..128].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
        out.push(Part {
            type_guid: e[0..16].try_into().unwrap(),
            guid: e[16..32].try_into().unwrap(),
            first_lba: le64(e, 32),
            last_lba: le64(e, 40),
            name: char::decode_utf16(units).map(|r| r.unwrap_or('?')).collect(),
        });
    }
    Ok(out)
}
