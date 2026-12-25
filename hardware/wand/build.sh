#!/usr/bin/env bash
# Rebuilds every output of the 24 cm wand into build/ (gitignored) from its SolidCraft script. Run
# from the dev shell. Any --param NAME=EXPR given goes to the script, e.g. --param film_t="0.3 mm".
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p build
solidcraft-cli run src/wand-24cm.json --script-relative --param-check strict \
  --save build/wand-24cm.sc --quiet "$@"
ls -l build
