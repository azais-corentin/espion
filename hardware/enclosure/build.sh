#!/usr/bin/env bash
# Rebuilds every enclosure output into build/ (gitignored) from the SolidCraft scripts in src/.
# Run from the dev shell. The assembly needs the board STEP: export it first with the KiCad
# toolkit (`kicad_export --outputs step`); this script takes the newest one under
# hardware/espion-cam/fab/.
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p build

board_step=$(ls -t ../espion-cam/fab/*/espion-cam.step 2>/dev/null | head -n 1 || true)
if [[ -z "$board_step" ]]; then
  echo "no board STEP under hardware/espion-cam/fab/: run kicad_export --outputs step first" >&2
  exit 1
fi
cp "$board_step" build/espion-cam-board.step
echo "board STEP: $board_step"

# Parts: build/espion-cam-enclosure.{sc,step} and one 3MF per part, laid on its print face.
# Any --param NAME=EXPR given to this script goes here.
solidcraft-cli run src/espion-cam-enclosure.json --script-relative --param-check strict \
  --save build/espion-cam-enclosure.sc --quiet "$@"

# The fixture and fit trials inherit the same ring dimensions, including any --param above.
solidcraft-cli run src/filter-installation-tools.json --script-relative --param-check strict \
  --in build/espion-cam-enclosure.sc --save build/filter-installation-tools.sc --quiet
for press in 0.10 0.15 0.20; do
  solidcraft-cli run - --in build/espion-cam-enclosure.sc --param "spring_press=$press mm" \
    --param-check strict --quiet <<EOF
{"commands":[{"command":"file.export","params":{"path":"build/filter-ring-spring-$press.3mf","bodies":["FilterRing"],"lay_on_print_faces":true}}]}
EOF
done

# Assembly: board, OV9281 module, filter, fasteners and cable stand-ins, added to the enclosure
# design, so they are placed by the enclosure's parameters (the --param values included).
solidcraft-cli run src/espion-cam-assembly.json --script-relative --param-check strict \
  --in build/espion-cam-enclosure.sc --save build/espion-cam-assembly.sc --quiet

# Fit study only: plug J3 into the unmodified case instead of soldering to the pads.
solidcraft-cli run src/jst-sh-4.json --param-check strict --save build/jst-sh-4.sc --quiet
solidcraft-cli run src/espion-cam-j3.json --script-relative --param-check strict \
  --in build/espion-cam-assembly.sc --save build/espion-cam-j3.sc --quiet

# First prototype: retain J3, cut the shells and route four wires back under the PCB.
solidcraft-cli run src/espion-cam-prototype.json --script-relative --param-check strict \
  --in build/espion-cam-j3.sc --save build/espion-cam-prototype.sc --quiet

ls -l build
