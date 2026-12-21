//! Loading a Linux kernel + initrd out of an ISO and handing over to the EFI stub.
//!
//! The kernel is started as a normal EFI application (every distro kernel is
//! built with CONFIG_EFI_STUB). The initrd is served through the
//! `LINUX_EFI_INITRD_MEDIA_GUID` LoadFile2 protocol, the same mechanism
//! systemd-boot uses, so no kernel patching or boot-protocol fiddling needed.

use crate::disk::Vol;
use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::ffi::c_void;
use core::sync::atomic::{AtomicPtr, AtomicU8, AtomicUsize, Ordering};
use rb_core::exfat::DirEntry;
use rb_core::io::ReadCache;
use rb_core::iso9660::{Iso, IsoEntry};
use rb_core::recipes::BootEntry;
use uefi::boot::{self, AllocateType, LoadImageSource, MemoryType};
use uefi::proto::device_path::LoadedImageDevicePath;
use uefi::proto::loaded_image::LoadedImage;
use uefi::{Guid, Status};
use uefi_raw::protocol::device_path::DevicePathProtocol;
use uefi_raw::protocol::loaded_image::LoadedImageProtocol;
use uefi_raw::protocol::media::LoadFile2Protocol;
use uefi_raw::Boolean;

static INITRD_PTR: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());
static INITRD_LEN: AtomicUsize = AtomicUsize::new(0);

/// Vendor media device path { 5568e427-68fc-4f3d-ac74-ca555231cc68 } + end node.
static INITRD_DEVICE_PATH: [u8; 24] = [
    0x04, 0x03, 0x14, 0x00, 0x27, 0xe4, 0x68, 0x55, 0xfc, 0x68, 0x3d, 0x4f, 0xac, 0x74, 0xca, 0x55, 0x52, 0x31, 0xcc, 0x68, 0x7f,
    0xff, 0x04, 0x00,
];

unsafe extern "efiapi" fn initrd_load_file(
    _this: *mut LoadFile2Protocol,
    _path: *const DevicePathProtocol,
    boot_policy: Boolean,
    size: *mut usize,
    buffer: *mut c_void,
) -> Status {
    if bool::from(boot_policy) {
        return Status::UNSUPPORTED;
    }
    if size.is_null() {
        return Status::INVALID_PARAMETER;
    }
    let len = INITRD_LEN.load(Ordering::Relaxed);
    let src = INITRD_PTR.load(Ordering::Relaxed);
    if buffer.is_null() || unsafe { *size } < len {
        unsafe { *size = len };
        return Status::BUFFER_TOO_SMALL;
    }
    unsafe {
        core::ptr::copy_nonoverlapping(src, buffer.cast::<u8>(), len);
        *size = len;
    }
    Status::SUCCESS
}

pub type Progress<'a> = &'a mut dyn FnMut(&str, u32);

fn read_all<S: rb_core::Storage>(
    iso: &mut Iso<S>,
    e: &IsoEntry,
    out: &mut Vec<u8>,
    base_pct: u32,
    span_pct: u32,
    label: &str,
    progress: &mut dyn FnMut(&str, u32),
) -> Result<(), String> {
    const STEP: usize = 4 << 20;
    let start = out.len();
    out.resize(start + e.size as usize, 0);
    let mut off = 0usize;
    while off < e.size as usize {
        let n = STEP.min(e.size as usize - off);
        iso.read_file_range(e, off as u64, &mut out[start + off..start + off + n])
            .map_err(|er| alloc::format!("reading {label}: {er}"))?;
        off += n;
        progress(label, base_pct + (span_pct as u64 * off as u64 / e.size.max(1)) as u32);
    }
    Ok(())
}

/// Load and start a Linux boot entry. Only returns on failure.
pub fn boot(vol: &mut Vol, image: &DirEntry, entry: &BootEntry, cmdline: &str, progress: Progress) -> String {
    match boot_inner(vol, image, entry, cmdline, progress) {
        Ok(()) => "The kernel returned control to the boot menu.".to_string(),
        Err(e) => e,
    }
}

