//! Booting Windows install media (and other images with their own EFI loader) straight from
//! the ISO file.
//!
//! The ISO is presented to the firmware as an optical disc (a read-only BlockIO with a vendor
//! device path). The firmware's own drivers (El Torito, UDF, FAT) then build the same children a
//! real DVD would have, and the image's boot manager is started from the El Torito child exactly
//! as on a disc. Nothing is extracted.
//!
//! Windows PE can't see the ISO afterwards, so the path of the ISO is left in a firmware
//! variable for `rbmount.exe` (see `crates/winhelper`), which attaches the ISO as a DVD drive.
//! For install media the helper is added to `boot.wim` on the virtual disc, along with a
//! `winpeshl.ini` that runs it before Setup (see `rb_core::inject`).
//!
//! Windows 7-era Setup also gets ImDisk and the drivers in the stick's `\drivers\windows7`
//! folder that way, because Windows 7 can't see a USB 3 stick, or an NVMe disk, without them.

use crate::disk::Vol;
use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::ffi::c_void;
use core::sync::atomic::{AtomicPtr, Ordering};
use rb_core::exfat::{DirEntry, FileStorage};
use rb_core::inject::{self, PatchedDisc};
use rb_core::io::ReadCache;
use rb_core::iso9660::Iso;
use rb_core::udf::Udf;
use rb_core::Storage;
use uefi::boot::{self, LoadImageSource};
use uefi::proto::device_path::DevicePath;
use uefi::runtime::{VariableAttributes, VariableVendor};
use uefi::{cstr16, Guid, Status};
use uefi_raw::protocol::block::{BlockIoMedia, BlockIoProtocol};
use uefi_raw::protocol::device_path::DevicePathProtocol;

type Store = ReadCache<FileStorage<'static, ReadCache<crate::disk::BlockDev>>>;

struct Disc {
    store: Box<dyn Storage>,
}

static DISC: AtomicPtr<Disc> = AtomicPtr::new(core::ptr::null_mut());

fn disc() -> &'static mut Disc {
    unsafe { &mut *DISC.load(Ordering::Relaxed) }
}

static BLOCK_LOGS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

unsafe extern "efiapi" fn bio_reset(_this: *mut BlockIoProtocol, _ext: uefi_raw::Boolean) -> Status {
    Status::SUCCESS
}

unsafe extern "efiapi" fn bio_read(this: *const BlockIoProtocol, media_id: u32, lba: u64, size: usize, buf: *mut c_void) -> Status {
    let media = unsafe { &*(*this).media };
    if media_id != media.media_id {
        return Status::MEDIA_CHANGED;
    }
    if size % 2048 != 0 {
        return Status::BAD_BUFFER_SIZE;
    }
    if lba + (size / 2048) as u64 > media.last_block + 1 {
        return Status::INVALID_PARAMETER;
    }
    if BLOCK_LOGS.fetch_add(1, Ordering::Relaxed) < 8 {
        dlog!("windows: blockio read lba {lba} blocks {}", size / 2048);
    }
    let out = unsafe { core::slice::from_raw_parts_mut(buf.cast::<u8>(), size) };
    match disc().store.read_at(lba * 2048, out) {
        Ok(()) => Status::SUCCESS,
        Err(_) => Status::DEVICE_ERROR,
    }
}

unsafe extern "efiapi" fn bio_write(_this: *mut BlockIoProtocol, _id: u32, _lba: u64, _size: usize, _buf: *const c_void) -> Status {
    Status::WRITE_PROTECTED
}

unsafe extern "efiapi" fn bio_flush(_this: *mut BlockIoProtocol) -> Status {
    Status::SUCCESS
}

/// Vendor media device path { 6f1c3a7e-5c4d-4b8a-9e21-7d0b52a4c9f3 }, without the end node.
/// The same GUID names the firmware variable that tells `rbmount.exe` which ISO to attach.
/// Where the virtual disc claims to live: `PciRoot(0)/Pci(0x1F,2)/Sata(0xF5,0xFFFF,0)`. Windows 7's boot library
/// refuses device paths that don't start with a hardware root, so this looks like a SATA drive on a port
/// no controller has. (The disc is told apart from real drives by this exact prefix.)
const DISC_NODE: [u8; 28] = [
    0x02, 0x01, 0x0c, 0x00, 0xd0, 0x41, 0x03, 0x0a, 0x00, 0x00, 0x00, 0x00, // ACPI PciRoot(0)
    0x01, 0x01, 0x06, 0x00, 0x02, 0x1f, // PCI function 2, device 0x1f
    0x03, 0x12, 0x0a, 0x00, 0xf5, 0x00, 0xff, 0xff, 0x00, 0x00, // SATA port 0xF5, no multiplier, LUN 0
];
const END_NODE: [u8; 4] = [0x7f, 0xff, 0x04, 0x00];
const VARIABLE_GUID: Guid = uefi::guid!("6f1c3a7e-5c4d-4b8a-9e21-7d0b52a4c9f3");

