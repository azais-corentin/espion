#!/usr/bin/env bash
# Flashes cam-p4 over USB with what updates over Ethernet need: our bootloader (it rolls a bad
# image back), the partition table with two slots, and the choice of slot erased. A plain
# `espflash flash` puts espflash's own bootloader back, without rollback: the firmware then fails
# `ota.layout` and refuses updates.
#
#   tools/flash-usb.sh PORT [ELF]    ELF: default the release build, built first
set -euo pipefail
if [ $# -lt 1 ]; then
  echo "usage: $0 PORT [ELF]   (ports: /dev/serial/by-id/usb-Espressif*)" >&2
  exit 2
fi
port=$1
elf=${2:+$(realpath "$2")}
cd "$(dirname "${BASH_SOURCE[0]}")/.."
if [ -z "$elf" ]; then
  cargo build --release
  elf=target/riscv32imafc-unknown-none-elf/release/cam-p4
fi
exec espflash flash --chip esp32p4 --min-chip-rev 3.0 -p "$port" --non-interactive -S -s 16mb \
  --bootloader ../bootloader/bootloader.bin --partition-table partitions.csv \
  --erase-parts otadata --target-app-partition ota_0 "$elf"
