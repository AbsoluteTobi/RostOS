#!/usr/bin/env bash
# Startet RostOS in QEMU mit UEFI-Firmware (OVMF)
# Benoetigt: sudo apt install ovmf
cd "$(dirname "$0")"
[ -f build/data.img ] || truncate -s 64M build/data.img
CODE=/usr/share/OVMF/OVMF_CODE_4M.fd
VARS=/usr/share/OVMF/OVMF_VARS_4M.fd
[ -f "$CODE" ] || { CODE=/usr/share/OVMF/OVMF_CODE.fd; VARS=/usr/share/OVMF/OVMF_VARS.fd; }
[ -f build/OVMF_VARS.fd ] || cp "$VARS" build/OVMF_VARS.fd
qemu-system-x86_64 \
  -drive if=pflash,format=raw,readonly=on,file="$CODE" \
  -drive if=pflash,format=raw,file=build/OVMF_VARS.fd \
  -drive format=raw,file=build/rostos.img -m 256M -smp 4 -vga std -rtc base=localtime \
  -device ahci,id=ahci -drive id=d0,file=build/data.img,if=none,format=raw -device ide-hd,drive=d0,bus=ahci.0 \
  -device qemu-xhci,id=xhci -device usb-kbd,bus=xhci.0 -device usb-mouse,bus=xhci.0 \
  -netdev user,id=n0 -device e1000,netdev=n0 \
  -audiodev pa,id=snd0 -device intel-hda -device hda-output,audiodev=snd0 "$@"
