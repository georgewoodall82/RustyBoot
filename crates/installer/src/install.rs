//! The actual installation: partition, format, copy the boot menu.
//! Works on a block device or a plain image file, so it can be tested
//! without touching real hardware.

use rb_core::exfat_fmt;
use rb_core::exfat::ExFat;
use rb_core::gpt::{self, Part};
use rb_core::io::Slice;
use rb_core::layout::{self, Layout, MIB, SECTOR};
use crate::platform;
use crate::target::Target;
use std::io::{self, Read, Seek, SeekFrom, Write};

/// The boot menu, built by `build.rs` and embedded here.
pub static BOOT_EFI: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rustyboot.efi"));

pub const STEPS: &[&str] = &["Preparing the drive", "Writing the partition table", "Formatting the data partition", "Installing the boot menu", "Verifying"];

#[derive(Clone, Debug)]
pub struct Options {
    pub label: String,
    pub esp_mib: u64,
    pub reserve_mib: u64,
}

impl Default for Options {
    fn default() -> Self {
        Self { label: rb_core::DATA_LABEL.into(), esp_mib: 64, reserve_mib: 0 }
    }
}

pub type Emit<'a> = &'a mut dyn FnMut(usize, &str);

fn err(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

/// A window `[base, base+len)` of a file, usable by `fatfs` as a whole disk.
pub struct Window<'a> {
    file: &'a Target,
    base: u64,
    len: u64,
    pos: u64,
}

impl<'a> Window<'a> {
    pub fn new(file: &'a Target, base: u64, len: u64) -> Self {
        Self { file, base, len, pos: 0 }
    }
}

impl Read for Window<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min((self.len - self.pos.min(self.len)) as usize);
        self.file.read_exact_at(&mut buf[..n], self.base + self.pos)?;
        self.pos += n as u64;
        Ok(n)
    }
}
impl Write for Window<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = buf.len().min((self.len - self.pos.min(self.len)) as usize);
        if n == 0 && !buf.is_empty() {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "write past end of partition"));
        }
        self.file.write_all_at(&buf[..n], self.base + self.pos)?;
        self.pos += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl Seek for Window<'_> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let p = match from {
            SeekFrom::Start(p) => p as i128,
            SeekFrom::End(d) => self.len as i128 + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if p < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = p as u64;
        Ok(self.pos)
    }
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    platform::random_fill(&mut b);
    b
}

fn random_guid() -> [u8; 16] {
    let mut g = random_bytes::<16>();
    g[7] = g[7] & 0x0F | 0x40; // version 4
    g[8] = g[8] & 0x3F | 0x80; // variant 1
    g
}

fn zero(file: &Target, off: u64, len: u64) -> io::Result<()> {
    let z = vec![0u8; (1 << 20).min(len as usize)];
    let mut done = 0;
    while done < len {
        let n = (len - done).min(z.len() as u64) as usize;
        file.write_all_at(&z[..n], off + done)?;
        done += n as u64;
    }
    Ok(())
}

/// Files that let Windows Setup find the install files inside an ISO (see `crates/winhelper`).
const RBMOUNT: &[u8] = include_bytes!("../../../assets/rbmount.exe");

/// ImDisk, for Windows 7-era Setup which can't open ISO files itself (see `assets/imdisk/SOURCE.md`).
const IMDISK: [(&str, &[u8]); 6] = [
    ("imdisk.sys", include_bytes!("../../../assets/imdisk/imdisk.sys")),
    ("imdisk.exe", include_bytes!("../../../assets/imdisk/imdisk.exe")),
    ("imdisk.cpl", include_bytes!("../../../assets/imdisk/imdisk.cpl")),
    ("readme.txt", include_bytes!("../../../assets/imdisk/readme.txt")),
    ("gpl.txt", include_bytes!("../../../assets/imdisk/gpl.txt")),
    ("SOURCE.md", include_bytes!("../../../assets/imdisk/SOURCE.md")),
];

/// Copy the Windows helper onto the data partition. `rbmount.exe` is always refreshed; the
/// answer file is only added when there isn't one (the user may have their own).
fn write_windows_helpers(file: &Target, lay: &Layout) -> io::Result<()> {
    let mut w = Window::new(file, lay.data_first * SECTOR, lay.data_bytes());
    let mut vol = exfat_fmt::Volume::open(&mut w, 0)?;
    // Sticks made by early builds are read-only on Windows until this is fixed.
    vol.repair_upcase()?;
    vol.put_file("/rustyboot/rbmount.exe", &mut &RBMOUNT[..], RBMOUNT.len() as u64)?;
    for (name, data) in IMDISK {
        vol.put_file(&format!("/rustyboot/imdisk/{name}"), &mut &data[..], data.len() as u64)?;
    }
    if !vol.file_exists("/autounattend.xml")? {
        let x = rb_core::config::WINDOWS_AUTOUNATTEND;
        vol.put_file("/autounattend.xml", &mut x.as_bytes(), x.len() as u64)?;
    }
    Ok(())
}

