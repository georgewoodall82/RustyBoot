//! Linux: drives from sysfs, `pkexec` for privileges.

use crate::drives::Drive;
use crate::target::Target;
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::path::Path;
use std::process::Command;

fn read(p: impl AsRef<Path>) -> String {
    fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// `(device path, mountpoint)` pairs from /proc/self/mounts.
fn mounts() -> Vec<(String, String)> {
    read("/proc/self/mounts")
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let dev = it.next()?;
            let mp = it.next()?;
            dev.starts_with("/dev/").then(|| (dev.to_string(), mp.replace("\\040", " ")))
        })
        .collect()
}

/// Name of the disk that owns /dev/<partition> (`sdb1` → `sdb`), via sysfs.
fn parent_disk(dev: &str) -> Option<String> {
    let name = Path::new(dev).file_name()?.to_str()?;
    let link = fs::canonicalize(format!("/sys/class/block/{name}")).ok()?;
    if link.join("partition").exists() {
        link.parent()?.file_name()?.to_str().map(String::from)
    } else {
        Some(name.to_string())
    }
}

/// Disks that carry one of our partitions (matched by GPT name or filesystem label).
fn labelled_disks(names: &[&str]) -> HashSet<String> {
    let mut set = HashSet::new();
    for dir in ["/dev/disk/by-label", "/dev/disk/by-partlabel"] {
        let Ok(rd) = fs::read_dir(dir) else { continue };
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().replace("\\x20", " ");
            if names.contains(&n.as_str()) {
                if let Ok(t) = fs::canonicalize(e.path()) {
                    if let Some(d) = parent_disk(&t.to_string_lossy()) {
                        set.insert(d);
                    }
                }
            }
        }
    }
    set
}

pub fn list(show_all: bool) -> Vec<Drive> {
    let mounts = mounts();
    let mut by_disk: std::collections::HashMap<String, Vec<String>> = Default::default();
    let mut system: HashSet<String> = HashSet::new();
    for (dev, mp) in &mounts {
        if let Some(d) = parent_disk(dev) {
            if matches!(mp.as_str(), "/" | "/boot" | "/boot/efi" | "/home" | "/usr" | "/var" | "/efi") {
                system.insert(d.clone());
            }
            by_disk.entry(d).or_default().push(mp.clone());
        }
    }
    let installed = labelled_disks(&[rb_core::DATA_PART_NAME, rb_core::ESP_PART_NAME, rb_core::ESP_LABEL]);
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir("/sys/block") else { return out };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if ["loop", "ram", "zram", "dm-", "md", "sr", "nbd", "fd"].iter().any(|p| name.starts_with(p)) {
            continue;
        }
        let base = e.path();
        let size = read(base.join("size")).parse::<u64>().unwrap_or(0) * 512;
        if size == 0 {
            continue;
        }
        let removable = read(base.join("removable")) == "1";
        let real = fs::canonicalize(&base).unwrap_or_default();
        let usb = real.to_string_lossy().contains("/usb");
        if !(usb || removable || show_all) {
            continue;
        }
        out.push(Drive {
            path: format!("/dev/{name}"),
            size,
            vendor: read(base.join("device/vendor")),
            model: read(base.join("device/model")),
            removable,
            usb,
            mounts: by_disk.get(&name).cloned().unwrap_or_default(),
            system: system.contains(&name),
            has_rustyboot: installed.contains(&name),
            name,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Unmount a whole drive and open it for writing. `wipe` marks a fresh install, which needs
/// nothing extra here.
pub fn open_device(dev: &str, _wipe: bool) -> Result<Target, String> {
    if !dev.starts_with("/dev/") {
        return Err("device must be under /dev".into());
    }
    let meta = fs::metadata(dev).map_err(|e| format!("{dev}: {e}"))?;
    if !meta.file_type().is_block_device() {
        return Err(format!("{dev} is not a block device"));
    }
    let all = list(true);
    let d = all.iter().find(|d| d.path == dev).ok_or_else(|| format!("{dev} is not a whole disk"))?;
    if d.system {
        return Err(format!("{dev} holds the running system; refusing to touch it"));
    }
    for mp in &d.mounts {
        let c = std::ffi::CString::new(mp.as_str()).map_err(|e| e.to_string())?;
        if unsafe { libc::umount2(c.as_ptr(), 0) } != 0 {
            return Err(format!("couldn't unmount {mp}: {}", io::Error::last_os_error()));
        }
    }
    // O_EXCL on a block device fails if anything else (a mount, another tool) holds it.
    let mut f = OpenOptions::new().read(true).write(true).custom_flags(libc::O_EXCL).open(dev).map_err(|e| format!("can't open {dev} for writing: {e}"))?;
    let mut ssz: libc::c_int = 0;
    if unsafe { libc::ioctl(f.as_raw_fd(), 0x1268 /* BLKSSZGET */, &mut ssz) } == 0 && ssz != 512 {
        return Err(format!("{dev} uses {ssz}-byte sectors; only 512-byte sectors are supported right now"));
    }
    let len = f.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    Ok(Target::new(f, len, Vec::new()))
}

/// Ask the kernel to re-read the partition table.
pub fn device_written(target: &Target) {
    const BLKRRPART: libc::c_ulong = 0x125F;
    unsafe {
        libc::ioctl(target.file().as_raw_fd(), BLKRRPART);
    }
}

pub fn random_fill(buf: &mut [u8]) {
    if let Ok(mut f) = File::open("/dev/urandom") {
        let _ = f.read_exact(buf);
    }
}

pub fn open_folder(path: &str) {
    let _ = Command::new("xdg-open").arg(path).spawn();
}

/// The command that runs `exe --worker ...` with the rights to write drives.
pub fn worker_command(exe: &Path) -> Command {
    if unsafe { libc::geteuid() } == 0 {
        Command::new(exe)
    } else {
        // Inside an AppImage the executable sits on a mount that root can't read; run the image itself.
        let exe = std::env::var_os("APPIMAGE").map(std::path::PathBuf::from).unwrap_or_else(|| exe.to_path_buf());
        let mut c = Command::new("pkexec");
        c.arg(exe);
        c
    }
}

pub const WORKER_MISSING: &str = "Is polkit (pkexec) installed?";

/// `pkexec` exit codes for "not authorised" and "dialog dismissed".
pub fn permission_denied(code: Option<i32>) -> bool {
    matches!(code, Some(126) | Some(127))
}

pub fn init_console() {}