fn boot_inner(vol: &mut Vol, image: &DirEntry, entry: &BootEntry, cmdline: &str, progress: Progress) -> Result<(), String> {
    progress("Opening image", 0);
    // Only an image stored in one piece can be addressed by its position on the drive.
    let location = match vol.extents(image).as_deref() {
        Ok([one]) => Some(rb_core::hook::Location { offset: crate::disk::data_partition_start() + one.physical, size: image.size }),
        _ => None,
    };
    let file = vol.open_file(image).map_err(|e| alloc::format!("opening image: {e}"))?;
    let mut iso = Iso::open(ReadCache::new(file)).map_err(|e| alloc::format!("not a readable ISO9660 image: {e}"))?;

    // Kernel
    let kentry = iso.find_glob(&entry.kernel).map_err(|_| alloc::format!("kernel {} not found in image", entry.kernel))?;
    let mut kernel = Vec::new();
    read_all(&mut iso, &kentry, &mut kernel, 0, 20, "Loading kernel", progress)?;

    // Initrds, concatenated (the kernel unpacks them in order).
    let mut initrd: Vec<u8> = Vec::new();
    let total: u64 = entry.initrds.iter().filter_map(|p| iso.find_glob(p).ok()).map(|e| e.size).sum::<u64>().max(1);
    let mut done = 0u64;
    for p in &entry.initrds {
        let Ok(e) = iso.find_glob(p) else { continue };
        let base = 20 + (75 * done / total) as u32;
        let span = (75 * e.size / total) as u32;
        read_all(&mut iso, &e, &mut initrd, base, span, "Loading initrd", progress)?;
        while initrd.len() % 4 != 0 {
            initrd.push(0);
        }
        done += e.size;
    }
    // Images that only look for a real disc get a small script that mounts them off the drive.
    let mut cmdline = cmdline.to_string();
    let hook = location.filter(|_| !initrd.is_empty() && !cmdline.contains("rdinit=")).and_then(|at| rb_core::hook::for_image(&mut iso, &entry.kernel, at));
    if let Some(h) = hook {
        dlog!("adding the {} initrd hook", h.name);
        initrd.extend_from_slice(&h.cpio);
        cmdline = rb_core::hook::add_param(&cmdline, h.param);
    }
    drop(iso);
    dlog!("kernel: {} bytes; initrd: {} bytes ({} file(s))", kernel.len(), initrd.len(), entry.initrds.len());
    if crate::dbg::on() {
        pe_summary(&kernel);
    }

    progress("Starting kernel", 96);
    if !initrd.is_empty() {
        let initrd: &'static mut [u8] = Box::leak(initrd.into_boxed_slice());
        INITRD_PTR.store(initrd.as_mut_ptr(), Ordering::Relaxed);
        INITRD_LEN.store(initrd.len(), Ordering::Relaxed);
        install_initrd_protocol()?;
    }

    // Command line as NUL-terminated UCS-2, leaked so it outlives us.
    let mut opts: Vec<u16> = cmdline.encode_utf16().collect();
    opts.push(0);
    let opts: &'static [u16] = Box::leak(opts.into_boxed_slice());

    if kernel.get(0..2) == Some(b"MZ") && le16(&kernel, le32(&kernel, 0x3c).unwrap_or(0) as usize + 4).unwrap_or(0) == 0x14c {
        return Err("This kernel is 32-bit (i386) and can't be started by 64-bit UEFI firmware. Use the 64-bit build of this distro.".to_string());
    }
    dlog!("loader mode: {}", LOADER.load(Ordering::Relaxed));
    let _ = crate::dbg::flush();
    match LOADER.load(Ordering::Relaxed) {
        LOADER_MANUAL => manual_start(&kernel, opts),
        LOADER_FIRMWARE => firmware_start(&kernel, opts).map_err(|e| e.msg),
        _ => match firmware_start(&kernel, opts) {
            // Secure Boot said no: running it behind the firmware's back would defeat the point.
            Err(e) if e.security => Err(e.msg),
            Ok(()) => Ok(()),
            Err(fw) if fw.started => Err(fw.msg),
            Err(fw) => {
                dlog!("firmware path failed ({}); trying the built-in loader", fw.msg);
                manual_start(&kernel, opts).map_err(|m| alloc::format!("{} Built-in loader also failed: {m}", fw.msg))
            }
        },
    }
}