/// Full install: wipes the target.
pub fn install(file: &Target, total_bytes: u64, opts: &Options, emit: Emit) -> io::Result<()> {
    emit(0, "Preparing the drive");
    let lay = layout::compute(total_bytes, opts.esp_mib, opts.reserve_mib).ok_or_else(|| err("This drive is too small. RustyBoot needs at least ~1 GB."))?;
    // Kill old signatures at both ends (stale GPT backups, ISO-hybrid boot records, ...).
    zero(file, 0, MIB.min(total_bytes))?;
    zero(file, total_bytes.saturating_sub(MIB) / SECTOR * SECTOR, MIB.min(total_bytes))?;

    emit(1, "Writing the partition table");
    let table = gpt::build(
        lay.total_sectors,
        random_guid(),
        &[
            Part { type_guid: gpt::guid(gpt::GUID_BASIC_DATA), guid: random_guid(), first_lba: lay.data_first, last_lba: lay.data_last, name: rb_core::DATA_PART_NAME.into() },
            Part { type_guid: gpt::guid(gpt::GUID_ESP), guid: random_guid(), first_lba: lay.esp_first, last_lba: lay.esp_last, name: rb_core::ESP_PART_NAME.into() },
        ],
    );
    file.write_all_at(&table.protective_mbr, 0)?;
    file.write_all_at(&table.primary_header, SECTOR)?;
    file.write_all_at(&table.entries, 2 * SECTOR)?;
    file.write_all_at(&table.entries, (lay.total_sectors - 33) * SECTOR)?;
    file.write_all_at(&table.backup_header, (lay.total_sectors - 1) * SECTOR)?;

    emit(2, "Formatting the data partition");
    let mut w = Window::new(file, lay.data_first * SECTOR, lay.data_bytes());
    let serial = u32::from_le_bytes(random_bytes::<4>());
    exfat_fmt::format(&mut w, 0, lay.data_bytes(), &exfat_fmt::Format { label: &opts.label, serial, partition_sector: lay.data_first })?;

    // A commented-out settings file, so there is something to edit without reading docs.
    {
        let mut w = Window::new(file, lay.data_first * SECTOR, lay.data_bytes());
        let mut vol = exfat_fmt::Volume::open(&mut w, 0)?;
        let text = rb_core::config::DEFAULT_CONFIG;
        vol.put_file("/rustyboot.cfg", &mut text.as_bytes(), text.len() as u64)?;
    }
    write_windows_helpers(file, &lay)?;

    emit(3, "Installing the boot menu");
    write_esp(file, &lay)?;
    file.sync_all()?;

    emit(4, "Verifying");
    verify(file, &lay, &opts.label)?;
    Ok(())
}

/// Replace only the boot menu; the data partition and its ISOs are untouched.
pub fn update(file: &Target, emit: Emit) -> io::Result<()> {
    emit(0, "Preparing the drive");
    let mut head = vec![0u8; 34 * SECTOR as usize];
    file.read_exact_at(&mut head, 0)?;
    let parts = gpt::parse(&head).map_err(|e| err(format!("This drive has no RustyBoot partition table ({e}).")))?;
    let esp = parts
        .iter()
        .find(|p| p.name == rb_core::ESP_PART_NAME && p.type_guid == gpt::guid(gpt::GUID_ESP))
        .ok_or_else(|| err("No RustyBoot boot partition found on this drive. Use Install instead."))?;
    let data = parts.iter().find(|p| p.name == rb_core::DATA_PART_NAME).ok_or_else(|| err("No RustyBoot data partition found."))?;
    let lay = Layout {
        total_sectors: 0,
        data_first: data.first_lba,
        data_last: data.last_lba,
        esp_first: esp.first_lba,
        esp_last: esp.last_lba,
    };
    emit(3, "Installing the boot menu");
    write_esp(file, &lay)?;
    // Best effort: an older stick gains the Windows helper, a damaged data partition doesn't block the update.
    let _ = write_windows_helpers(file, &lay);
    file.sync_all()?;
    emit(4, "Verifying");
    verify_esp(file, &lay)?;
    Ok(())
}

fn write_esp(file: &Target, lay: &Layout) -> io::Result<()> {
    let len = lay.esp_bytes();
    let mut w = Window::new(file, lay.esp_first * SECTOR, len);
    let label = *b"RBOOT-EFI  ";
    let try_format = |w: &mut Window, ty| fatfs::format_volume(w, fatfs::FormatVolumeOptions::new().volume_label(label).volume_id(u32::from_le_bytes(random_bytes::<4>())).fat_type(ty));
    if try_format(&mut w, fatfs::FatType::Fat32).is_err() {
        w.seek(SeekFrom::Start(0))?;
        try_format(&mut w, fatfs::FatType::Fat16)?;
    }
    w.seek(SeekFrom::Start(0))?;
    let fs = fatfs::FileSystem::new(w, fatfs::FsOptions::new())?;
    {
        let root = fs.root_dir();
        let efi = root.create_dir("EFI")?;
        let boot = efi.create_dir("BOOT")?;
        let ours = efi.create_dir("RUSTYBOOT")?;
        boot.create_file("BOOTX64.EFI")?.write_all(BOOT_EFI)?;
        ours.create_file("RUSTYBOOT.EFI")?.write_all(BOOT_EFI)?;
        ours.create_file("VERSION")?.write_all(concat!(env!("CARGO_PKG_VERSION"), "\n").as_bytes())?;
    }
    fs.unmount()?;
    Ok(())
}

fn verify_esp(file: &Target, lay: &Layout) -> io::Result<()> {
    let w = Window::new(file, lay.esp_first * SECTOR, lay.esp_bytes());
    let fs = fatfs::FileSystem::new(w, fatfs::FsOptions::new())?;
    let mut f = fs.root_dir().open_file("EFI/BOOT/BOOTX64.EFI")?;
    let mut back = Vec::new();
    f.read_to_end(&mut back)?;
    if back != BOOT_EFI {
        return Err(err("Boot menu verification failed: contents differ after writing."));
    }
    Ok(())
}

fn verify(file: &Target, lay: &Layout, label: &str) -> io::Result<()> {
    let data = Slice { inner: file, start: lay.data_first * SECTOR, length: lay.data_bytes() };
    let vol = ExFat::open(data).map_err(|e| err(format!("Data partition verification failed: {e}")))?;
    if vol.label != label {
        return Err(err("Data partition label mismatch after formatting."));
    }
    verify_esp(file, lay)
}
