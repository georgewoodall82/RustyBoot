//! Optional debug log (`debug = true` in rustyboot.cfg).
//!
//! Everything is collected in memory and rewritten to `\rustyboot-debug.log` on
//! the EFI partition (FAT32, so the firmware itself can write it safely) after
//! every step, because the kernel may take the machine away from us at any time.

use alloc::string::String;
use core::cell::UnsafeCell;
use core::fmt::Write;
use uefi::boot::{self, MemoryType};
use uefi::mem::memory_map::MemoryMap;
use uefi::runtime::{self, VariableVendor};
use uefi::{cstr16, fs::FileSystem};

struct Log(UnsafeCell<Option<String>>);
// UEFI boot services are single threaded.
unsafe impl Sync for Log {}
static LOG: Log = Log(UnsafeCell::new(None));

pub const FILE: &str = "rustyboot-debug.log";

pub fn on() -> bool {
    unsafe { (*LOG.0.get()).is_some() }
}

pub fn enable() {
    if !on() {
        unsafe { *LOG.0.get() = Some(String::new()) };
        sysinfo();
    }
}

pub fn line(s: &str) {
    if let Some(l) = unsafe { (*LOG.0.get()).as_mut() } {
        l.push_str(s);
        l.push('\n');
    }
}

macro_rules! dlog {
    ($($a:tt)*) => { if $crate::dbg::on() { $crate::dbg::line(&alloc::format!($($a)*)); } };
}

/// Rewrite the log file. Returns a short status for the UI.
pub fn flush() -> Result<(), String> {
    let Some(text) = (unsafe { (*LOG.0.get()).as_ref() }) else { return Ok(()) };
    let fs = boot::get_image_file_system(boot::image_handle()).map_err(|e| alloc::format!("no writable boot partition: {e}"))?;
    let mut fs = FileSystem::new(fs);
    fs.write(cstr16!("\\rustyboot-debug.log"), text.as_bytes()).map_err(|e| alloc::format!("writing {FILE}: {e}"))
}

fn sysinfo() {
    dlog!("RustyBoot debug log (v{})", env!("CARGO_PKG_VERSION"));
    dlog!("firmware vendor : {}", uefi::system::firmware_vendor());
    dlog!("firmware rev    : {:#x}", uefi::system::firmware_revision());
    dlog!("UEFI revision   : {}", uefi::system::uefi_revision());
    let mut b = [0u8; 8];
    for name in [cstr16!("SecureBoot"), cstr16!("SetupMode"), cstr16!("AuditMode"), cstr16!("DeployedMode")] {
        match runtime::get_variable(name, &VariableVendor::GLOBAL_VARIABLE, &mut b) {
            Ok((v, _)) => dlog!("var {name} = {:?}", v),
            Err(e) => dlog!("var {name} = <{e:?}>"),
        }
    }
    if let Ok(li) = boot::open_protocol_exclusive::<uefi::proto::loaded_image::LoadedImage>(boot::image_handle()) {
        let (base, size) = li.info();
        dlog!("menu image     : base {:p} size {:#x}", base, size);
    }
    if let Ok(mm) = boot::memory_map(MemoryType::LOADER_DATA) {
        let (mut conv, mut best, mut total) = (0u64, 0u64, 0u64);
        for d in mm.entries() {
            let bytes = d.page_count * 4096;
            total += bytes;
            if d.ty == MemoryType::CONVENTIONAL {
                conv += bytes;
                best = best.max(bytes);
            }
        }
        dlog!("memory          : {} MiB mapped, {} MiB free, largest free block {} MiB, {} descriptors", total >> 20, conv >> 20, best >> 20, mm.len());
    }
    let mut s = String::new();
    for p in [boot::get_handle_for_protocol::<uefi::proto::console::gop::GraphicsOutput>().is_ok()] {
        let _ = write!(s, "gop={p} ");
    }
    for (n, found) in [
        ("LoadFile2", boot::get_handle_for_protocol::<uefi::proto::media::load_file::LoadFile2>().is_ok()),
        ("SimpleFS", boot::get_handle_for_protocol::<uefi::proto::media::fs::SimpleFileSystem>().is_ok()),
    ] {
        let _ = write!(s, "{n}={found} ");
    }
    dlog!("protocols       : {s}");
}
