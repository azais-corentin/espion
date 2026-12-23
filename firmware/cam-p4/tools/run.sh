#!/usr/bin/env bash
# The cargo runner: puts the firmware just built on the boards over Ethernet and follows their
# logs. `cargo run --release -- --board 78:74`, `-- --board all`; without --board: ESPION_BOARDS,
# else the only board found. A board's first flash goes over USB: tools/flash-usb.sh.
set -euo pipefail
elf=$(realpath "$1")
shift
# From the root: this crate's cargo config targets the P4.
cd "$(dirname "${BASH_SOURCE[0]}")/../../.."
exec cargo run --quiet --release -p espion-bringup -- update --follow "$elf" "$@"
