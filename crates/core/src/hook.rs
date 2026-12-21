//! Initramfs add-ons for images that can't find themselves in a file.
//!
//! Most live systems take a "the ISO is a file over there" kernel parameter (see
//! [`crate::recipes::ensure_loopback`]). Some only ever look for a real disc: the
//! Debian installer and Alpine among them. For those, the boot menu appends a
//! tiny cpio archive to the initrd and starts it first with `rdinit=`. Its script
//! maps the image straight off the raw drive (a loop device at the ISO's byte
//! offset, set up by `crates/loophelper`), so no exFAT driver is needed, then
//! hands over to the real init.

use crate::io::Storage;
use crate::iso9660::Iso;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Where the image lives on the whole drive. Only possible for unfragmented files.
#[derive(Debug, Clone, Copy)]
pub struct Location {
    pub offset: u64,
    pub size: u64,
}

pub struct Hook {
    /// A newc cpio archive to append to the initrd.
    pub cpio: Vec<u8>,
    /// Kernel parameter that makes the archive's script run first.
    pub param: &'static str,
    pub name: &'static str,
}

/// Loop device setup: the Debian installer has no `losetup` and its `mount` takes no offset.
const RBLOOP: &[u8] = include_bytes!("../../../assets/rbloop");

const PARAM: &str = "rdinit=/rustyboot/init";

/// Finds the drive that holds the image, by looking for the ISO9660 signature and
/// this image's creation date at the expected offset. Sourced by the other scripts.
const FIND: &str = r#"rb_find_disk() {
	rb_tries=0
	while [ "$rb_tries" -lt 30 ]; do
		for s in /sys/class/block/*; do
			[ -e "$s/partition" ] && continue
			d=${s##*/}
			case $d in loop*|ram*|zram*) continue ;; esac
			[ -b "/dev/$d" ] || continue
			sig=$($BB dd if="/dev/$d" bs=2048 skip=$((RB_OFFSET / 2048 + 16)) count=1 2>/dev/null | $BB dd bs=1 skip=1 count=5 2>/dev/null)
			[ "$sig" = CD001 ] || continue
			stamp=$($BB dd if="/dev/$d" bs=2048 skip=$((RB_OFFSET / 2048 + 16)) count=1 2>/dev/null | $BB dd bs=1 skip=813 count=16 2>/dev/null)
			[ "$stamp" = "$RB_STAMP" ] || continue
			echo "/dev/$d"
			return 0
		done
		rb_tries=$((rb_tries + 1))
		$BB sleep 1
	done
	return 1
}
"#;

/// debian-installer: teach `cdrom-detect` to mount the image once drivers are up.
const DEBIAN_INIT: &str = r#"#!/bin/sh
p=/var/lib/dpkg/info/cdrom-detect.postinst
[ -f $p ] && sed -i '/Searching for Debian installation media/i /rustyboot/mount-cdrom && { set_suite_and_codename; exit 0; }' $p
exec /init "$@"
"#;

