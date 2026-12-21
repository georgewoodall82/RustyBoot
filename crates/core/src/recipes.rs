//! Working out *how* to boot an ISO.
//!
//! Strategy, in order of preference:
//!   1. the image's own `loopback.cfg` (distros publish it exactly for this);
//!   2. a per-family recipe keyed on the directory layout of the image;
//!   3. a manual recipe from `rustyboot.cfg`.
//!
//! Adding a distro family is a few lines in [`family_recipe`]; adding an
//! entirely different kind of image (Windows, raw disk images, EFI
//! executables) means a new [`BootMethod`] variant.

use crate::config::IsoOverride;
use crate::grubcfg::{self, MenuEntry};
use crate::io::Storage;
use crate::iso9660::{Iso, IsoEntry};
use crate::syslinux;
use crate::udf::Udf;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Ubuntu,
    Debian,
    Fedora,
    Arch,
    OpenSuse,
    TinyCore,
    /// A Linux image without a more specific family (found via its own configs or file names).
    Linux,
    Windows,
    /// Not recognised.
    Generic,
}

impl Family {
    pub fn label(self) -> &'static str {
        match self {
            Family::Ubuntu => "Ubuntu family",
            Family::Debian => "Debian family",
            Family::Fedora => "Fedora / RHEL family",
            Family::Arch => "Arch family",
            Family::OpenSuse => "openSUSE family",
            Family::TinyCore => "Tiny Core",
            Family::Linux => "Linux",
            Family::Windows => "Windows",
            Family::Generic => "Disc image",
        }
    }
}

/// How an entry gets onto the CPU. Only Linux for now; this is the seam where
/// `ChainEfi`, `Wimboot`, ... would slot in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootMethod {
    /// Load kernel (EFI stub) + initrd(s) out of the image and start it.
    LinuxEfiStub,
    /// Windows install media: start the image's own boot manager (`kernel` is its
    /// path inside the image) on a virtual file system that serves the image's UDF tree.
    WindowsBootmgr,
    /// No Linux kernel to start, but the image has its own EFI loader (memtest86+, EFI shells,
    /// ...): start that from the same virtual disc.
    DiscLoader,
}

#[derive(Debug, Clone)]
pub struct BootEntry {
    pub title: String,
    pub method: BootMethod,
    pub kernel: String,
    pub initrds: Vec<String>,
    pub cmdline: String,
}

#[derive(Debug, Clone)]
pub struct Detected {
    pub family: Family,
    /// Human-friendly name ("Ubuntu 24.04.1 LTS").
    pub name: String,
    pub volume_id: String,
    pub entries: Vec<BootEntry>,
    pub notes: Vec<String>,
    pub source: &'static str,
}

pub struct Ctx<'a> {
    /// Path of the ISO on the data partition, with leading '/'.
    pub iso_path: &'a str,
    /// Volume label of the data partition.
    pub data_label: &'a str,
    pub over: Option<&'a IsoOverride>,
}

/// Cheap, filename-only guess used to colour list rows before inspection.
pub fn guess_family(file_name: &str) -> Family {
    let n = file_name.to_ascii_lowercase();
    let has = |s: &[&str]| s.iter().any(|x| n.contains(x));
    if has(&["alpine", "void-", "gparted", "clonezilla", "slitaz", "puppy", "gentoo"]) {
        Family::Linux
    } else if has(&["corepure", "tinycore", "tiny-core"]) {
        Family::TinyCore
    } else if has(&["ubuntu", "kubuntu", "xubuntu", "lubuntu", "mint", "pop-os", "pop_os", "elementary", "zorin", "neon"]) {
        Family::Ubuntu
    } else if has(&["debian", "kali", "tails", "parrot", "mx-", "antix", "devuan", "bodhi", "nixos"]) {
        Family::Debian
    } else if has(&["fedora", "rocky", "alma", "centos", "nobara", "bazzite", "rhel", "oracle"]) {
        Family::Fedora
    } else if has(&["arch", "manjaro", "endeavour", "garuda", "cachy", "artix", "blackarch"]) {
        Family::Arch
    } else if has(&["suse", "tumbleweed", "leap"]) {
        Family::OpenSuse
    } else if has(&["windows", "win10", "win11", "win_1", "win-1", "win7", "win8"]) {
        Family::Windows
    } else {
        Family::Generic
    }
}

