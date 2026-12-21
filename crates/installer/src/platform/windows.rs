//! Windows: drives through `\\.\PhysicalDriveN`, volumes locked and dismounted
//! before writing. The executable asks for administrator rights when started
//! (see `build.rs`), so no separate elevation step is needed.

use crate::drives::Drive;
use crate::target::Target;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
use windows_sys::Win32::Storage::FileSystem::{BusTypeMmc, BusTypeSd, BusTypeUsb, FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetVolumeInformationW, GetVolumePathNamesForVolumeNameW, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS};
use windows_sys::Win32::System::Diagnostics::Debug::{SetErrorMode, SEM_FAILCRITICALERRORS};
use windows_sys::Win32::System::Console::{AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE};
use windows_sys::Win32::System::Ioctl::{PropertyStandardQuery, StorageDeviceProperty, FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME, IOCTL_DISK_DELETE_DRIVE_LAYOUT, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, IOCTL_DISK_UPDATE_PROPERTIES, IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_PROPERTY_QUERY};
use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;
use windows_sys::Win32::System::IO::DeviceIoControl;

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const SHARE_READ_WRITE: u32 = 3;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Open a device path with the given access (0 is enough to ask about it).
fn open_raw(path: &str, access: u32) -> io::Result<File> {
    OpenOptions::new().access_mode(access).share_mode(SHARE_READ_WRITE).open(path)
}

/// `DeviceIoControl` with a byte input and a byte output; returns the bytes written to `out`.
fn ioctl(f: &File, code: u32, input: &[u8], out: &mut [u8]) -> io::Result<usize> {
    let mut got = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            f.as_raw_handle(),
            code,
            if input.is_empty() { null() } else { input.as_ptr().cast() },
            input.len() as u32,
            if out.is_empty() { null_mut() } else { out.as_mut_ptr().cast() },
            out.len() as u32,
            &mut got,
            null_mut(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(got as usize)
    }
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn from_wide(w: &[u16]) -> String {
    String::from_utf16_lossy(&w[..w.iter().position(|&c| c == 0).unwrap_or(w.len())])
}
fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// `(size in bytes, bytes per sector)`; fails for empty card readers and the like.
fn geometry(f: &File) -> io::Result<(u64, u32)> {
    // DISK_GEOMETRY_EX: cylinders i64, media u32, tracks u32, sectors u32, bytes per sector u32, size i64.
    let mut out = [0u8; 256];
    ioctl(f, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], &mut out)?;
    Ok((u64_at(&out, 24), u32_at(&out, 20)))
}

struct Identity {
    vendor: String,
    model: String,
    bus: i32,
    removable: bool,
}

fn identity(f: &File) -> Option<Identity> {
    let query = STORAGE_PROPERTY_QUERY { PropertyId: StorageDeviceProperty, QueryType: PropertyStandardQuery, AdditionalParameters: [0] };
    let input = unsafe { std::slice::from_raw_parts((&raw const query).cast::<u8>(), size_of_val(&query)) };
    let mut out = [0u8; 1024];
    let got = ioctl(f, IOCTL_STORAGE_QUERY_PROPERTY, input, &mut out).ok()?;
    // STORAGE_DEVICE_DESCRIPTOR: removable at 10, string offsets at 12 (vendor) and 16 (product), bus at 28.
    if got < 32 {
        return None;
    }
    let text = |at: usize| {
        let o = u32_at(&out, at) as usize;
        if o == 0 || o >= got {
            return String::new();
        }
        let s = &out[o..got];
        String::from_utf8_lossy(&s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())]).trim().to_string()
    };
    Some(Identity { vendor: text(12), model: text(16), bus: u32_at(&out, 28) as i32, removable: out[10] != 0 })
}

struct Volume {
    /// `\\?\Volume{guid}` without the trailing backslash.
    device: String,
    disks: Vec<u32>,
    mounts: Vec<String>,
    label: String,
}

