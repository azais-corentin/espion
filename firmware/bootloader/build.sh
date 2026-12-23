#!/usr/bin/env bash
# Builds cam-p4's second-stage bootloader: ESP-IDF's, with the settings of sdkconfig.defaults.
# Writes bootloader.bin and its SHA-256 beside this script; both are committed.
#
#   build.sh          the bootloader
#   build.sh --stock  the same without cam-p4's settings, into target/bootloader/stock.bin: must
#                     equal espflash's bundled esp32p4-v3-bootloader.bin (README.md)
#
# Needs Nix, the network, 5 GB of disk and more memory than a small laptop has. It only reads
# this directory and flake.lock, so both can be copied to another computer and built there
# (README.md). ESP-IDF, its tools and the build stay in target/bootloader/.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
work=$root/target/bootloader
idf=$work/esp-idf
# The ESP-IDF commit of espflash 4.7.0's bootloaders, and its `git describe` (in the binary).
commit=9a97f6c54ec638111ce55cd36581b3c192f15207
version=v6.1-829-g9a97f6c54ec

stock=false
if [[ ${1-} == --stock ]]; then stock=true; fi

mkdir -p "$work"
if [[ $(git -C "$idf" rev-parse HEAD 2>/dev/null) != "$commit" ]]; then
  git init -q "$idf"
  git -C "$idf" fetch -q --depth 1 https://github.com/espressif/esp-idf.git "$commit"
  git -C "$idf" checkout -q --force --detach FETCH_HEAD
fi
git -C "$idf" remote get-url origin >/dev/null 2>&1 ||
  git -C "$idf" remote add origin https://github.com/espressif/esp-idf.git
git -C "$idf" submodule update -q --init --recursive --depth 1 >"$work/submodules.log" 2>&1 ||
  { tail -20 "$work/submodules.log"; exit 1; }
echo "$version" >"$idf/version.txt"

project=$work/project
rm -rf "$project"
mkdir -p "$project/main"
cat >"$project/CMakeLists.txt" <<'EOF'
cmake_minimum_required(VERSION 3.16)
include($ENV{IDF_PATH}/tools/cmake/project.cmake)
project(espflash_bootloader)
EOF
echo 'idf_component_register(SRCS "main.c" INCLUDE_DIRS ".")' >"$project/main/CMakeLists.txt"
echo 'void app_main(void) {}' >"$project/main/main.c"
if $stock; then
  sed '/^# cam-p4:/,$d' "$here/sdkconfig.defaults" >"$project/sdkconfig.defaults"
else
  cp "$here/sdkconfig.defaults" "$project/sdkconfig.defaults"
fi

# The nixpkgs the dev shell uses.
fhs=$(nix build --impure --no-link --print-out-paths --expr "
  let
    lock = builtins.fromJSON (builtins.readFile $root/flake.lock);
    nixpkgs = builtins.fetchTree lock.nodes.\${lock.nodes.root.inputs.nixpkgs}.locked;
  in import $here/fhs.nix { pkgs = import nixpkgs { }; }")

env -u PYTHONPATH IDF_TOOLS_PATH="$work/tools" "$fhs/bin/esp-idf-fhs" -c "
  set -euo pipefail
  cd '$idf'
  ./install.sh esp32p4 >'$work/install.log' 2>&1 || { tail -30 '$work/install.log'; exit 1; }
  source ./export.sh >/dev/null
  idf.py -C '$project' set-target esp32p4 >'$work/build.log' 2>&1 &&
    idf.py -C '$project' bootloader >>'$work/build.log' 2>&1 || { tail -40 '$work/build.log'; exit 1; }
"

built=$project/build/bootloader/bootloader.bin
if $stock; then
  cp "$built" "$work/stock.bin"
  sha256sum "$work/stock.bin"
else
  cp "$built" "$here/bootloader.bin"
  (cd "$here" && sha256sum bootloader.bin | tee bootloader.bin.sha256)
fi