fn ucs2(s: &str, out: &mut Vec<u8>) {
    for u in s.encode_utf16().chain(core::iter::once(0)) {
        out.extend_from_slice(&u.to_le_bytes());
    }
}

/// Folder on the data partition for drivers Windows 7-era Setup doesn't have.
const DRIVERS: &str = "/drivers/windows7";
const DRIVERS_MAX: u64 = 200 << 20;

fn read_file(vol: &mut Vol, e: &DirEntry) -> Option<Vec<u8>> {
    let mut data = alloc::vec![0u8; e.size as usize];
    let mut f = vol.open_file(e).ok()?;
    f.read_at(0, &mut data).ok()?;
    Some(data)
}

/// Gather every file below `dir` as `(path in Windows PE, contents)`.
fn gather(vol: &mut Vol, dir: &DirEntry, prefix: &str, depth: u32, total: &mut u64, out: &mut Vec<(String, Vec<u8>)>) {
    for e in vol.read_dir(dir).unwrap_or_default() {
        let path = alloc::format!("{prefix}/{}", e.name);
        if e.is_dir {
            if depth > 0 {
                gather(vol, &e, &path, depth - 1, total, out);
            }
        } else if *total + e.size <= DRIVERS_MAX {
            if let Some(data) = read_file(vol, &e) {
                *total += e.size;
                out.push((path, data));
            }
        } else {
            dlog!("windows: {path} left out, the drivers folder is too big");
        }
    }
}

/// Files from the stick that go into `boot.wim`.
struct FromStick {
    helper: Option<(String, Vec<u8>)>,
    /// Only for media too old to manage without them.
    legacy: Vec<(String, Vec<u8>)>,
}

fn stick_file(vol: &mut Vol, path: &str) -> Option<(String, Vec<u8>)> {
    let found = vol.find(&alloc::format!("/{path}")).ok().and_then(|e| read_file(vol, &e));
    if found.is_none() {
        dlog!("windows: /{path} is missing from the stick");
    }
    found.map(|data| (path.to_string(), data))
}

fn read_stick(vol: &mut Vol) -> FromStick {
    let helper = stick_file(vol, inject::HELPER);
    let mut legacy = Vec::new();
    for name in ["imdisk/imdisk.sys", "imdisk/imdisk.exe", "imdisk/imdisk.cpl"] {
        legacy.extend(stick_file(vol, &alloc::format!("rustyboot/{name}")));
    }
    if let Ok(dir) = vol.find(DRIVERS) {
        let mut drivers = Vec::new();
        gather(vol, &dir, "$WinPEDriver$", 4, &mut 0, &mut drivers);
        if drivers.iter().any(|(p, _)| p.to_ascii_lowercase().ends_with(".inf")) {
            legacy.append(&mut drivers);
        }
    }
    FromStick { helper, legacy }
}

/// Add the helper (and for old media, what else it needs) to the disc's `boot.wim`.
fn patch(store: &mut Store, stick: FromStick, legacy: bool) -> Result<inject::Plan, String> {
    let helper = stick.helper.ok_or("rustyboot/rbmount.exe is missing from the stick (run Update)")?;
    let mut files = alloc::vec![helper];
    if legacy {
        files.extend(stick.legacy);
    }
    let ini = inject::startup(store).map_err(|e| alloc::format!("reading boot.wim: {e}"))?;
    files.push((inject::WINPESHL.into(), ini));
    let plan = inject::plan(store, &files).map_err(|e| alloc::format!("changing boot.wim: {e}"))?;
    dlog!("windows: added {} files to boot.wim", files.len());
    Ok(plan)
}

pub type Progress<'a> = &'a mut dyn FnMut(&str, u32);

