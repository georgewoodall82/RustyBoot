# AGENTS.md

RustyBoot is a multiboot USB stick: a Rust installer (Linux and Windows) writes a UEFI boot menu to a drive; users copy ISO
files onto the drive's exFAT partition and boot them from the menu. `README.md` explains how booting works.

## Layout

| Path | What | Target |
|---|---|---|
| `crates/core` | `rb-core`: filesystems (exFAT, ISO9660, UDF), WIM patching, GPT, boot recipes, initrd hook | `no_std` + `alloc`, `std` feature |
| `crates/boot` | the boot menu | `x86_64-unknown-uefi` |
| `crates/installer` | iced GUI + headless `--worker`; `src/platform/{linux,windows}.rs` | host |
| `crates/winhelper` | `rbmount.exe`, runs inside Windows Setup | no_std, `x86_64-pc-windows-msvc` |
| `crates/loophelper` | `rbloop`, runs inside some Linux initrds | no_std, static Linux ELF |

`crates/boot`, `crates/winhelper` and `crates/loophelper` are **not** workspace members. The installer's `build.rs` builds the
boot menu and embeds it. The two helpers are built by `scripts/build-winhelper.sh` / `scripts/build-loophelper.sh` and the
binaries are committed under `assets/`: rebuild and commit them when you change their sources.

## Commands

```bash
rustup target add x86_64-unknown-uefi          # once
cargo test --workspace
cargo build --release -p rustyboot-installer
cargo check -p rustyboot-installer --target x86_64-pc-windows-msvc   # type-check the Windows code from Linux
cargo run -p rb-core --example inspect -- some.iso                   # what would be booted, and how
```

Use rustup's `cargo`; distribution-packaged Rust usually lacks the extra targets.

## Testing changes

Unit tests don't prove that anything boots. For boot-path changes, install to an image file and boot it in QEMU:

```bash
target/release/rustyboot-installer --worker install --image /tmp/rb.img --size 6G
target/release/rustyboot-installer --worker put --image /tmp/rb.img --file some.iso
scripts/qemu.sh /tmp/rb.img
```

`--worker update` rewrites the boot menu on an existing image. `debug = true` in `/rustyboot.cfg` on the stick makes the menu
write `rustyboot-debug.log` to the EFI partition. To see a Linux guest's output, append `console=ttyS0` to its command line.

The Windows drive code can only be tested on Windows: CI runs `scripts/test-windows.ps1`, which installs onto a virtual disk.

Installer screenshots use stand-in drives, never real ones:
`RUSTYBOOT_FAKE=1 RUSTYBOOT_PREVIEW=select|confirm|working|done RUSTYBOOT_SHOT=out.ppm rustyboot-installer`.

## Rules

* **Never write to a real drive** without the owner asking for that specific drive. Use image files or virtual disks.
* The worker must keep refusing drives that hold the running system.
* Raw drive access goes through `Target` (sector-aligned write-back cache); Windows rejects unaligned I/O.
* The boot menu must not modify the user's ISO files. Changes an image needs are applied in memory.
* Keep the README's "What boots" table honest: list only what was actually booted, and say where.
* Code that enters the boot path (`rb-core`) has no `std`; use `alloc`.
* Third-party binaries need their licence and source noted in `THIRD-PARTY.md`. Don't update ImDisk without reading
  `assets/imdisk/SOURCE.md`.

## Releases

Bump `version` in the root `Cargo.toml`, commit, then push a `v<version>` tag. `.github/workflows/build.yml` tests both
platforms, builds the AppImage and the Windows zip, and publishes the GitHub release.