pub fn inspect<S: Storage>(iso: &mut Iso<S>, ctx: &Ctx) -> Detected {
    let volume_id = iso.volume_id.clone();
    let root: Vec<String> = iso
        .read_dir(&iso.root())
        .map(|v| v.into_iter().map(|e| e.name.to_ascii_lowercase()).collect())
        .unwrap_or_default();
    let has = |n: &str| root.iter().any(|r| r == n);

    let family = if has("casper") {
        Family::Ubuntu
    } else if has("arch") || has("archiso") || iso.exists("/EFI/archiso") {
        Family::Arch
    } else if has("manjaro") {
        Family::Arch
    } else if has("liveos") || iso.exists("/images/pxeboot") {
        Family::Fedora
    } else if iso.exists("/boot/x86_64/loader/linux") {
        Family::OpenSuse
    } else if has("live") {
        Family::Debian
    } else if has("cde") && iso.exists("/boot") {
        Family::TinyCore
    } else if is_windows(iso, &volume_id, &root) {
        Family::Windows
    } else {
        Family::Generic
    };

    let name = pretty_name(iso, &volume_id, family);
    let mut d = Detected { family, name, volume_id, entries: Vec::new(), notes: Vec::new(), source: "" };

    // Manual recipe wins outright.
    if let Some(o) = ctx.over {
        if let Some(k) = &o.kernel {
            let e = BootEntry {
                title: o.name.clone().unwrap_or_else(|| "Boot".to_string()),
                method: BootMethod::LinuxEfiStub,
                kernel: k.clone(),
                initrds: o.initrds.clone(),
                cmdline: o.cmdline.clone().unwrap_or_default(),
            };
            d.entries.push(e);
            d.source = "rustyboot.cfg";
        }
        if let Some(n) = &o.name {
            d.name = n.clone();
        }
    }

    if d.entries.is_empty() {
        d.entries = from_loopback(iso, ctx, &d.volume_id);
        if !d.entries.is_empty() {
            d.source = "loopback.cfg";
        }
    }
    if d.entries.is_empty() {
        d.entries = family_recipe(iso, ctx, family, &d.volume_id);
        if !d.entries.is_empty() {
            d.source = "built-in recipe";
        }
    }
    if d.entries.is_empty() && family == Family::Windows {
        let mut udf_notes = Vec::new();
        d.entries = windows_entries(iso, &mut udf_notes);
        if !d.entries.is_empty() {
            d.source = "UDF tree";
        }
        d.notes.extend(udf_notes);
    }
    if d.entries.is_empty() && family != Family::Windows {
        let mut notes = Vec::new();
        d.entries = generic_fallback(iso, ctx, &d.volume_id, &mut d.source, &mut notes);
        // Notes here are all about kernels, so even a refused kernel means it's a Linux image.
        if family == Family::Generic && (!notes.is_empty() || !d.entries.is_empty()) {
            d.family = Family::Linux;
        }
        d.notes.extend(notes);
    }
    if d.family == Family::Windows {
        let stem = ctx.iso_path.rsplit('/').next().unwrap_or("").trim_end_matches(".iso").trim_end_matches(".ISO");
        if !stem.is_empty() && ctx.over.and_then(|o| o.name.as_ref()).is_none() {
            d.name = stem.replace('_', " ");
        }
    }
    if d.entries.is_empty() && family == Family::TinyCore && iso.exists("/boot/vmlinuz") {
        d.notes.push("This is the 32-bit Tiny Core. Download CorePure64-current.iso (or TinyCorePure64) from tinycorelinux.net instead.".to_string());
    } else if d.entries.is_empty() && family == Family::Windows {
        if d.notes.is_empty() {
            d.notes.push("Couldn't find the Windows boot manager in this image.".to_string());
        }
    } else if d.entries.is_empty() && d.notes.is_empty() {
        d.notes.push("No way to boot this image yet. Add a [section] with kernel= and initrd= to rustyboot.cfg.".to_string());
    }

    if d.entries.is_empty() && family == Family::Generic && iso.exists(DISC_LOADER) {
        d.entries.push(BootEntry { title: "Start the image's boot loader".to_string(), method: BootMethod::DiscLoader, kernel: DISC_LOADER.to_string(), initrds: Vec::new(), cmdline: String::new() });
        d.source = "EFI loader";
        d.family = Family::Generic;
        d.notes = alloc::vec!["Runs the image's own EFI loader from a virtual disc. That suits tools such as memtest86+; a Linux system started this way usually can't find its files afterwards.".to_string()];
    }

    // Placeholder expansion for manual / recipe cmdlines.
    let manual = d.source == "rustyboot.cfg";
    for e in &mut d.entries {
        e.cmdline = expand(&e.cmdline, ctx, &d.volume_id);
        if !manual && e.method == BootMethod::LinuxEfiStub {
            e.cmdline = ensure_loopback(&e.cmdline, ctx.iso_path, &alloc::format!("/dev/disk/by-label/{}", ctx.data_label));
        }
        if let Some(o) = ctx.over {
            if let Some(a) = &o.append {
                if !e.cmdline.is_empty() {
                    e.cmdline.push(' ');
                }
                e.cmdline.push_str(a);
            }
        }
    }
    if ctx.iso_path.contains(' ') && d.family != Family::Windows {
        d.notes.push("The file name contains spaces; some distros can't find the image then. Rename it if boot fails.".to_string());
    }
    d
}