fn volumes() -> Vec<Volume> {
    let mut out = Vec::new();
    let mut name = [0u16; 260];
    let find = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
    if find as isize == -1 {
        return out;
    }
    loop {
        let root = from_wide(&name);
        let device = root.trim_end_matches('\\').to_string();
        let mut disks = Vec::new();
        let mut ext = [0u8; 8 + 24 * 32];
        if open_raw(&device, 0).and_then(|f| ioctl(&f, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &[], &mut ext)).is_ok() {
            // VOLUME_DISK_EXTENTS: count u32, padding, then { disk u32, padding, start i64, length i64 }.
            for i in 0..(u32_at(&ext, 0) as usize).min(32) {
                disks.push(u32_at(&ext, 8 + i * 24));
            }
        }
        let wroot = to_wide(&root);
        let mut paths = [0u16; 1024];
        let mut used = 0u32;
        let mut mounts = Vec::new();
        if unsafe { GetVolumePathNamesForVolumeNameW(wroot.as_ptr(), paths.as_mut_ptr(), paths.len() as u32, &mut used) } != 0 {
            mounts = paths.split(|&c| c == 0).filter(|p| !p.is_empty()).map(String::from_utf16_lossy).collect();
        }
        let mut label = [0u16; 64];
        // Asking an unmounted volume for its label would mount it; only ask those Windows already shows.
        if !mounts.is_empty() {
            unsafe { GetVolumeInformationW(wroot.as_ptr(), label.as_mut_ptr(), label.len() as u32, null_mut(), null_mut(), null_mut(), null_mut(), 0) };
        }
        out.push(Volume { device, disks, mounts, label: from_wide(&label) });
        if unsafe { FindNextVolumeW(find, name.as_mut_ptr(), name.len() as u32) } == 0 {
            break;
        }
    }
    unsafe { FindVolumeClose(find) };
    out
}

fn windows_drive_root() -> String {
    let mut buf = [0u16; 260];
    let n = unsafe { GetWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    let dir = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
    dir.chars().take(3).collect()
}

/// Does the drive's partition table name our data partition? (The label can be changed.)
fn has_our_partition(path: &str) -> bool {
    let Ok(mut f) = open_raw(path, GENERIC_READ) else { return false };
    let mut head = vec![0u8; 34 * 512];
    f.read_exact(&mut head).is_ok() && rb_core::gpt::parse(&head).is_ok_and(|parts| parts.iter().any(|p| p.name == rb_core::DATA_PART_NAME))
}

pub fn list(show_all: bool) -> Vec<Drive> {
    // No "there is no disk in the drive" pop-ups from empty card readers.
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS) };
    let volumes = volumes();
    let system_root = windows_drive_root();
    let mut out = Vec::new();
    for n in 0u32..64 {
        let path = format!(r"\\.\PhysicalDrive{n}");
        let Ok(f) = open_raw(&path, 0) else { continue };
        let Ok((size, _)) = geometry(&f) else { continue };
        if size == 0 {
            continue;
        }
        let id = identity(&f);
        let bus = id.as_ref().map_or(0, |i| i.bus);
        let usb = bus == BusTypeUsb;
        let removable = id.as_ref().is_some_and(|i| i.removable) || bus == BusTypeSd || bus == BusTypeMmc;
        if !(usb || removable || show_all) {
            continue;
        }
        let on_disk: Vec<&Volume> = volumes.iter().filter(|v| v.disks.contains(&n)).collect();
        let mounts: Vec<String> = on_disk.iter().flat_map(|v| v.mounts.iter().cloned()).collect();
        out.push(Drive {
            name: format!("Disk {n}"),
            path: path.clone(),
            size,
            vendor: id.as_ref().map(|i| i.vendor.clone()).unwrap_or_default(),
            model: id.as_ref().map(|i| i.model.clone()).unwrap_or_default(),
            removable,
            usb,
            system: mounts.iter().any(|m| m.eq_ignore_ascii_case(&system_root)),
            has_rustyboot: has_our_partition(&path) || on_disk.iter().any(|v| v.label == rb_core::DATA_LABEL),
            mounts,
        });
    }
    out
}