const LOADER_AUTO: u8 = 0;
const LOADER_FIRMWARE: u8 = 1;
const LOADER_MANUAL: u8 = 2;
static LOADER: AtomicU8 = AtomicU8::new(LOADER_AUTO);

/// `loader = firmware` was requested (Windows then starts the disc's own boot file instead of the no-prompt copy).
pub fn prefers_firmware() -> bool {
    LOADER.load(Ordering::Relaxed) == LOADER_FIRMWARE
}

/// `loader = auto | firmware | manual` from rustyboot.cfg.
pub fn set_loader(mode: Option<&str>) {
    let m = match mode.map(|m| m.trim().to_ascii_lowercase()).as_deref() {
        Some("firmware") => LOADER_FIRMWARE,
        Some("manual") => LOADER_MANUAL,
        _ => LOADER_AUTO,
    };
    LOADER.store(m, Ordering::Relaxed);
}

struct FwErr {
    msg: String,
    security: bool,
    /// The kernel actually ran (so retrying another way makes no sense).
    started: bool,
}

/// Ask the firmware to load and start the kernel as a normal EFI application.
/// Some firmware (coreboot's edk2 payloads in particular) rejects a buffer
/// load that has no device path, so give it one: our own.
fn firmware_start(kernel: &[u8], opts: &'static [u16]) -> Result<(), FwErr> {
    let own = boot::open_protocol_exclusive::<LoadedImageDevicePath>(boot::image_handle()).ok();
    let mut last = Status::SUCCESS;
    let mut handle = None;
    for with_path in [true, false] {
        let path = if with_path { own.as_deref() } else { None };
        if with_path && path.is_none() {
            continue;
        }
        match boot::load_image(boot::image_handle(), LoadImageSource::FromBuffer { buffer: kernel, file_path: path.map(|v| &**v) }) {
            Ok(h) => {
                dlog!("firmware load_image (device path: {with_path}) -> OK");
                handle = Some(h);
                break;
            }
            Err(e) => {
                last = e.status();
                dlog!("firmware load_image (device path: {with_path}) -> {last} {:?}", e.data());
                if last == Status::SECURITY_VIOLATION || last == Status::ACCESS_DENIED {
                    return Err(FwErr {
                        msg: "Secure Boot refused to run this kernel. RustyBoot is not signed yet: disable Secure Boot in your firmware setup.".to_string(),
                        security: true,
                        started: false,
                    });
                }
            }
        }
    }
    drop(own);
    let Some(handle) = handle else {
        return Err(FwErr { msg: alloc::format!("The firmware refused the kernel ({last})."), security: false, started: false });
    };
    {
        let mut li = boot::open_protocol_exclusive::<LoadedImage>(handle)
            .map_err(|e| FwErr { msg: alloc::format!("loaded image: {e}"), security: false, started: false })?;
        unsafe { li.set_load_options(opts.as_ptr().cast(), (opts.len() * 2) as u32) };
    }
    dlog!("starting kernel via firmware start_image");
    let _ = crate::dbg::flush();
    boot::start_image(handle).map_err(|e| FwErr { msg: alloc::format!("kernel start failed: {}", e.status()), security: false, started: true })
}