/// Windows media: UDF with a tiny ISO9660 stub whose README says so, volume ids
/// like `CCCOMA_X64FRE_EN-GB_DV9`, or the usual top-level folders.
fn is_windows<S: Storage>(iso: &mut Iso<S>, volid: &str, root: &[String]) -> bool {
    let v = volid.to_ascii_uppercase();
    if v.contains("X64FRE") || v.contains("X86FRE") || v.contains("A64FRE") || v.contains("ARM64FRE") || v.starts_with("WIN") && v.contains("_X64") {
        return true;
    }
    // Install media and WinPE images alike: a Windows boot manager next to a `sources` folder, or an
    // EFI boot tree together with `bootmgr` / a `sources` folder.
    let has = |n: &str| root.iter().any(|r| r == n);
    if (has("sources") && (has("bootmgr") || has("bootmgr.efi") || has("setup.exe") || has("efi") || has("boot"))) || (has("bootmgr") && has("efi")) {
        return true;
    }
    root.len() == 1 && root[0] == "readme.txt" && iso.read_text("/README.TXT").is_some_and(|t| t.contains("UDF"))
}

fn vars(ctx: &Ctx, volid: &str) -> [(&'static str, String); 10] {
    let dev = alloc::format!("/dev/disk/by-label/{}", ctx.data_label);
    [
        ("iso", ctx.iso_path.to_string()),
        ("iso_path", ctx.iso_path.to_string()),
        ("isorel", ctx.iso_path.trim_start_matches('/').to_string()),
        ("isofile", ctx.iso_path.to_string()),
        ("isopath", ctx.iso_path.to_string()),
        ("imgdevpath", dev.clone()),
        ("dev", dev),
        ("label", ctx.data_label.to_string()),
        ("volid", volid.to_string()),
        ("root", String::new()),
    ]
}

fn expand(s: &str, ctx: &Ctx, volid: &str) -> String {
    expand_with(s, ctx, volid, &[])
}

fn expand_with(s: &str, ctx: &Ctx, volid: &str, extra: &[(String, String)]) -> String {
    let v = vars(ctx, volid);
    let mut pairs: Vec<(&str, &str)> = v.iter().map(|(k, x)| (*k, x.as_str())).collect();
    pairs.extend(extra.iter().map(|(k, x)| (k.as_str(), x.as_str())));
    // `$var` / `${var}` (GRUB configs) first, then `{var}` (our recipes and rustyboot.cfg).
    let mut out = grubcfg::substitute(s, &pairs);
    for (k, x) in &pairs {
        out = out.replace(&alloc::format!("{{{k}}}"), x);
    }
    out
}

/// Many ISOs ship a `grub.cfg` written for booting from optical media. Those
/// command lines say nothing about looking for the image on a disk, so add the
/// distro's "the ISO is a file over there" parameter when it's missing.
pub fn ensure_loopback(cmdline: &str, iso: &str, dev: &str) -> String {
    let has = |k: &str| cmdline.split_whitespace().any(|w| w.starts_with(k));
    let mentions_iso = cmdline.contains(iso);
    let mut out = cmdline.to_string();
    let mut add = |s: String| {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&s);
    };
    if has("boot=casper") || has("layerfs-path=") {
        // Ubuntu family (casper)
        if !has("iso-scan/filename=") {
            add(alloc::format!("iso-scan/filename={iso}"));
        }
    } else if has("boot=live") {
        // Debian live-boot
        if !has("findiso=") && !has("fromiso=") {
            add(alloc::format!("findiso={iso}"));
        }
    } else if has("archisobasedir=") || has("archisolabel=") || has("archisosearchuuid=") || has("misobasedir=") {
        // archiso / miso: loop-mount the ISO from a device
        if !has("img_loop=") {
            if !has("img_dev=") {
                add(alloc::format!("img_dev={dev}"));
            }
            add(alloc::format!("img_loop={iso}"));
        }
    } else if has("root=live:") || has("rd.live.image") || has("root=live") {
        // dracut dmsquash-live (Fedora, RHEL family, openSUSE live)
        if !has("iso-scan/filename=") && !mentions_iso {
            add(alloc::format!("iso-scan/filename={iso}"));
        }
    }
    out
}

