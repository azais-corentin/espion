#!/usr/bin/env bash
# Rebuilds the README banner (docs/banner/banner.svg) from the board and the enclosure. Run from the
# dev shell after `kicad_export --outputs glb layers` (any revision of the board); it takes the
# newest export under hardware/espion-cam/fab/ and builds the enclosure assembly when
# hardware/enclosure/build/ lacks it. Blender, uv, libavif and svgo come from the flake's nixpkgs;
# everything intermediate goes to docs/banner/build/ (gitignored).
#
#   docs/banner/build.sh            Cycles stills (about 3 min), then the SVG
#   docs/banner/build.sh --preview  EEVEE at half size (seconds, for tuning)
set -euo pipefail
cd "$(dirname "$0")"
root=$(git rev-parse --show-toplevel)

quality=(--engine CYCLES --samples 128)
for arg in "$@"; do
  case $arg in
    --preview) quality=(--engine BLENDER_EEVEE --samples 16 --percent 50) ;;
    *) echo "unknown option: $arg" >&2; exit 2 ;;
  esac
done

fab=$(ls -td "$root"/hardware/espion-cam/fab/*/ 2>/dev/null | while read -r d; do
  [[ -f $d/espion-cam.glb && -d $d/layers ]] && { echo "$d"; break; }
done || true)
[[ -n $fab ]] || { echo "no board GLB and layers under hardware/espion-cam/fab/: run kicad_export --outputs glb layers first" >&2; exit 1; }
echo "board: $fab"

assembly=$root/hardware/enclosure/build/espion-cam-assembly.sc
[[ -f $assembly ]] || "$root"/hardware/enclosure/build.sh

mkdir -p build
solidcraft-cli export-snapshot "$assembly" --out build/assembly.json --tolerance 0.02

# Space Grotesk (SIL OFL 1.1), Google Fonts' variable font at a fixed commit.
font=build/SpaceGrotesk.ttf
font_sha=acad6de1fc93436f5c0f1f4137751ef04f1aea3063e7036535970ffcfbd79f72
if ! echo "$font_sha  $font" | sha256sum -c --status 2>/dev/null; then
  curl -fsSL -o "$font" 'https://raw.githubusercontent.com/google/fonts/2861cb7b12f90c0a294a12ed666e381e2211872f/ofl/spacegrotesk/SpaceGrotesk%5Bwght%5D.ttf'
  echo "$font_sha  $font" | sha256sum -c --status
fi

tools() { nix shell --inputs-from "$root" nixpkgs#blender nixpkgs#uv nixpkgs#libavif nixpkgs#svgo -c "$@"; }
tools blender -b -P scene.py -- --glb "$fab/espion-cam.glb" --snapshot build/assembly.json --layers "$fab/layers" \
  --out build/stills "${quality[@]}"
tools uv run compose.py --build build --layers "$fab/layers" --font "$font" --out banner.svg