/// Debug log: the interesting parts of the kernel's PE header.
fn pe_summary(k: &[u8]) {
    let hex: String = k.iter().take(64).map(|b| alloc::format!("{b:02x}")).collect();
    dlog!("kernel first bytes: {hex}");
    let r = (|| -> Result<(), String> {
        let pe = le32(k, 0x3c)? as usize;
        let coff = pe + 4;
        let nsec = le16(k, coff + 2)? as usize;
        let opt_size = le16(k, coff + 16)? as usize;
        let opt = coff + 20;
        dlog!(
            "PE: machine {:#x} sections {} characteristics {:#x} magic {:#x}",
            le16(k, coff)?,
            nsec,
            le16(k, coff + 18)?,
            le16(k, opt)?
        );
        dlog!(
            "PE: entry {:#x} imagebase {:#x} section_align {:#x} file_align {:#x} image_size {:#x} headers {:#x} subsystem {:#x} dll_chars {:#x} dirs {}",
            le32(k, opt + 16)?,
            le64(k, opt + 24)?,
            le32(k, opt + 32)?,
            le32(k, opt + 36)?,
            le32(k, opt + 56)?,
            le32(k, opt + 60)?,
            le16(k, opt + 68)?,
            le16(k, opt + 70)?,
            le32(k, opt + 108)?
        );
        for i in 0..nsec {
            let s = opt + opt_size + i * 40;
            let name: String = k.get(s..s + 8).unwrap_or(&[]).iter().take_while(|&&c| c != 0).map(|&c| c as char).collect();
            dlog!(
                "PE: section {:8} vaddr {:#x} vsize {:#x} raw {:#x}@{:#x} flags {:#x}",
                name,
                le32(k, s + 12)?,
                le32(k, s + 8)?,
                le32(k, s + 16)?,
                le32(k, s + 20)?,
                le32(k, s + 36)?
            );
        }
        Ok(())
    })();
    if let Err(e) = r {
        dlog!("PE: could not parse header: {e}");
    }
}

fn le16(b: &[u8], o: usize) -> Result<u16, String> {
    b.get(o..o + 2).map(|x| u16::from_le_bytes([x[0], x[1]])).ok_or_else(|| "truncated kernel image".to_string())
}
fn le32(b: &[u8], o: usize) -> Result<u32, String> {
    b.get(o..o + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]])).ok_or_else(|| "truncated kernel image".to_string())
}
fn le64(b: &[u8], o: usize) -> Result<u64, String> {
    b.get(o..o + 8).map(|x| u64::from_le_bytes(x.try_into().unwrap())).ok_or_else(|| "truncated kernel image".to_string())
}