fn pretty_name<S: Storage>(iso: &mut Iso<S>, volid: &str, family: Family) -> String {
    if let Some(info) = iso.read_text("/.disk/info") {
        let first = info.lines().next().unwrap_or("");
        let base = first.split(" - ").next().unwrap_or(first).trim();
        // Debian derivatives' build scripts leave "none" as the version; the volume id reads better then.
        if !base.is_empty() && !base.contains(" none ") {
            return base.to_string();
        }
    }
    if family == Family::Arch {
        if let Some(v) = iso.read_text("/arch/version") {
            return alloc::format!("Arch Linux {}", v.trim());
        }
    }
    let n: String = volid.chars().map(|c| if c == '_' { ' ' } else { c }).collect();
    if n.trim().is_empty() {
        family.label().to_string()
    } else {
        n.trim().to_string()
    }
}

const DISC_LOADER: &str = "/efi/boot/bootx64.efi";

fn windows_entries<S: Storage>(iso: &mut Iso<S>, notes: &mut Vec<String>) -> Vec<BootEntry> {
    // Real Windows media is UDF; many WinPE images are plain ISO9660. Ask whichever tree has the files.
    let exists_udf = |iso: &mut Iso<S>, paths: &[&str]| -> Option<Vec<bool>> {
        let mut u = Udf::open(iso.storage_mut()).ok()?;
        Some(paths.iter().map(|p| u.exists(p)).collect())
    };
    // A UEFI boot manager is `efi/boot/bootx64.efi` (Windows 8 and later, most WinPE), or, on Windows
    // Vista/7/Server 2008 media, only the El Torito boot app `efi/microsoft/boot/cdboot*.efi` + `bootmgr.efi`.
    const FILES: [&str; 8] = [
        "/efi/boot/bootx64.efi",
        "/sources/boot.wim",
        "/sources/install.wim",
        "/sources/install.esd",
        "/sources/install.swm",
        "/efi/microsoft/boot/cdboot_noprompt.efi",
        "/efi/microsoft/boot/cdboot.efi",
        "/bootmgr.efi",
    ];
    let in_udf = exists_udf(iso, &FILES).unwrap_or_else(|| alloc::vec![false; FILES.len()]);
    let found: Vec<bool> = FILES.iter().enumerate().map(|(i, p)| in_udf[i] || iso.exists(p)).collect();
    if !(found[0] || found[5] || found[6]) {
        notes.push("This Windows image has no 64-bit UEFI boot manager (efi/boot/bootx64.efi or efi/microsoft/boot/cdboot.efi).".to_string());
        return Vec::new();
    }
    let installer = found[2] || found[3] || found[4];
    // Vista / 7 / Server 2008 R2: only the El Torito boot app, no `efi/boot/bootx64.efi`.
    let legacy = !found[0] && (found[5] || found[6]);
    if legacy {
        notes.push("Windows 7-era media. Setup gets the ISO through the ImDisk driver. It has no USB 3 or NVMe drivers of its own: put your PC's in the \\drivers\\windows7 folder on the stick. The PC also needs legacy video (CSM) support, or Windows 7 hangs while starting.".to_string());
    } else if installer {
        notes.push("Starts Windows Setup from the image. If it complains about missing install media, press Shift+F10 and run  <drive>:\\rustyboot\\rbmount.exe  (Update boot menu in the installer adds that file to older sticks).".to_string());
    } else {
        notes.push("A Windows PE image. If it needs files from the image itself, run  <drive>:\\rustyboot\\rbmount.exe  in its command prompt to attach the ISO as a DVD drive.".to_string());
    }
    let title = if installer { "Start Windows Setup" } else { "Start Windows PE" };
    alloc::vec![BootEntry { title: title.to_string(), method: BootMethod::WindowsBootmgr, kernel: "/efi/boot/bootx64.efi".to_string(), initrds: Vec::new(), cmdline: String::new() }]
}

