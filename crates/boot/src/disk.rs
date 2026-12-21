//! UEFI block devices as `rb_core::Storage`, plus finding the RustyBoot data volume.

use alloc::alloc::{alloc_zeroed, dealloc, Layout};
use alloc::vec::Vec;
use rb_core::exfat::ExFat;
use rb_core::io::{Error, ReadCache, Result, Storage};
use uefi::boot::{self, OpenProtocolAttributes, OpenProtocolParams};
use uefi::proto::device_path::{DevicePath, DeviceSubType, DeviceType};
use uefi::proto::loaded_image::LoadedImage;
use uefi::proto::media::block::BlockIO;
use uefi::Handle;

/// Largest single request we hand to firmware; some USB stacks choke on huge ones.
const CHUNK: usize = 1 << 20;

pub struct BlockDev {
    io: boot::ScopedProtocol<BlockIO>,
    media_id: u32,
    bs: usize,
    len: u64,
    align: usize,
    bounce: *mut u8,
    bounce_layout: Layout,
}

impl BlockDev {
    fn open(h: Handle) -> Option<Self> {
        // GetProtocol: don't disconnect whatever driver already sits on this handle.
        let io = unsafe {
            boot::open_protocol::<BlockIO>(
                OpenProtocolParams { handle: h, agent: boot::image_handle(), controller: None },
                OpenProtocolAttributes::GetProtocol,
            )
        }
        .ok()?;
        let m = io.media();
        if !m.is_media_present() || !m.is_logical_partition() || m.block_size() == 0 {
            return None;
        }
        let bs = m.block_size() as usize;
        let align = (m.io_align() as usize).max(1);
        let layout = Layout::from_size_align(bs.max(4096), align.max(8).next_power_of_two()).ok()?;
        let bounce = unsafe { alloc_zeroed(layout) };
        if bounce.is_null() {
            return None;
        }
        Some(Self { media_id: m.media_id(), bs, len: (m.last_block() + 1) * bs as u64, align, bounce, bounce_layout: layout, io })
    }

    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
        self.io.read_blocks(self.media_id, lba, buf).map_err(|_| Error::Io)
    }
}

impl Drop for BlockDev {
    fn drop(&mut self) {
        unsafe { dealloc(self.bounce, self.bounce_layout) };
    }
}

impl Storage for BlockDev {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        if offset.checked_add(buf.len() as u64).ok_or(Error::Io)? > self.len {
            return Err(Error::Io);
        }
        let bs = self.bs;
        let (mut pos, mut done) = (offset, 0usize);
        while done < buf.len() {
            let lba = pos / bs as u64;
            let skip = (pos % bs as u64) as usize;
            let remaining = buf.len() - done;
            let aligned_dst = (buf[done..].as_ptr() as usize) % self.align == 0;
            if skip == 0 && remaining >= bs && aligned_dst {
                let n = (remaining / bs * bs).min(CHUNK / bs * bs).max(bs);
                self.read_blocks(lba, &mut buf[done..done + n])?;
                done += n;
                pos += n as u64;
            } else {
                // Partial or misaligned: go through the bounce block.
                let bounce = unsafe { core::slice::from_raw_parts_mut(self.bounce, bs) };
                let io = &mut self.io;
                io.read_blocks(self.media_id, lba, bounce).map_err(|_| Error::Io)?;
                let n = (bs - skip).min(remaining);
                buf[done..done + n].copy_from_slice(&bounce[skip..skip + n]);
                done += n;
                pos += n as u64;
            }
        }
        Ok(())
    }
}

pub type Vol = ExFat<ReadCache<BlockDev>>;

static PART_GUID: [core::sync::atomic::AtomicU64; 2] = [core::sync::atomic::AtomicU64::new(0), core::sync::atomic::AtomicU64::new(0)];

static PART_START: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Byte offset of the data partition on its drive (0 if the volume is the whole drive).
pub fn data_partition_start() -> u64 {
    PART_START.load(core::sync::atomic::Ordering::Relaxed)
}

/// GPT unique GUID of the data partition we opened (all zero if unknown). Windows PE uses it to
/// make sure it looks for the ISO on the right drive.
pub fn data_partition_guid() -> [u8; 16] {
    let mut g = [0u8; 16];
    g[..8].copy_from_slice(&PART_GUID[0].load(core::sync::atomic::Ordering::Relaxed).to_le_bytes());
    g[8..].copy_from_slice(&PART_GUID[1].load(core::sync::atomic::Ordering::Relaxed).to_le_bytes());
    g
}

fn remember_partition(h: Handle, block: u64) {
    let mut g = [0u8; 16];
    if let Ok(dp) = unsafe { boot::open_protocol::<DevicePath>(OpenProtocolParams { handle: h, agent: boot::image_handle(), controller: None }, OpenProtocolAttributes::GetProtocol) } {
        for node in dp.node_iter() {
            let d = node.data();
            // Hard drive node: number(4) start(8) size(8) signature(16) mbr type(1) signature type(1); 2 = GPT.
            if node.full_type() == (DeviceType::MEDIA, DeviceSubType::MEDIA_HARD_DRIVE) && d.len() >= 38 {
                let lba = u64::from_le_bytes(d[4..12].try_into().unwrap());
                PART_START.store(lba * block, core::sync::atomic::Ordering::Relaxed);
                if d[37] == 2 {
                    g.copy_from_slice(&d[20..36]);
                }
            }
        }
    }
    PART_GUID[0].store(u64::from_le_bytes(g[..8].try_into().unwrap()), core::sync::atomic::Ordering::Relaxed);
    PART_GUID[1].store(u64::from_le_bytes(g[8..].try_into().unwrap()), core::sync::atomic::Ordering::Relaxed);
}

fn disk_prefix(h: Handle) -> Option<Vec<u8>> {
    let dp = unsafe {
        boot::open_protocol::<DevicePath>(
            OpenProtocolParams { handle: h, agent: boot::image_handle(), controller: None },
            OpenProtocolAttributes::GetProtocol,
        )
    }
    .ok()?;
    let mut out = Vec::new();
    for node in dp.node_iter() {
        if node.full_type() == (DeviceType::MEDIA, DeviceSubType::MEDIA_HARD_DRIVE) {
            break;
        }
        out.extend_from_slice(&[node.device_type().0, node.sub_type().0]);
        out.extend_from_slice(&node.length().to_le_bytes());
        out.extend_from_slice(node.data());
    }
    Some(out)
}

/// Find the exFAT data partition, preferring the one on the disk we booted from.
pub fn find_data_volume() -> Option<Vol> {
    let ours = boot::open_protocol_exclusive::<LoadedImage>(boot::image_handle())
        .ok()
        .and_then(|li| li.device())
        .and_then(disk_prefix);
    let handles = boot::find_handles::<BlockIO>().ok()?;
    let mut fallback: Option<Vol> = None;
    for h in handles {
        let Some(dev) = BlockDev::open(h) else { continue };
        let block = dev.bs as u64;
        let Ok(vol) = ExFat::open(ReadCache::new(dev)) else { continue };
        let same_disk = matches!((&ours, disk_prefix(h)), (Some(a), Some(b)) if *a == b);
        if same_disk {
            remember_partition(h, block);
            return Some(vol);
        }
        if fallback.is_none() && vol.label.eq_ignore_ascii_case(rb_core::DATA_LABEL) {
            remember_partition(h, block);
            fallback = Some(vol);
        }
    }
    fallback
}
