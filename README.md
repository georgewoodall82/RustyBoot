<p align="center">
  <img src="packaging/rustyboot.svg" width="96" alt="">
</p>

<h1 align="center">RustyBoot</h1>

<p align="center">
  A multiboot USB stick, written in Rust.<br>
  Install it once, then <b>copy ISO files onto the stick</b> like on any USB drive. Boot from it and pick one.
</p>

<p align="center">
  <a href="https://github.com/georgewoodall82/RustyBoot/releases/latest"><b>Download</b></a> ·
  <a href="#installation">Installation</a> ·
  <a href="#using-it">Using it</a> ·
  <a href="#what-boots">What boots</a>
</p>

![The RustyBoot boot menu](docs/screenshots/boot-menu.png)

* **No re-flashing, no extracting.** The stick stays a normal exFAT drive; ISOs are just files on it.
* **A readable boot menu** with type-to-filter, per-image boot entries and an editable kernel command line.
* **Linux and Windows** install and live images, plus tools with their own EFI loader such as memtest86+.
* **An installer for Linux and Windows** that updates the boot menu later without touching your ISOs.

## Installation

You need a USB drive (**everything on it is erased**), and a 64-bit UEFI PC to boot it with **Secure Boot turned off**.

### Linux

1. Download `RustyBoot-Installer-<version>-x86_64.AppImage` from the [latest release](https://github.com/georgewoodall82/RustyBoot/releases/latest).
2. Make it executable and run it:

   ```bash
   chmod +x RustyBoot-Installer-*.AppImage
   ./RustyBoot-Installer-*.AppImage
   ```

3. Pick your drive and press **Install**. You are asked for your password (through `pkexec`, part of polkit) only for the
   write itself; the window never runs as root.

### Windows 10 / 11

1. Download `RustyBoot-Installer-<version>-windows-x64.zip` from the [latest release](https://github.com/georgewoodall82/RustyBoot/releases/latest).
2. Extract it anywhere and run `rustyboot-installer.exe`. Nothing is installed on the PC.
3. Allow the administrator prompt, which is needed to write a drive. The program is not code-signed, so SmartScreen may
   warn first: choose **More info → Run anyway**.
4. Pick your drive and press **Install**.

Release files can be checked against `SHA256SUMS`.

| | |
|---|---|
| ![Choosing a drive](docs/screenshots/installer-select.png) | ![Confirming the erase](docs/screenshots/installer-confirm.png) |
| ![Installing](docs/screenshots/installer-working.png) | ![Done](docs/screenshots/installer-done.png) |

## Using it

1. Copy `.iso` files anywhere on the **RustyBoot** drive with your file manager (sub-folders are scanned, 6 levels deep).
   Eject it properly.
2. Boot the computer from the stick: the firmware's boot menu is usually on F12, F11 or Esc.
3. Pick an image.

| Key | |
|---|---|
| ↑ ↓ PgUp PgDn Home End | move |
| type | filter the list |
| Enter | boot |
| Tab / ← → | choose the boot entry (when an ISO offers several) |
| F2 | edit the kernel command line for this boot |
| F5 | rescan the drive |
| F10 / F12 | restart / power off |

## What boots

All tested in a virtual machine (QEMU with the OVMF UEFI firmware). **RustyBoot is young and has had little testing on real
hardware**; reports are welcome.

| Image | Result |
|---|---|
| Alpine virt 3.25.1 | boots to the login prompt |
| Debian 13.8 netinst | installer finds its media and reaches network setup |
| Fedora 45 COSMIC live | boots to the login prompt |
| GParted Live 1.8.1 | boots |
| memtest86+ 9.20 | runs |
| openSUSE Tumbleweed NET | reaches the installer |
| Tiny Core (CorePure64 17) | boots to a shell |
| Void 20250202 base | boots to the login prompt |
| Windows 7 SP1 x64 | installs ([read the notes](#windows): USB 3 and legacy video) |
| Windows 11 | Setup starts and lists the editions |

Ubuntu-family, Arch and other distributions have built-in recipes or are read from their own boot configs, but have not been
tried with a real image yet. Not supported: 32-bit images, legacy (non-UEFI) BIOS, and Secure Boot.

## Settings and troubleshooting

### Debug log

If something won't boot, put `debug = true` in `rustyboot.cfg` and try again. RustyBoot then records the firmware
and Secure Boot state, free memory, the chosen entry and command line, the kernel's PE header and every
load/start attempt with its status, and writes it to `rustyboot-debug.log` on the small FAT32 partition
(label `RBOOT-EFI`, the firmware can write that one safely; ISO drive stays untouched). It is rewritten after each step, so it survives a hang.
Mount that partition on another machine to read it.

Still stuck? [Open an issue](https://github.com/georgewoodall82/RustyBoot/issues/new/choose). The bug forms explain how to
get this log off the stick on Linux and Windows; attaching it is optional.

Kernels are started through the firmware first (with a device path, which some coreboot/edk2 builds insist on); if the
firmware refuses, RustyBoot loads the kernel's EFI stub itself. `loader = manual` or `loader = firmware` forces one.

### `rustyboot.cfg`

Optional, in the root of the data partition. The installer creates one with every setting commented out (and explained), so
you only need to un-comment a line to change it:

```ini
timeout = 5              # auto-boot `default` after 5 s (any key cancels); 0 = never
default = arch.iso
accent  = #e8672c
scan_depth = 6
loader  = auto           # how the kernel is started: auto | firmware | manual
debug   = false          # true: write rustyboot-debug.log to the EFI partition (see below)

[mystery.iso]            # per image, by file name
name    = My weird live CD
kernel  = /boot/vmlinuz              # manual recipe for images we can't detect
initrd  = /boot/initrd.img, /boot/extra.img
cmdline = quiet splash iso-scan/filename={iso}
append  = nomodeset                  # added to whatever was detected
hidden  = true
```

Placeholders in command lines: `{iso}` (path of the ISO on the drive), `{dev}` (`/dev/disk/by-label/RustyBoot`),
`{label}` (drive label), `{volid}` (the ISO's own volume id).

## How booting works

The boot menu (`crates/boot`) is a UEFI application. It can't ask the firmware to read exFAT, so it carries its own read-only
exFAT driver (`rb-core`). To boot an ISO it:

1. opens the ISO as a file on the exFAT volume and reads it with a built-in ISO9660 + Rock Ridge reader,
2. works out how to boot it (and, since most `grub.cfg`s are written for CDs, adds the "find the ISO on a disk" parameter if the config lacks one): the image's own **`loopback.cfg`** (the file distros publish precisely so ISOs can be booted
   from a file; `menuentry` blocks become the "boot entry" choices), otherwise a **built-in recipe** for the family
   (Ubuntu/casper, Debian live, Arch/archiso, Fedora/dracut, openSUSE, Tiny Core), otherwise the image's own
   `grub.cfg` / `isolinux.cfg` / `syslinux.cfg` (including `INCLUDE`d files), and as a last resort a guess from file
   names (`vmlinuz*`, `bzImage`, `initrd*`, ...). Kernels that 64-bit UEFI firmware can't start (32-bit builds, or
   kernels without an EFI stub) are skipped with an explanation instead of failing at boot,
3. loads the kernel and initrd out of the ISO into memory,
4. serves the initrd through the `LINUX_EFI_INITRD_MEDIA_GUID` `LoadFile2` protocol (same mechanism as systemd-boot),
5. starts the kernel through its EFI stub with the command line, including the loopback parameters
   (`iso-scan/filename=`, `findiso=`, `img_dev=`/`img_loop=`, …) that make the distro's own initrd find the ISO on the stick.

So there's no GRUB and no per-ISO unpacking. The catch: **a live distro's initrd must be able to mount exFAT** (kernel 5.7+
with the `exfat` module in the initrd). The big live ISOs ship all filesystem modules, so this is normally fine. Filenames
with spaces confuse several initrds, and the menu warns when it sees one.

**Images that only look for a real disc** (the Debian installer and Alpine) get a small add-on appended to their initrd in
memory (`crates/core/src/hook.rs`). It attaches the ISO as a loop device straight off the raw drive, at the file's position,
so no exFAT driver is needed. This requires the ISO to be stored in one piece, which is the norm when you copy it onto a
freshly made or mostly empty stick; if it won't boot, delete it and copy it again. The ISO file itself is never changed.

**Images with no Linux kernel** but their own EFI loader (memtest86+, EFI shells) are presented to the firmware as an optical
disc, and that loader is started.

### Windows

Windows install ISOs and WinPE images boot too, still as plain files. The ISO is shown to the firmware as an optical disc,
whose own drivers (El Torito, UDF/ISO9660, FAT) build the usual children; RustyBoot then starts the image's boot manager from
the El Torito child, like a real DVD (the no-prompt build, so there is no "press any key"). Any image with a 64-bit
`efi/boot/bootx64.efi` and a boot manager is treated this way, whether its file system is UDF (Microsoft media) or plain ISO9660
(most WinPE builds). Windows 7 / Vista / Server 2008 R2 media has no such file, only the El Torito boot app
`efi/microsoft/boot/cdboot.efi`, and is started the same way. The virtual disc is given the device path of a SATA drive
(`PciRoot(0)/Pci(0x1F,2)/Sata(0xF5,0xFFFF,0)`); Windows 7's boot library refuses paths without a hardware root, and an earlier
vendor-style path made it exit immediately with `NO_MAPPING`. `loader = firmware` makes RustyBoot start the disc's own boot file
(which asks to press a key) instead of the no-prompt copy.

Windows Setup can't see an ISO *file* once it is running. RustyBoot fixes that in the virtual disc's `sources/boot.wim`, in
memory: it adds `rbmount.exe` (a 7 KB helper built from `crates/winhelper`, which attaches the ISO as a DVD drive using
Windows' own virtual-disk API; Ventoy's `vtoyjump` uses the same API) and a `winpeshl.ini` that runs it before Setup. An
image that already has a `winpeshl.ini` keeps it, with the helper in front. RustyBoot tells the helper which ISO it started,
and on which partition, through a firmware variable, so several ISOs or drives don't confuse it. The installer keeps the
helper on the drive as `rustyboot/rbmount.exe`.

**Your own `autounattend.xml`** in the root of the drive works as it would on any Windows stick; RustyBoot doesn't use one.
(Version 0.1.0 did: **Update** removes that file, unless you have edited it.)

`windows_bypass = true` in `rustyboot.cfg` makes the helper set Windows 11 Setup's `LabConfig` switches (TPM, Secure Boot, RAM, CPU,
storage), the same trick as Ventoy's.

**What works and what doesn't.** Tested under QEMU/OVMF with a Windows 11 ISO: boot manager, Setup, a test
`autounattend.xml`, the edition list read from `install.wim`, and `windows_bypass` setting its switches (installing was not
tried). Not tested on real hardware. Secure Boot must be off. Images need a firmware with El Torito support (most have it).

**Windows 7, Vista, Server 2008.** These can't mount an ISO file themselves, so `rbmount.exe` installs the
[ImDisk](https://github.com/LTRData/ImDisk) driver into Setup and mounts the ISO with that. The installer copies it to
`rustyboot/imdisk/`; see [`assets/imdisk/SOURCE.md`](assets/imdisk/SOURCE.md) for its version, licence and why it is an older
release. Tested with a Windows 7 SP1 x64 ISO under QEMU/OVMF with a USB 2 stick: Setup runs, a test `autounattend.xml` is
obeyed and the editions are listed. Version 0.1.0 was also taken through a full install up to the user name screen.

*USB 3 and NVMe.* Windows 7 has no driver for either, so on many PCs from about 2015 on, Setup can't see the stick (or the disk).
Unpack the Windows 7 x64 drivers for your PC (the folder with the `.inf`, `.sys` and `.cat` files, from the PC or chipset maker) into
`drivers/windows7/` on the stick; sub-folders are fine. When it starts Windows 7 media, RustyBoot adds them to `boot.wim` in
memory, together with the helper (the ISO file is not changed). Setup loads them and queues them for the installed Windows too.
RustyBoot ships no such drivers: they belong to their makers. Verified under QEMU with a stand-in Windows driver: the files arrive,
the driver is loaded and queued. **Not verified with a real USB 3 driver or on real hardware.**

*Legacy video.* Windows 7 needs the old video BIOS interface even when it boots through UEFI. Turn on CSM / legacy support in the
firmware if it has it; a PC without it (most Chromebooks, many recent PCs) typically hangs at "Starting Windows". QEMU's firmware
provides a stand-in, so testing there doesn't show this.

*WinPE images:* they boot the same way, and most load entirely into RAM, so they work without the helper. It is added only to
Windows install media (images with `sources/install.wim`, `.esd` or `.swm`). A PE that wants files from its ISO needs
`rustyboot\rbmount.exe` run from its command prompt. Only booting was checked on a Setup PE, no third-party WinPE image.

Rebuild the helper with `scripts/build-winhelper.sh` (needs the `x86_64-pc-windows-msvc` rust target and `lld-link`);
the result is committed as `assets/rbmount.exe`.

### Adding a distro or image type

* **A Linux family**: add a match arm in `family_recipe` (`crates/core/src/recipes.rs`) and a detection rule in `inspect`.
  Add a fixture ISO under `crates/core/tests/fixtures` and a test.
* **A different kind of image** (raw disk images, EFI executables): add a variant to `BootMethod`, scan its
  extension in `App::load` (`crates/boot/src/app.rs`) and implement it next to `linux.rs`.

## Building from source

You need Rust via [rustup](https://rustup.rs) plus the UEFI target:

```bash
rustup target add x86_64-unknown-uefi
cargo build --release -p rustyboot-installer
```

The installer's build script compiles the boot menu (`crates/boot`) and embeds it, so
`target/release/rustyboot-installer` is one self-contained binary. `scripts/build-appimage.sh` packages it (needs
[`appimagetool`](https://github.com/AppImage/appimagetool)); the release builds for both systems are in
[`.github/workflows/build.yml`](.github/workflows/build.yml).

Everything can be tried on an image file, with no root and no stick:

```bash
cargo run -p rustyboot-installer -- --worker install --image /tmp/rb.img --size 4G
cargo run -p rustyboot-installer -- --worker put --image /tmp/rb.img --file ~/Downloads/some.iso
scripts/qemu.sh /tmp/rb.img            # needs qemu + OVMF
```

## Layout of the repo

```
crates/core        rb-core: no_std (+alloc) exFAT reader/formatter, ISO9660, UDF, WIM, GPT, boot-config parsers, recipes
crates/boot        the UEFI boot menu (x86_64-unknown-uefi): GOP renderer, UI, Linux loader, virtual disc
crates/installer   the iced installer and its worker; platform/ holds the Linux and Windows drive code
crates/winhelper   rbmount.exe, the Windows-side helper (committed as assets/rbmount.exe)
crates/loophelper  rbloop, the loop-device helper for some initrds (committed as assets/rbloop)
assets             fonts, ImDisk and the two helpers
scripts            builds, QEMU, and the Windows end-to-end test
```

`cargo run -p rb-core --example inspect -- some.iso` shows what RustyBoot would do with an ISO.

On disk the stick looks like this (GPT): `[1 MiB gap] [exFAT data, label "RustyBoot"] [64 MiB FAT32 EFI, label "RBOOT-EFI"]`.
The data partition is first and typed "basic data" so every OS mounts it as a normal drive; the EFI partition sits at the end.
"Update" rewrites only the boot files and leaves your ISOs alone.

## Licence

MIT, see [LICENSE](LICENSE). The bundled ImDisk driver and fonts have their own licences, see [THIRD-PARTY.md](THIRD-PARTY.md).