fn kernel_exists<S: Storage>(iso: &mut Iso<S>, p: &str) -> Option<String> {
    iso.find_glob(p).ok().map(|_| p.to_string())
}

fn from_loopback<S: Storage>(iso: &mut Iso<S>, ctx: &Ctx, volid: &str) -> Vec<BootEntry> {
    for cfg in ["/boot/grub/loopback.cfg", "/boot/grub2/loopback.cfg", "/EFI/boot/loopback.cfg", "/grub/loopback.cfg"] {
        let Some(text) = iso.read_text(cfg) else { continue };
        let mut menu: Vec<MenuEntry> = grubcfg::parse_grub(&text);
        let mut all_text = text.clone();
        // Some loopback.cfg files just redirect to the regular grub.cfg.
        if menu.is_empty() {
            for l in text.lines().map(str::trim) {
                if let Some(target) = l.strip_prefix("source ").or_else(|| l.strip_prefix("configfile ")) {
                    let target = grubcfg::strip_device(&expand(target.trim(), ctx, volid));
                    if let Some(t) = iso.read_text(&target) {
                        menu.extend(grubcfg::parse_grub(&t));
                        all_text.push('\n');
                        all_text.push_str(&t);
                    }
                }
            }
        }
        // Variables the config sets itself, e.g. `set basicgfx="nomodeset"` (first assignment wins).
        let mut extra: Vec<(String, String)> = Vec::new();
        for l in all_text.lines().map(str::trim) {
            if let Some((k, v)) = l.strip_prefix("set ").and_then(|r| r.split_once('=')) {
                let (k, v) = (k.trim(), v.trim().trim_matches(|c| c == '"' || c == '\''));
                if !k.is_empty() && !v.is_empty() && !extra.iter().any(|(n, _)| n == k) && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    extra.push((k.to_string(), v.to_string()));
                }
            }
        }
        let strip_quotes = !ctx.iso_path.contains(' ');
        let mut out = Vec::new();
        for m in menu {
            let kernel = grubcfg::strip_device(&expand(&m.kernel, ctx, volid));
            if kernel_exists(iso, &kernel).is_none() {
                continue;
            }
            let initrds: Vec<String> = m
                .initrds
                .iter()
                .map(|i| grubcfg::strip_device(&expand(i, ctx, volid)))
                .filter(|i| iso.find_glob(i).is_ok())
                .collect();
            let mut cmdline = expand_with(&m.args, ctx, volid, &extra).split_whitespace().collect::<Vec<_>>().join(" ");
            if strip_quotes {
                cmdline.retain(|c| c != '"');
            }
            out.push(BootEntry { title: m.title, method: BootMethod::LinuxEfiStub, kernel, initrds, cmdline });
        }
        if !out.is_empty() {
            return out;
        }
    }
    Vec::new()
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum KernelArch {
    X64,
    Ia32,
    /// Not a PE file at all: a kernel built without EFI stub support.
    NotEfi,
}

