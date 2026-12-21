# ImDisk 2.0.10 (x64), unmodified

ImDisk Virtual Disk Driver by Olof Lagerkvist, used to mount the ISO file inside Windows 7 (and
Vista / 2008) Setup, which has no ISO support of its own. RustyBoot only copies and runs these
files; they are not linked into it.

- Download: https://static.ltr-data.se/files/imdiskinst_2.0.10.exe (574,736 bytes, unpack with 7-Zip)
  - installer SHA-256 `1e5291ad53e8b90f88882eeef791e8b5f162aef020e55a633cec4d1581acce4e`
  - `sys/amd64/imdisk.sys`  `6702202220268787e361f5a82dae53362c8e6c6dcd240bb01b44dd77ae0788da`
  - `cli/amd64/imdisk.exe`  `9759175380af836869443e5f21ce2e33022125d154bc6b3d1c04dc36b190de04`
  - `cpl/amd64/imdisk.cpl`  `aea2ebbea2b073c947263744962af8a3eab025ff4c9d825c543e380e738a4c99`
- Source code: https://static.ltr-data.se/files/imdisk_source.7z (a copy is kept here as
  `imdisk_source.7z` and attached to RustyBoot releases; it is the author's current source archive,
  which may be newer than 2.0.10) and https://github.com/LTRData/ImDisk
- Licence: see `readme.txt` (permissive, with some GPL-licensed parts; `gpl.txt`)

Do not swap in a newer release without checking its signature: current builds are signed only
through Microsoft's attestation service, which Windows 7 cannot verify, so it refuses to load them.
