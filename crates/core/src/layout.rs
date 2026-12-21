//! Partition layout: `[1 MiB gap][ data (exFAT) .......... ][ EFI (FAT32) ]`.
//!
//! The data partition comes first so every OS shows the stick as an ordinary
//! drive; the small boot partition sits at the end, out of the way.

pub const SECTOR: u64 = 512;
pub const MIB: u64 = 1024 * 1024;
const ALIGN_SECTORS: u64 = MIB / SECTOR;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub total_sectors: u64,
    pub data_first: u64,
    pub data_last: u64,
    pub esp_first: u64,
    pub esp_last: u64,
}

impl Layout {
    pub fn data_bytes(&self) -> u64 {
        (self.data_last - self.data_first + 1) * SECTOR
    }
    pub fn esp_bytes(&self) -> u64 {
        (self.esp_last - self.esp_first + 1) * SECTOR
    }
}

/// `reserve_mib` leaves unallocated space at the very end (useful if you want
/// to carve out a persistence partition later).
pub fn compute(total_bytes: u64, esp_mib: u64, reserve_mib: u64) -> Option<Layout> {
    let total_sectors = total_bytes / SECTOR;
    if esp_mib < 33 {
        return None; // FAT32 needs room
    }
    let usable_end = total_sectors.checked_sub(34 + reserve_mib * ALIGN_SECTORS)?; // exclusive-ish, GPT backup lives after
    let esp_end = (usable_end + 1) / ALIGN_SECTORS * ALIGN_SECTORS; // exclusive, aligned
    let esp_first = esp_end.checked_sub(esp_mib * ALIGN_SECTORS)?;
    let data_first = ALIGN_SECTORS;
    if esp_first < data_first + 64 * ALIGN_SECTORS {
        return None; // not enough room for even a tiny data partition
    }
    Some(Layout { total_sectors, data_first, data_last: esp_first - 1, esp_first, esp_last: esp_end - 1 })
}