/// Our own minimal PE loader: map the kernel's sections, apply relocations,
/// give it a LoadedImage protocol and jump to the EFI stub entry point. This
/// is all `LoadImage`+`StartImage` do for a kernel, minus the firmware's
/// opinions about the file.
fn manual_start(k: &[u8], opts: &'static [u16]) -> Result<(), String> {
    if k.get(0..2) != Some(b"MZ") {
        return Err("kernel is not a PE/EFI image (no MZ header)".to_string());
    }
    let pe = le32(k, 0x3c)? as usize;
    if k.get(pe..pe + 4) != Some(b"PE\0\0") {
        return Err("kernel is not a PE/EFI image (no PE signature)".to_string());
    }
    let coff = pe + 4;
    if le16(k, coff)? != 0x8664 {
        return Err("kernel is not an x86-64 EFI image".to_string());
    }
    let nsec = le16(k, coff + 2)? as usize;
    let opt_size = le16(k, coff + 16)? as usize;
    let opt = coff + 20;
    if le16(k, opt)? != 0x20b {
        return Err("kernel is not a PE32+ image".to_string());
    }
    let entry_rva = le32(k, opt + 16)? as usize;
    let pref_base = le64(k, opt + 24)?;
    let img_size = le32(k, opt + 56)? as usize;
    let hdr_size = le32(k, opt + 60)? as usize;
    let ndirs = le32(k, opt + 108)? as usize;
    let (reloc_rva, reloc_len) = if ndirs > 5 { (le32(k, opt + 112 + 5 * 8)? as usize, le32(k, opt + 112 + 5 * 8 + 4)? as usize) } else { (0, 0) };
    if img_size == 0 || img_size > (1 << 30) || entry_rva >= img_size {
        return Err("kernel has an invalid PE header".to_string());
    }

    dlog!("manual loader: entry rva {entry_rva:#x}, preferred base {pref_base:#x}, image size {img_size:#x}, {nsec} sections, reloc rva {reloc_rva:#x} len {reloc_len:#x}");
    let pages = img_size.div_ceil(4096);
    let base = boot::allocate_pages(AllocateType::AnyPages, MemoryType::LOADER_CODE, pages).map_err(|e| alloc::format!("allocating {pages} pages for the kernel: {e}"))?;
    let img = unsafe { core::slice::from_raw_parts_mut(base.as_ptr(), pages * 4096) };
    img.fill(0);
    let hdr = hdr_size.min(k.len()).min(img.len());
    img[..hdr].copy_from_slice(&k[..hdr]);
    let sec0 = opt + opt_size;
    for i in 0..nsec {
        let s = sec0 + i * 40;
        let vsize = le32(k, s + 8)? as usize;
        let vaddr = le32(k, s + 12)? as usize;
        let raw = le32(k, s + 16)? as usize;
        let rawptr = le32(k, s + 20)? as usize;
        let n = if vsize == 0 { raw } else { raw.min(vsize) };
        if n == 0 {
            continue;
        }
        let (Some(src), Some(dst)) = (k.get(rawptr..rawptr + n), img.get_mut(vaddr..vaddr + n)) else {
            return Err("kernel section lies outside its image".to_string());
        };
        dst.copy_from_slice(src);
    }

    dlog!("manual loader: loaded at {:p}", base.as_ptr());
    let delta = (base.as_ptr() as u64).wrapping_sub(pref_base);
    if delta != 0 && reloc_len != 0 {
        let mut off = reloc_rva;
        let end = reloc_rva + reloc_len;
        while off + 8 <= end {
            let page = le32(img, off)? as usize;
            let blk = le32(img, off + 4)? as usize;
            if blk < 8 || off + blk > end {
                break;
            }
            for j in 0..(blk - 8) / 2 {
                let e = le16(img, off + 8 + j * 2)?;
                let at = page + (e & 0xfff) as usize;
                match e >> 12 {
                    0 => {}
                    10 => {
                        let v = le64(img, at)?.wrapping_add(delta);
                        img[at..at + 8].copy_from_slice(&v.to_le_bytes());
                    }
                    3 => {
                        let v = le32(img, at)?.wrapping_add(delta as u32);
                        img[at..at + 4].copy_from_slice(&v.to_le_bytes());
                    }
                    t => return Err(alloc::format!("unsupported relocation type {t} in kernel")),
                }
            }
            off += blk;
        }
    }

    let st = uefi::table::system_table_raw().map(|p| p.as_ptr().cast_const()).ok_or("no system table")?;
    let li: &'static mut LoadedImageProtocol = Box::leak(Box::new(LoadedImageProtocol {
        revision: 0x1000,
        parent_handle: boot::image_handle().as_ptr(),
        system_table: st,
        device_handle: core::ptr::null_mut(),
        file_path: core::ptr::null(),
        reserved: core::ptr::null(),
        load_options_size: (opts.len() * 2) as u32,
        load_options: opts.as_ptr().cast(),
        image_base: base.as_ptr().cast_const().cast(),
        image_size: img_size as u64,
        image_code_type: MemoryType::LOADER_CODE,
        image_data_type: MemoryType::LOADER_DATA,
        unload: None,
    }));
    let handle = unsafe { boot::install_protocol_interface(None, &LoadedImageProtocol::GUID, (li as *mut LoadedImageProtocol).cast_const().cast()) }
        .map_err(|e| alloc::format!("installing LoadedImage for the kernel: {e}"))?;
    let entry: unsafe extern "efiapi" fn(*mut c_void, *const uefi_raw::table::system::SystemTable) -> Status =
        unsafe { core::mem::transmute(base.as_ptr().add(entry_rva)) };
    dlog!("manual loader: jumping to {:p} with handle {:p}", unsafe { base.as_ptr().add(entry_rva) }, handle.as_ptr());
    let _ = crate::dbg::flush();
    let status = unsafe { entry(handle.as_ptr(), st) };
    Err(alloc::format!("kernel returned {status}"))
}

fn install_initrd_protocol() -> Result<(), String> {
    let proto: &'static mut LoadFile2Protocol = Box::leak(Box::new(LoadFile2Protocol { load_file: initrd_load_file }));
    let dp_guid: Guid = DevicePathProtocol::GUID;
    let h = unsafe { boot::install_protocol_interface(None, &dp_guid, INITRD_DEVICE_PATH.as_ptr().cast()) }
        .map_err(|e| alloc::format!("installing initrd device path: {e}"))?;
    unsafe { boot::install_protocol_interface(Some(h), &LoadFile2Protocol::GUID, (proto as *mut LoadFile2Protocol).cast_const().cast()) }
        .map_err(|e| alloc::format!("installing initrd protocol: {e}"))?;
    Ok(())
}
