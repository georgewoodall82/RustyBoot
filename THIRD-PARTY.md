# Third-party components

RustyBoot itself is MIT licensed (see `LICENSE`). The installer also carries:

## ImDisk 2.0.10

Virtual disk driver by Olof Lagerkvist, copied onto the stick and used only inside Windows 7-era
Setup, which can't open ISO files. Unmodified binaries. Permissive licence with some GPL-2.0 parts:
see [`assets/imdisk/readme.txt`](assets/imdisk/readme.txt) and
[`assets/imdisk/gpl.txt`](assets/imdisk/gpl.txt) (both are also copied to `\rustyboot\imdisk` on
the stick). Source code is attached to every RustyBoot release as `imdisk_source.7z` and published
at <https://github.com/LTRData/ImDisk>.

## Adwaita Sans and Adwaita Mono

The fonts of the boot menu and installer, under the SIL Open Font License 1.1:
[`assets/fonts/LICENSE-AdwaitaSans.txt`](assets/fonts/LICENSE-AdwaitaSans.txt) and
[`assets/fonts/LICENSE-AdwaitaMono.txt`](assets/fonts/LICENSE-AdwaitaMono.txt).

## Rust crates

The binaries include Rust crates under permissive licences (MIT, Apache-2.0 and similar);
`Cargo.lock` lists the exact versions.
