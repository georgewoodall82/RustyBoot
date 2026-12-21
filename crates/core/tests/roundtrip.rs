use rb_core::config;
use rb_core::exfat::ExFat;
use rb_core::exfat_fmt::{self, Format, Volume};
use rb_core::gpt::{self, Part};
use rb_core::io::{Slice, Storage};
use rb_core::iso9660::Iso;
use rb_core::layout;
use rb_core::recipes::{self, Ctx, Family};
use std::io::Cursor;

fn pattern(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
}

fn formatted(len: usize) -> Vec<u8> {
    let mut disk = Cursor::new(vec![0u8; len]);
    exfat_fmt::format(&mut disk, 0, len as u64, &Format { label: "RustyBoot", serial: 0xDEADBEEF, partition_sector: 2048 }).unwrap();
    disk.into_inner()
}

#[test]
fn exfat_format_write_read() {
    let mut disk = Cursor::new(formatted(48 << 20));
    let big = pattern(3_000_000, 7);
    {
        let mut vol = Volume::open(&mut disk, 0).unwrap();
        vol.put_file("/hello.txt", &mut &b"hello rusty"[..], 11).unwrap();
        vol.put_file("/isos/Fedora Live.ISO", &mut big.as_slice(), big.len() as u64).unwrap();
        vol.put_file("/isos/deeper/x.iso", &mut &b"x"[..], 1).unwrap();
    }
    let data = disk.into_inner();
    let mut vol = ExFat::open(data.as_slice()).unwrap();
    assert_eq!(vol.label, "RustyBoot");
    assert_eq!(vol.serial, 0xDEADBEEF);

    // case-insensitive lookup, nested dirs
    let e = vol.find("/ISOS/fedora live.iso").unwrap();
    assert_eq!(e.size, big.len() as u64);
    let mut f = vol.open_file(&e).unwrap();
    let mut back = vec![0u8; big.len()];
    f.read_at(0, &mut back).unwrap();
    assert_eq!(back, big);
    // unaligned partial read across cluster boundaries
    let mut part = vec![0u8; 70_000];
    f.read_at(1_234_567, &mut part).unwrap();
    assert_eq!(part, big[1_234_567..1_234_567 + 70_000]);

    let found = vol.scan(&["iso"], 4).unwrap();
    let paths: Vec<_> = found.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["/isos/deeper/x.iso", "/isos/Fedora Live.ISO"]);
    assert!(vol.find("/nope.iso").is_err());
}

#[test]
fn gpt_roundtrip_and_layout() {
    let total = 8 * 1024 * 1024 * 1024u64;
    let lay = layout::compute(total, 64, 0).unwrap();
    assert_eq!(lay.data_first, 2048);
    assert_eq!(lay.esp_bytes(), 64 << 20);
    assert_eq!(lay.esp_first % 2048, 0);
    assert!(lay.esp_last < lay.total_sectors - 33);
    assert!(layout::compute(100 << 20, 64, 0).is_none());

    let g = |n: u8| [n; 16];
    let t = gpt::build(
        lay.total_sectors,
        g(9),
        &[
            Part { type_guid: gpt::guid(gpt::GUID_BASIC_DATA), guid: g(1), first_lba: lay.data_first, last_lba: lay.data_last, name: "RustyBoot data".into() },
            Part { type_guid: gpt::guid(gpt::GUID_ESP), guid: g(2), first_lba: lay.esp_first, last_lba: lay.esp_last, name: "RustyBoot EFI".into() },
        ],
    );
    let mut head = vec![0u8; 34 * 512];
    head[..512].copy_from_slice(&t.protective_mbr);
    head[512..1024].copy_from_slice(&t.primary_header);
    head[1024..1024 + t.entries.len()].copy_from_slice(&t.entries);
    let parts = gpt::parse(&head).unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[1].name, "RustyBoot EFI");
    assert_eq!(parts[1].first_lba, lay.esp_first);
    assert_eq!(gpt::guid("C12A7328-F81F-11D2-BA4B-00A0C969E8F6")[..4], [0x28, 0x73, 0x2A, 0xC1]);
    assert_eq!(gpt::crc32(b"123456789"), 0xCBF43926);
}

