#!/usr/bin/env bash
# Boot a RustyBoot disk image (or a real stick's image) under QEMU + OVMF.
#
#   cargo run -p rustyboot-installer -- --worker install --image /tmp/rb.img --size 4G
#   cargo run -p rustyboot-installer -- --worker put --image /tmp/rb.img --file ~/Downloads/some.iso
#   scripts/qemu.sh /tmp/rb.img
set -euo pipefail
img=${1:?usage: qemu.sh disk.img [extra qemu args...]}
shift || true

code=""
for c in /usr/share/edk2/ovmf/OVMF_CODE.fd /usr/share/edk2/x64/OVMF_CODE.4m.fd /usr/share/OVMF/OVMF_CODE_4M.fd /usr/share/OVMF/OVMF_CODE.fd /usr/share/ovmf/OVMF.fd; do
  [ -f "$c" ] && code=$c && break
done
[ -n "$code" ] || { echo "OVMF firmware not found (install edk2-ovmf / ovmf)" >&2; exit 1; }

exec qemu-system-x86_64 -machine q35 -m 3G -accel kvm -accel tcg \
  -drive if=pflash,format=raw,readonly=on,file="$code" \
  -drive file="$img",format=raw,if=none,id=usb0 -device qemu-xhci -device usb-storage,drive=usb0 \
  -device VGA,xres=1920,yres=1080 \
  -serial stdio "$@"