fn kernel_arch<S: Storage>(iso: &mut Iso<S>, path: &str) -> Option<KernelArch> {
    let e = iso.find_glob(path).ok()?;
    let mut h = [0u8; 0x400];
    let n = (e.size as usize).min(h.len());
    iso.read_file_range(&e, 0, &mut h[..n]).ok()?;
    if &h[..2] != b"MZ" {
        return Some(KernelArch::NotEfi);
    }
    let pe = u32::from_le_bytes([h[0x3c], h[0x3d], h[0x3e], h[0x3f]]) as usize;
    let m = h.get(pe + 4..pe + 6).map(|b| u16::from_le_bytes([b[0], b[1]]))?;
    Some(match m {
        0x8664 => KernelArch::X64,
        0x14c => KernelArch::Ia32,
        _ => KernelArch::NotEfi,
    })
}

/// Last resorts for images nobody wrote a recipe for: the image's own BIOS/EFI
/// boot configs (grub.cfg, isolinux.cfg, ...), then a look at the file names.
/// Entries whose kernel this firmware could never start are dropped, with a note.
fn generic_fallback<S: Storage>(iso: &mut Iso<S>, ctx: &Ctx, volid: &str, source: &mut &'static str, notes: &mut Vec<String>) -> Vec<BootEntry> {
    let mut cands: Vec<(Vec<MenuEntry>, &'static str)> = Vec::new();

    // GRUB configs (written for EFI, so the most likely to name a working kernel).
    for cfg in ["/boot/grub/grub.cfg", "/boot/grub2/grub.cfg", "/grub/grub.cfg", "/EFI/boot/grub.cfg", "/EFI/BOOT/grub.cfg"] {
        if let Some(t) = iso.read_text(cfg) {
            let m = grubcfg::parse_grub(&t);
            if !m.is_empty() {
                cands.push((m, "grub.cfg"));
                break;
            }
        }
    }
    // syslinux / isolinux configs, following INCLUDEs.
    let mut menus: Vec<MenuEntry> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut todo: Vec<String> = ["/isolinux/isolinux.cfg", "/boot/isolinux/isolinux.cfg", "/syslinux/syslinux.cfg", "/boot/syslinux/syslinux.cfg", "/isolinux.cfg", "/syslinux.cfg", "/boot/syslinux/isolinux.cfg"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let mut budget = 24;
    while !todo.is_empty() && budget > 0 {
        let p = todo.remove(0);
        let abs = if p.starts_with('/') { p.clone() } else { alloc::format!("/{p}") };
        if seen.iter().any(|s| s.eq_ignore_ascii_case(&abs)) {
            continue;
        }
        seen.push(abs.clone());
        let Some(t) = iso.read_text(&abs) else { continue };
        budget -= 1;
        let parsed = syslinux::parse(&t);
        let dir = abs.rsplit_once('/').map(|x| x.0).unwrap_or("").to_string();
        menus.extend(parsed.entries);
        for inc in parsed.includes {
            todo.push(if inc.starts_with('/') { inc } else { alloc::format!("{dir}/{inc}") });
        }
        // Entries' relative paths are resolved against the config's directory below.
        for m in menus.iter_mut() {
            m.title = m.title.trim().to_string();
        }
        if !menus.is_empty() {
            // Keep going only for INCLUDEs of the file we just parsed.
            if todo.iter().all(|t| !t.starts_with(&dir)) {
                break;
            }
        }
    }
    if !menus.is_empty() {
        cands.push((menus, "isolinux.cfg"));
    }

    let mut out: Vec<BootEntry> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    for (menu, src) in cands {
        for m in menu {
            let k = grubcfg::strip_device(&expand(&m.kernel, ctx, volid));
            let resolve = |iso: &mut Iso<S>, p: &str| -> Option<String> {
                for cand in [p.to_string(), alloc::format!("/{}", p.trim_start_matches('/')), alloc::format!("/boot/{}", p.trim_start_matches('/')), alloc::format!("/isolinux/{}", p.trim_start_matches('/'))] {
                    if iso.find_glob(&cand).is_ok() {
                        return Some(cand);
                    }
                }
                None
            };
            let Some(kernel) = resolve(iso, &k) else { continue };
            match kernel_arch(iso, &kernel) {
                Some(KernelArch::X64) => {}
                Some(KernelArch::Ia32) => {
                    if !skipped.contains(&kernel) {
                        skipped.push(kernel.clone());
                        notes.push(alloc::format!("{kernel} is a 32-bit kernel, which 64-bit UEFI firmware can't start. Look for this distro's 64-bit build."));
                    }
                    continue;
                }
                _ => {
                    if !skipped.contains(&kernel) {
                        skipped.push(kernel.clone());
                        notes.push(alloc::format!("{kernel} has no EFI stub, so UEFI firmware can't start it directly."));
                    }
                    continue;
                }
            }
            let initrds: Vec<String> = m.initrds.iter().filter_map(|i| resolve(iso, &grubcfg::strip_device(&expand(i, ctx, volid)))).collect();
            let mut cmdline = expand(&m.args, ctx, volid).split_whitespace().collect::<Vec<_>>().join(" ");
            if !ctx.iso_path.contains(' ') {
                cmdline.retain(|c| c != '"');
            }
            if out.iter().any(|e| e.kernel == kernel && e.initrds == initrds && e.cmdline == cmdline) {
                continue;
            }
            out.push(BootEntry { title: if m.title.is_empty() { "Boot".to_string() } else { m.title }, method: BootMethod::LinuxEfiStub, kernel, initrds, cmdline });
        }
        if !out.is_empty() {
            *source = src;
            notes.push("Boot entries were read from the image's own config; if one doesn't start, press F2 to adjust its command line.".to_string());
            return out;
        }
    }

    // The configs named kernels we can't run: guessing from file names would only find the same ones.
    if !skipped.is_empty() {
        return Vec::new();
    }
    // Nothing usable in any config: look for something that is shaped like a kernel.
    let guessed = scan_for_kernels(iso, notes);
    if !guessed.is_empty() {
        *source = "file names";
        notes.push("No boot config was usable, so the kernel and initrd were guessed from file names. Press F2 to adjust the command line if it doesn't start.".to_string());
    }
    guessed
}

fn scan_for_kernels<S: Storage>(iso: &mut Iso<S>, notes: &mut Vec<String>) -> Vec<BootEntry> {
    let is_kernel = |n: &str| {
        let l = n.to_ascii_lowercase();
        (l.starts_with("vmlinuz") || l.starts_with("bzimage") || l == "linux" || l == "kernel" || l.starts_with("kernel.")) && !l.ends_with(".md5") && !l.ends_with(".sig") && !l.ends_with(".txt") && !l.ends_with(".info") && !l.ends_with(".sha256")
    };
    let is_initrd = |n: &str| {
        let l = n.to_ascii_lowercase();
        (l.starts_with("initrd") || l.starts_with("initramfs") || l.contains("initrd") || l == "core.gz" || l.ends_with("core.gz")) && !l.ends_with(".md5") && !l.ends_with(".sig") && !l.ends_with(".txt") && !l.ends_with(".sha256") && !l.contains("ucode") && !l.contains("memtest")
    };
    let mut out = Vec::new();
    let mut queue: Vec<(String, IsoEntry, usize)> = alloc::vec![("".to_string(), iso.root(), 0)];
    let mut dirs_read = 0;
    let mut qi = 0;
    while qi < queue.len() && dirs_read < 300 {
        let (path, dir, depth) = queue[qi].clone();
        qi += 1;
        let Ok(list) = iso.read_dir(&dir) else { continue };
        dirs_read += 1;
        let ks: Vec<&IsoEntry> = list.iter().filter(|e| !e.is_dir && e.size > (1 << 20) && is_kernel(&e.name)).collect();
        let inits: Vec<String> = list.iter().filter(|e| !e.is_dir && is_initrd(&e.name)).map(|e| alloc::format!("{path}/{}", e.name)).collect();
        for k in ks {
            let kp = alloc::format!("{path}/{}", k.name);
            match kernel_arch(iso, &kp) {
                Some(KernelArch::X64) => out.push(BootEntry {
                    title: alloc::format!("Boot {}", if path.is_empty() { "/" } else { path.as_str() }),
                    method: BootMethod::LinuxEfiStub,
                    kernel: kp,
                    initrds: inits.iter().take(1).cloned().collect(),
                    cmdline: String::new(),
                }),
                Some(KernelArch::Ia32) => notes.push(alloc::format!("{kp} is a 32-bit kernel, which 64-bit UEFI firmware can't start.")),
                _ => {}
            }
        }
        if depth < 3 {
            for e in list.into_iter().filter(|e| e.is_dir) {
                queue.push((alloc::format!("{path}/{}", e.name), e, depth + 1));
            }
        }
    }
    out.truncate(6);
    out
}

/// Built-in knowledge for families (and images) without a usable loopback.cfg.
fn family_recipe<S: Storage>(iso: &mut Iso<S>, ctx: &Ctx, family: Family, volid: &str) -> Vec<BootEntry> {
    let mut out = Vec::new();
    let mut add = |iso: &mut Iso<S>, title: &str, kernels: &[&str], initrds: &[&str], cmdline: &str| {
        let Some(k) = kernels.iter().find_map(|k| kernel_exists(iso, k)) else { return };
        let inits: Vec<String> = initrds.iter().filter(|i| iso.find_glob(i).is_ok()).map(|s| s.to_string()).collect();
        out.push(BootEntry {
            title: title.to_string(),
            method: BootMethod::LinuxEfiStub,
            kernel: k,
            initrds: inits,
            cmdline: cmdline.to_string(),
        });
    };
    match family {
        Family::Ubuntu => add(
            iso,
            "Start live system",
            &["/casper/vmlinuz", "/casper/vmlinuz.efi"],
            &["/casper/initrd", "/casper/initrd.lz", "/casper/initrd.gz"],
            "boot=casper iso-scan/filename={iso} quiet splash ---",
        ),
        Family::Debian => add(
            iso,
            "Start live system",
            &["/live/vmlinuz", "/live/vmlinuz*"],
            &["/live/initrd.img", "/live/initrd.img*"],
            "boot=live components quiet splash findiso={iso}",
        ),
        Family::Arch => {
            // Arch, EndeavourOS, Garuda, ... (archiso). Manjaro uses a different hook set.
            if iso.exists("/manjaro") {
                add(
                    iso,
                    "Start live system",
                    &["/boot/vmlinuz-x86_64"],
                    &["/boot/initramfs-x86_64.img"],
                    "misobasedir=manjaro misolabel={volid} img_dev={dev} img_loop={iso} quiet",
                )
            } else {
                add(
                    iso,
                    "Start live system",
                    &["/arch/boot/x86_64/vmlinuz-linux", "/arch/boot/x86_64/vmlinuz-linux-lts", "/arch/boot/x86_64/vmlinuz-linux-zen"],
                    &[
                        "/arch/boot/intel-ucode.img",
                        "/arch/boot/amd-ucode.img",
                        "/arch/boot/x86_64/initramfs-linux.img",
                        "/arch/boot/x86_64/initramfs-linux-lts.img",
                        "/arch/boot/x86_64/initramfs-linux-zen.img",
                    ],
                    "archisobasedir=arch img_dev={dev} img_loop={iso}",
                )
            }
        }
        Family::Fedora => {
            if iso.exists("/LiveOS") {
                add(
                    iso,
                    "Start live system",
                    &["/images/pxeboot/vmlinuz", "/boot/x86_64/loader/linux"],
                    &["/images/pxeboot/initrd.img", "/boot/x86_64/loader/initrd"],
                    "root=live:CDLABEL={volid} rd.live.image iso-scan/filename={iso} quiet",
                );
            }
            add(
                iso,
                "Install (stage2 from image)",
                &["/images/pxeboot/vmlinuz"],
                &["/images/pxeboot/initrd.img"],
                "inst.stage2=hd:LABEL={label}:{iso} quiet",
            );
        }
        Family::OpenSuse => add(
            iso,
            "Start system",
            &["/boot/x86_64/loader/linux"],
            &["/boot/x86_64/loader/initrd"],
            "isofrom_device={dev} isofrom_system={iso} root=live:CDLABEL={volid} rd.live.image quiet",
        ),
        Family::TinyCore => add(
            iso,
            "Start Tiny Core",
            &["/boot/vmlinuz64"],
            &["/boot/corepure64.gz", "/boot/tinycore64.gz"],
            "loglevel=3 cde waitusb=5 iso=LABEL={label}/{isorel}",
        ),
        Family::Linux | Family::Windows | Family::Generic => {}
    }
    let _ = ctx;
    let _ = volid;
    out
}