#[test]
fn ubuntu_loopback_cfg() {
    let iso = std::fs::read("tests/fixtures/ubuntu-mini.iso").unwrap();
    let mut iso = Iso::open(iso.as_slice()).unwrap();
    assert_eq!(iso.volume_id, "UBUNTU_2404");
    // Rock Ridge names, case-insensitive, dot-files included
    assert!(iso.exists("/.disk/info"));
    assert!(iso.exists("/boot/grub/loopback.cfg"));
    let d = recipes::inspect(&mut iso, &Ctx { iso_path: "/isos/ubuntu.iso", data_label: "RustyBoot", over: None });
    assert_eq!(d.family, Family::Ubuntu);
    assert_eq!(d.name, "Ubuntu 24.04.1 LTS \"Noble Numbat\"");
    assert_eq!(d.source, "loopback.cfg");
    // the memtest entry points at a kernel that isn't in the image and must be dropped
    assert_eq!(d.entries.len(), 2);
    assert_eq!(d.entries[0].kernel, "/casper/vmlinuz");
    assert_eq!(d.entries[0].initrds, ["/casper/initrd"]);
    assert_eq!(d.entries[0].cmdline, "iso-scan/filename=/isos/ubuntu.iso --- quiet splash");
}

#[test]
fn arch_family_recipe_and_overrides() {
    let iso = std::fs::read("tests/fixtures/arch-mini.iso").unwrap();
    let mut iso = Iso::open(iso.as_slice()).unwrap();
    let d = recipes::inspect(&mut iso, &Ctx { iso_path: "/arch.iso", data_label: "RustyBoot", over: None });
    assert_eq!(d.family, Family::Arch);
    assert_eq!(d.name, "Arch Linux 2024.12.01");
    assert_eq!(d.source, "built-in recipe");
    let e = &d.entries[0];
    assert_eq!(e.kernel, "/arch/boot/x86_64/vmlinuz-linux");
    assert_eq!(e.initrds, ["/arch/boot/intel-ucode.img", "/arch/boot/x86_64/initramfs-linux.img"]);
    assert_eq!(e.cmdline, "archisobasedir=arch img_dev=/dev/disk/by-label/RustyBoot img_loop=/arch.iso");

    let cfg = config::parse("timeout = 3\ndefault = arch.iso\n[arch.iso]\nappend = nomodeset\n");
    assert_eq!(cfg.timeout, 3);
    let d = recipes::inspect(&mut iso, &Ctx { iso_path: "/arch.iso", data_label: "RustyBoot", over: cfg.for_file("ARCH.iso") });
    assert!(d.entries[0].cmdline.ends_with("img_loop=/arch.iso nomodeset"));
}

#[test]
fn iso_inside_exfat_file() {
    // The real boot path: ISO read through an exFAT file's extents.
    let iso = std::fs::read("tests/fixtures/ubuntu-mini.iso").unwrap();
    let mut disk = Cursor::new(formatted(48 << 20));
    Volume::open(&mut disk, 0).unwrap().put_file("/ubuntu.iso", &mut iso.as_slice(), iso.len() as u64).unwrap();
    let data = disk.into_inner();
    let mut vol = ExFat::open(Slice { length: data.len() as u64, start: 0, inner: data.as_slice() }).unwrap();
    let e = vol.find("/ubuntu.iso").unwrap();
    let f = vol.open_file(&e).unwrap();
    let mut iso = Iso::open(f).unwrap();
    let d = recipes::inspect(&mut iso, &Ctx { iso_path: "/ubuntu.iso", data_label: vol_label(), over: None });
    assert_eq!(d.entries.len(), 2);
}

fn vol_label() -> &'static str {
    "RustyBoot"
}