const DEBIAN_MOUNT: &str = r#"#!/bin/sh
. /rustyboot/conf
BB=
. /rustyboot/find.sh
# The installer's initrd has no loop driver; the image ships it as a package.
for u in /rustyboot/pkg/*.udeb; do
	[ -f "$u" ] && udpkg --unpack "$u"
done
depmod -a 2>/dev/null
modprobe loop 2>/dev/null
dev=$(rb_find_disk) || { logger -t rustyboot "the drive holding the image was not found"; exit 1; }
mkdir -p /cdrom
loop=$(/rustyboot/rbloop "$dev" $RB_OFFSET $RB_SIZE) || { logger -t rustyboot "no loop device for $dev"; exit 1; }
mount -t iso9660 -o ro "$loop" /cdrom || { logger -t rustyboot "mounting the image from $dev failed"; exit 1; }
logger -t rustyboot "mounted the image from $dev"
"#;

/// Alpine: attach the image as a loop device; its init then finds it like any disc.
const ALPINE_INIT: &str = r#"#!/bin/sh
. /rustyboot/conf
BB=/bin/busybox
. /rustyboot/find.sh
$BB mkdir -p /proc /sys /dev
$BB mount -t proc proc /proc
$BB mount -t sysfs sysfs /sys
$BB mount -t devtmpfs devtmpfs /dev
for m in loop sd-mod usb-storage uas xhci-pci ehci-pci ahci nvme mmc_block sdhci-pci isofs; do
	$BB modprobe -q $m
done
if dev=$(rb_find_disk); then
	/rustyboot/rbloop "$dev" $RB_OFFSET $RB_SIZE >/dev/null
else
	echo "rustyboot: the drive holding the image was not found"
fi
$BB umount /sys
$BB umount /proc
exec /init "$@"
"#;

/// Build the add-on for booting `kernel` from this image, or `None` if it doesn't need one.
pub fn for_image<S: Storage>(iso: &mut Iso<S>, kernel: &str, at: Location) -> Option<Hook> {
    // Primary volume descriptor, bytes 813..829: creation date, unique per build.
    let mut stamp = [0u8; 16];
    iso.storage_mut().read_at(16 * 2048 + 813, &mut stamp).ok()?;
    if at.offset % 2048 != 0 || !stamp.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let conf = format!("RB_OFFSET={}\nRB_SIZE={}\nRB_STAMP={}\n", at.offset, at.size, core::str::from_utf8(&stamp).ok()?);

    let mut cpio = Cpio::default();
    cpio.dir("rustyboot");
    cpio.file("rustyboot/conf", 0o644, conf.as_bytes());
    cpio.file("rustyboot/find.sh", 0o644, FIND.as_bytes());
    cpio.file("rustyboot/rbloop", 0o755, RBLOOP);

    let name = if is_debian_installer(iso, kernel) {
        cpio.file("rustyboot/init", 0o755, DEBIAN_INIT.as_bytes());
        cpio.file("rustyboot/mount-cdrom", 0o755, DEBIAN_MOUNT.as_bytes());
        cpio.dir("rustyboot/pkg");
        for (path, file) in loop_udebs(iso) {
            let e = iso.find(&path).ok()?;
            let data = iso.read_file(&e, 16 << 20).ok()?;
            cpio.file(&format!("rustyboot/pkg/{file}"), 0o644, &data);
        }
        "Debian installer"
    } else if iso.exists("/.alpine-release") {
        cpio.file("rustyboot/init", 0o755, ALPINE_INIT.as_bytes());
        "Alpine"
    } else {
        return None;
    };
    Some(Hook { cpio: cpio.finish(), param: PARAM, name })
}

/// d-i media, and the kernel being started is the installer's (live images carry both).
fn is_debian_installer<S: Storage>(iso: &mut Iso<S>, kernel: &str) -> bool {
    kernel.to_ascii_lowercase().starts_with("/install") && iso.exists("/.disk/info") && iso.exists("/dists") && !iso.exists("/casper")
}

fn loop_udebs<S: Storage>(iso: &mut Iso<S>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for dir in ["/pool/main/l/linux-signed-amd64", "/pool/main/l/linux"] {
        let Ok(d) = iso.find(dir) else { continue };
        let Ok(list) = iso.read_dir(&d) else { continue };
        for e in list {
            if !e.is_dir && e.name.starts_with("loop-modules-") && e.name.ends_with(".udeb") {
                out.push((format!("{dir}/{}", e.name), e.name.clone()));
            }
        }
    }
    out
}

/// Add the parameter before any `---`: what follows it is copied to the installed system.
pub fn add_param(cmdline: &str, param: &str) -> String {
    let mut words: Vec<&str> = cmdline.split_whitespace().collect();
    let at = words.iter().position(|w| *w == "---").unwrap_or(words.len());
    words.insert(at, param);
    words.join(" ")
}

#[derive(Default)]
struct Cpio {
    out: Vec<u8>,
    ino: u32,
}

impl Cpio {
    fn entry(&mut self, name: &str, mode: u32, data: &[u8]) {
        self.ino += 1;
        let fields = [self.ino, mode, 0, 0, 1, 0, data.len() as u32, 0, 0, 0, 0, name.len() as u32 + 1, 0];
        self.out.extend_from_slice(b"070701");
        for f in fields {
            self.out.extend_from_slice(format!("{f:08X}").as_bytes());
        }
        self.out.extend_from_slice(name.as_bytes());
        self.out.push(0);
        self.pad();
        self.out.extend_from_slice(data);
        self.pad();
    }
    fn pad(&mut self) {
        while self.out.len() % 4 != 0 {
            self.out.push(0);
        }
    }
    fn dir(&mut self, name: &str) {
        self.entry(name, 0o040755, &[]);
    }
    fn file(&mut self, name: &str, perm: u32, data: &[u8]) {
        self.entry(name, 0o100000 | perm, data);
    }
    fn finish(mut self) -> Vec<u8> {
        self.entry("TRAILER!!!", 0, &[]);
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn param_goes_before_the_separator() {
        assert_eq!(add_param("vga=788 --- quiet", "a=1"), "vga=788 a=1 --- quiet");
        assert_eq!(add_param("quiet", "a=1"), "quiet a=1");
    }

    #[test]
    fn cpio_is_aligned_and_terminated() {
        let mut c = Cpio::default();
        c.dir("d");
        c.file("d/f", 0o755, b"abc");
        let out = c.finish();
        assert!(out.starts_with(b"070701") && out.len() % 4 == 0);
        assert!(out.windows(10).any(|w| w == b"TRAILER!!!"));
    }
}
