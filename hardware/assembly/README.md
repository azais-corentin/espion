# espion-cam assembly

The camera as one [Ferrite](https://github.com/azais-corentin/ferrite) system: the board in its
standard [enclosure](../enclosure/README.md), with the OV9281 module, the filter, the screws and the
cables. The [web viewer](https://azais-corentin.github.io/espion/) opens on it
(`packages.<system>.espion-cam-viewer` in `flake.nix`). Licensed under CERN-OHL-P-2.0 (`../LICENSE`).

| File | What | Written by |
|---|---|---|
| `espion-cam.fesys` | the system: one module, the KiCad project in `../espion-cam` | Ferrite |
| `espion-cam.feasm` | the 3D assembly: placements, part settings, saved views, accepted overlaps | Ferrite |
| `espion-cam.boards/` | the board as the assembly last took it | Ferrite |
| `espion-cam-mechanics.step` | everything but the board | `../enclosure/build.sh` |

- **Frame:** the enclosure's: origin at the board centre on the board's bottom face, Z toward the
  scene. Ferrite's zero for a board is the top of its `B.Cu`, so the board stands higher by the
  bottom copper and solder mask.
- **Settings:** J3 is hidden (the standard enclosure has its wires soldered to the pads), and so are
  the `Optics` cones, but for the view that shows them. Both are Reference Only, as are the
  footprints without a body (holes, test points): the collision check leaves them out.
- **Accepted overlaps:** the filter holder in the lens hole, the crush bumps on the board and the FFC
  in J4 are meant to overlap (enclosure README, Checks). Each is an exclusion with its reason, and
  is reported again once one of its parts moves or the overlap changes.

## After a change

A board or a STEP file that no longer matches the assembly is out of date: the site still builds, but
shows the old board, or leaves the STEP file out. Commit the change and the refreshed assembly
together. `ferrite-cli` is the flake input's
(`nix run github:azais-corentin/ferrite#ferrite-cli --`).

- **Board:** `ferrite-cli import-changes hardware/assembly/espion-cam.fesys`.
- **Enclosure:** run `hardware/enclosure/build.sh`, then open the system in Ferrite, select
  `espion-cam-mechanics.step` in the assembly, choose **Update** and save. Settings and views follow
  a part by its name.

Then check it: `ferrite-cli check hardware/assembly/espion-cam.fesys` reports no error (set
`KICAD10_3DMODEL_DIR` to KiCad's 3D models). To look at the site, serve the result of
`nix build .#espion-cam-viewer` over HTTP.