#[test]
fn loopback_parameters_are_added_when_missing() {
    use rb_core::recipes::ensure_loopback as fix;
    let dev = "/dev/disk/by-label/RustyBoot";
    // Fedora's CD-oriented grub.cfg (the real-world bug): needs iso-scan
    assert_eq!(fix("quiet rhgb root=live:CDLABEL=Fedora-CSMC-Live-45 rd.live.image", "/f.iso", dev), "quiet rhgb root=live:CDLABEL=Fedora-CSMC-Live-45 rd.live.image iso-scan/filename=/f.iso");
    // already correct: untouched
    assert_eq!(fix("boot=casper iso-scan/filename=/u.iso quiet", "/u.iso", dev), "boot=casper iso-scan/filename=/u.iso quiet");
    assert_eq!(fix("boot=live components", "/d.iso", dev), "boot=live components findiso=/d.iso");
    assert_eq!(fix("archisobasedir=arch archisosearchuuid=2024", "/a.iso", dev), "archisobasedir=arch archisosearchuuid=2024 img_dev=/dev/disk/by-label/RustyBoot img_loop=/a.iso");
    // not a recognised live system: leave alone
    assert_eq!(fix("root=/dev/sda1 ro", "/x.iso", dev), "root=/dev/sda1 ro");
}

#[test]
fn syslinux_config_is_parsed() {
    let cfg = "UI menu.c32\nDEFAULT live\nLABEL live\n  MENU LABEL ^Live_System\n  KERNEL /casper/vmlinuz\n  APPEND initrd=/casper/initrd,/casper/ucode quiet splash\nLABEL hd\n  COM32 chain.c32\n  APPEND hd0\nLABEL mem\n  KERNEL /boot/memtest\nLABEL tc\n  LINUX /boot/vmlinuz64\n  INITRD /boot/core.gz\n  APPEND -\nINCLUDE live.cfg\n";
    let p = rb_core::syslinux::parse(cfg);
    assert_eq!(p.includes, ["live.cfg"]);
    assert_eq!(p.entries.len(), 2);
    assert_eq!(p.entries[0].title, "Live System");
    assert_eq!(p.entries[0].initrds, ["/casper/initrd", "/casper/ucode"]);
    assert_eq!(p.entries[0].args, "quiet splash");
    assert_eq!(p.entries[1].kernel, "/boot/vmlinuz64");
    assert_eq!(p.entries[1].initrds, ["/boot/core.gz"]);
    assert_eq!(p.entries[1].args, "");
}

#[test]
fn default_config_changes_nothing_until_uncommented() {
    use rb_core::config::{parse, DEFAULT_CONFIG};
    let c = parse(DEFAULT_CONFIG);
    assert_eq!((c.timeout, c.default.is_none(), c.accent, c.scan_depth, c.loader.is_none(), c.debug, c.overrides.len()), (0, true, None, None, true, false, 0));
    assert!(!c.windows_bypass);
    // Un-commenting every `#key = value` line must parse cleanly into real settings.
    let on: String = DEFAULT_CONFIG
        .lines()
        .map(|l| match l.strip_prefix('#') {
            Some(r) if r.contains(" = ") || r.starts_with('[') || r.contains("  = ") => r.to_string(),
            _ => l.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n");
    let c = parse(&on);
    assert_eq!(c.default.as_deref(), Some("my-distro.iso"));
    assert_eq!(c.accent, Some(0xe8672c));
    assert_eq!(c.scan_depth, Some(6));
    assert_eq!(c.loader.as_deref(), Some("auto"));
    assert!(parse("windows_bypass = true").windows_bypass);
    let o = c.for_file("my-distro.iso").expect("section");
    assert_eq!(o.name.as_deref(), Some("My Distro"));
    assert_eq!(o.append.as_deref(), Some("nomodeset"));
    assert_eq!(o.kernel.as_deref(), Some("/boot/vmlinuz"));
    assert_eq!(o.cmdline.as_deref(), Some("quiet splash iso-scan/filename={iso}"));
}