/// Lock and dismount every volume on a drive, then open the drive itself for writing.
/// `wipe` also removes the old partition table first, for a fresh install.
pub fn open_device(dev: &str, wipe: bool) -> Result<Target, String> {
    let number: u32 = dev.strip_prefix(r"\\.\PhysicalDrive").and_then(|n| n.parse().ok()).ok_or(r"device must look like \\.\PhysicalDriveN")?;
    let all = list(true);
    let d = all.iter().find(|d| d.path == dev).ok_or_else(|| format!("{dev} was not found"))?;
    if d.system {
        return Err(format!("{dev} holds Windows; refusing to touch it"));
    }
    let mut locked = Vec::new();
    for v in volumes().into_iter().filter(|v| v.disks.contains(&number)) {
        let shown = v.mounts.first().cloned().unwrap_or_else(|| "a partition on the drive".into());
        let f = open_raw(&v.device, GENERIC_READ | GENERIC_WRITE).map_err(|e| format!("couldn't open {shown}: {e}"))?;
        // Explorer or an antivirus scanner may have it open for a moment.
        let mut tries = 0;
        while let Err(e) = ioctl(&f, FSCTL_LOCK_VOLUME, &[], &mut []) {
            tries += 1;
            if tries >= 20 {
                return Err(format!("{shown} is in use. Close any windows or programs using the drive and try again. ({e})"));
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        // Fails harmlessly on a volume with no file system.
        let _ = ioctl(&f, FSCTL_DISMOUNT_VOLUME, &[], &mut []);
        locked.push(f);
    }
    let f = open_raw(dev, GENERIC_READ | GENERIC_WRITE).map_err(|e| format!("can't open {dev} for writing: {e}"))?;
    let (len, sector) = geometry(&f).map_err(|e| format!("{dev}: {e}"))?;
    if sector != 512 {
        return Err(format!("{dev} uses {sector}-byte sectors; only 512-byte sectors are supported right now"));
    }
    if wipe {
        // Have Windows forget the old volumes before the new layout is written. Otherwise a new
        // partition starting where an old one did can inherit its state and mount read-only.
        ioctl(&f, IOCTL_DISK_DELETE_DRIVE_LAYOUT, &[], &mut []).map_err(|e| format!("couldn't remove the old partition table from {dev}: {e}"))?;
        let _ = ioctl(&f, IOCTL_DISK_UPDATE_PROPERTIES, &[], &mut []);
        locked.clear();
    }
    Ok(Target::new(f, len, locked))
}

/// Make Windows re-read the partition table (and give the new volume a letter).
pub fn device_written(target: &Target) {
    let _ = ioctl(target.file(), IOCTL_DISK_UPDATE_PROPERTIES, &[], &mut []);
}

pub fn random_fill(buf: &mut [u8]) {
    unsafe { BCryptGenRandom(null_mut(), buf.as_mut_ptr(), buf.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
}

pub fn open_folder(path: &str) {
    let _ = Command::new("explorer.exe").arg(path).spawn();
}

/// The command that runs `exe --worker ...`; we are already elevated.
pub fn worker_command(exe: &Path) -> Command {
    let mut c = Command::new(exe);
    c.creation_flags(CREATE_NO_WINDOW);
    c
}

pub const WORKER_MISSING: &str = "Is another program blocking it?";

pub fn permission_denied(_code: Option<i32>) -> bool {
    false
}

/// A GUI-subsystem program has no console; borrow the parent's so command line use prints.
pub fn init_console() {
    unsafe {
        if GetStdHandle(STD_OUTPUT_HANDLE).is_null() {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}