/// Start the image's boot manager (`what` names it in messages). Only returns on failure; the
/// data volume is consumed (the virtual disc keeps reading from it).
pub fn boot(vol: Vol, image: &DirEntry, iso_path: &str, bypass: bool, what: &str, progress: Progress) -> String {
    match boot_inner(vol, image, iso_path, bypass, what, progress) {
        Ok(()) => alloc::format!("The {what} returned control to the menu."),
        Err(e) => e,
    }
}

fn boot_inner(vol: Vol, image: &DirEntry, iso_path: &str, bypass: bool, what: &str, progress: Progress) -> Result<(), String> {
    const BOOT_PATH: &str = "/efi/boot/bootx64.efi";
    progress("Opening image", 0);
    let vol: &'static mut Vol = Box::leak(Box::new(vol));
    let stick = read_stick(vol);
    let file = Vol::open_file(vol, image).map_err(|e| alloc::format!("opening image: {e}"))?;
    let mut store: Store = ReadCache::new(file);

    progress("Preparing the virtual disc", 30);
    // The no-prompt build of the disc's boot app (the El Torito image has the one that asks to press
    // a key). Look in the UDF tree first, then in the ISO9660 one (many WinPE images have only that).
    const NOPROMPT: &str = "/efi/microsoft/boot/cdboot_noprompt.efi";
    let noprompt = Udf::open(&mut store)
        .ok()
        .and_then(|mut u| u.find(NOPROMPT).ok().and_then(|n| u.read_all(&n, 8 << 20).ok()))
        .or_else(|| Iso::open(&mut store).ok().and_then(|mut i| i.find(NOPROMPT).ok().and_then(|e| i.read_file(&e, 8 << 20).ok())));
    let noprompt = noprompt.filter(|_| !crate::linux::prefers_firmware());
    dlog!("windows: no-prompt boot app {}", if noprompt.is_some() { "found" } else { "not found, using the El Torito one" });
    // Media too old to have an EFI\BOOT\BOOTX64.EFI needs more help.
    let legacy = !Udf::open(&mut store).map(|mut u| u.exists(BOOT_PATH)).unwrap_or(false) && !Iso::open(&mut store).map(|mut i| i.find(BOOT_PATH).is_ok()).unwrap_or(false);
    let mut plan = None;
    if inject::is_setup(&mut store) {
        progress("Preparing Windows Setup", 45);
        match patch(&mut store, stick, legacy) {
            Ok(p) => plan = Some(p),
            Err(e) => {
                // Setup still starts; say why it may not find its files.
                dlog!("windows: {e}");
                progress("Couldn't prepare Setup: it may not find its files (Shift+F10, then run rbmount)", 45);
                boot::stall(core::time::Duration::from_secs(8));
            }
        }
    }
    let store: Box<dyn Storage> = match plan {
        Some(plan) => Box::new(PatchedDisc::new(store, plan).map_err(|e| alloc::format!("preparing the virtual disc: {e}"))?),
        None => Box::new(store),
    };
    let blocks = store.len() / 2048;
    let d: &'static mut Disc = Box::leak(Box::new(Disc { store }));
    DISC.store(d, Ordering::Relaxed);

    // Tell rbmount.exe (inside Windows PE) which file to attach: partition GUID, flags, path.
    let mut name: Vec<u8> = crate::disk::data_partition_guid().to_vec();
    name.push(bypass as u8);
    for u in iso_path.encode_utf16() {
        name.extend_from_slice(&u.to_le_bytes());
    }
    let var = uefi::runtime::set_variable(cstr16!("RustyBootIso"), &VariableVendor(VARIABLE_GUID), VariableAttributes::BOOTSERVICE_ACCESS | VariableAttributes::RUNTIME_ACCESS, &name);
    dlog!("windows: iso variable {iso_path:?} bypass={bypass} -> {var:?}");

    let media: &'static mut BlockIoMedia = Box::leak(Box::new(BlockIoMedia {
        media_id: 1,
        removable_media: true.into(),
        media_present: true.into(),
        logical_partition: false.into(),
        read_only: true.into(),
        write_caching: false.into(),
        block_size: 2048,
        io_align: 0,
        last_block: blocks - 1,
        lowest_aligned_lba: 0,
        logical_blocks_per_physical_block: 1,
        optimal_transfer_length_granularity: 0,
    }));
    let bio: &'static mut BlockIoProtocol = Box::leak(Box::new(BlockIoProtocol {
        revision: BlockIoProtocol::REVISION_2,
        media,
        reset: bio_reset,
        read_blocks: bio_read,
        write_blocks: bio_write,
        flush_blocks: bio_flush,
    }));
    let parent_path: &'static [u8] = Box::leak([&DISC_NODE[..], &END_NODE[..]].concat().into_boxed_slice());
    let dp_guid: Guid = DevicePathProtocol::GUID;
    let ph = unsafe { boot::install_protocol_interface(None, &dp_guid, parent_path.as_ptr().cast()) }.map_err(|e| alloc::format!("installing device path: {e}"))?;
    unsafe { boot::install_protocol_interface(Some(ph), &BlockIoProtocol::GUID, (bio as *mut BlockIoProtocol).cast_const().cast()) }
        .map_err(|e| alloc::format!("installing block device: {e}"))?;

    // Let the firmware's partition / UDF / FAT drivers loose on it.
    progress("Starting the firmware's disc drivers", 60);
    let r = boot::connect_controller(ph, &[], None, true);
    dlog!("windows: connect_controller -> {r:?}");

    let open_ro = |h| unsafe { boot::open_protocol::<DevicePath>(boot::OpenProtocolParams { handle: h, agent: boot::image_handle(), controller: None }, boot::OpenProtocolAttributes::GetProtocol) };
    let mut chosen: Option<Vec<u8>> = None;
    for hh in boot::find_handles::<uefi::proto::media::block::BlockIO>().unwrap_or_default() {
        let Ok(dp) = open_ro(hh) else { continue };
        let bytes: Vec<u8> = dp.node_iter().flat_map(|n| [n.device_type().0, n.sub_type().0].into_iter().chain(n.length().to_le_bytes()).chain(n.data().iter().copied())).collect();
        if !bytes.starts_with(&DISC_NODE) {
            continue;
        }
        let has_sfs = unsafe {
            boot::open_protocol::<uefi::proto::media::fs::SimpleFileSystem>(boot::OpenProtocolParams { handle: hh, agent: boot::image_handle(), controller: None }, boot::OpenProtocolAttributes::GetProtocol)
        }
        .is_ok();
        // An El Torito boot image with a file system: CDROM node (4, 2) with a non-zero entry number.
        let n = DISC_NODE.len();
        let el_torito = bytes.len() >= n + 24 && bytes[n] == 4 && bytes[n + 1] == 2 && u32::from_le_bytes([bytes[n + 4], bytes[n + 5], bytes[n + 6], bytes[n + 7]]) != 0;
        dlog!("windows: disc child, {} bytes of path, el_torito={el_torito}, simple_fs={has_sfs}", bytes.len());
        if el_torito && has_sfs && chosen.is_none() {
            chosen = Some(bytes);
        }
    }
    let Some(mut path) = chosen else {
        return Err("This firmware didn't recognise the image as a bootable disc (no El Torito boot image).".to_string());
    };

    // The boot app lives at \EFI\BOOT\BOOTX64.EFI on the disc's El Torito image; that's where it claims to come from.
    let mut fname = Vec::new();
    ucs2(&BOOT_PATH.replace('/', "\\"), &mut fname);
    path.extend_from_slice(&[0x04, 0x04]);
    path.extend_from_slice(&((fname.len() + 4) as u16).to_le_bytes());
    path.extend_from_slice(&fname);
    path.extend_from_slice(&END_NODE);
    let path: &'static [u8] = Box::leak(path.into_boxed_slice());
    let dp: &DevicePath = unsafe { DevicePath::from_ffi_ptr(path.as_ptr().cast()) };

    let starting = alloc::format!("Starting the {what}");
    progress(&starting, 90);
    let _ = crate::dbg::flush();
    let loaded = match &noprompt {
        Some(buf) => boot::load_image(boot::image_handle(), LoadImageSource::FromBuffer { buffer: buf, file_path: Some(dp) }),
        None => boot::load_image(boot::image_handle(), LoadImageSource::FromDevicePath { device_path: dp, boot_policy: uefi::proto::BootPolicy::ExactMatch }),
    };
    let img = loaded.map_err(|e| alloc::format!("firmware refused the {what} ({}).", e.status()))?;
    dlog!("windows: starting the {what}");
    let _ = crate::dbg::flush();
    progress(&starting, 100);
    boot::start_image(img).map_err(|e| alloc::format!("the {what} failed: {}", e.status()))?;
    Ok(())
}
