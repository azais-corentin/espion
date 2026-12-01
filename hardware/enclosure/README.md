# espion-cam enclosure

3D-printed enclosure for the espion-cam board and its OV9281 camera module, and the assembly
of both with the enclosure. Built with SolidCraft from the command scripts in `src/`; every
other file is generated into `build/` (gitignored). Licensed under CERN-OHL-P-2.0
(`../LICENSE`).

| Part | Prints on | Supports | Holds |
|---|---|---|---|
| Front shell | its front face | none | M3 heat-set inserts, RESET/BOOT flexure buttons, the funnel round the lens and the LED ring, the flush USB-C frame |
| Rear shell | its back face | none (counterbores bridged in two 0.2 mm layers) | the PCB on 4 columns, the camera module on its cradle, the 1/4"-20 tripod thread, the vents, the RJ45 opening |
| Filter ring | its spigot | none | the 850 nm filter just in front of the lens; shields the lens from the LED ring's sideways light |

## Decisions

User decisions, 2026-12-01:

- **Front opening.** A cone on the lens axis that clears the lens view (79.3°) and the
  outermost ray of every LED over that angle. Its wall is the view-cone slope (39.7° from
  vertical), so it prints face-down without supports. There is no window.
- **Funnel.** The opening's wall carries on inside the case as a 1.6 mm thick funnel (`fun_t`),
  down to `fun_gap` = 0.5 mm above the LED domes. It hides the board and the inside of the case
  and keeps stray light (LED light bounced inside the case, ambient light) away from the lens.
  Only the LED ring, the filter ring and the board between them show through it. Its inner face is
  the opening's cone, so it blocks no LED light over the camera's view. A dark filament for the
  front shell helps with the stray light.
- **Filter ring.** It is pressed into the board's Ø16 lens cutout from the top, with a 45°
  shoulder resting on the cutout's edge, which centres it and sets its height. It holds the
  Ø8 × 1.0 mm 850 nm band-pass filter (pressed in from the top, between crush ribs) at
  `filter_gap` above the lens tip. Above the LED domes it is the flare shield.
- **Module gap.** The camera module's front face sits `module_gap` = 4.0 mm behind the board's
  bottom face (allowed 2.1–9.3 mm, [camera](../../docs/hardware/camera.md#heights)), which puts the
  lens tip 0.1 mm below the board's top face.
- **Fixing.**
  - The PCB is clamped between the shells by 4 M3 screws from the back, through the PCB holes
    H1–H4, into M3 heat-set inserts in the front shell.
  - The camera module is held by 4 M2 thread-forming screws from its lens side into the
    rear-shell cradle.
- **RESET / BOOT.** Flexure tongues in the front wall, with stems down to SW1 and SW2 and
  debossed "RST" and "BOOT" labels. The status LED D1 has no opening.
- **Rig mount.** A 1/4"-20 thread printed into a boss on the lens axis at the back. It is cut
  as a custom 60° thread 0.25 mm over the UNC major diameter, for PLA.
- **Vents** are slots through the back, under U2 and U6.
- **Material:** PLA, 0.4 mm nozzle, 0.2 mm layers. The wall sizes, bridge layers and hole
  sizes assume them.

## Geometry

Frame: origin at the board centre on the board's bottom face. X points east, Y north, Z toward
the scene (the board's top side). A board point (x, y) in KiCad is at (x − 132, 132 − y). The
script's parameters name every size. The board values come from the board STEP
(`kicad_export --outputs step`) and are rechecked against it when the board changes:

- `top_h` and `bot_h`: the tallest part on each side.
- `lens_x` and `lens_y`: the lens cutout centre.
- `hole_x`: the mounting holes.
- `usb_*`, `rec_*` and `rj_*`: J2 (its shell width, height and mouth centre) and the J1 mouth.
- `sw*`: the switches.

The camera module comes from `../lib/Module_SZYTF.3dshapes/` (its drawing is not to scale).

- **North face, flat, no board in sight** (user decisions 2026-12-01). A 0.8 mm wall (`skin_t`)
  covers the board's north edge, `edge_clr` = 0.2 mm in front of it (the board's outline
  tolerance), so the face sits at `usb_face`. J2's USB-C mouth is then about 0.5 mm behind the
  face, in a rounded opening that follows its shell with 0.1 mm clearance (`rec_w`, `rec_h`,
  `usb_clr`): no board shows round it. A plug's shell passes the opening; its overmold stops on
  the case face. Behind the wall a pocket (`ffc_wall`, `notch_hw`) leaves room for the FFC
  loop and the TRIG wires over the board's FFC notch, and a relief clears C31.
- **J3 removed.** The flat face leaves no room for a plug in J3 (TRIG): its wires are soldered
  to J3's pads instead and run down through the FFC notch beside the cable (user decision
  2026-12-01; the PCB is unchanged). The assembly leaves J3 out.
- **Parting line.** The shells part at the board's bottom face, with a tongue on the front
  shell in a rabbet of the rear shell, except along the north wall, where the board edge sits.
- **RJ45 opening.** A U-shaped slot, open at the parting line, so it prints without bridges. The
  USB-C slot and the FFC pocket in the front shell open toward the board, so their tops print as
  ceilings facing up.
- **Cradle.** Two ribs under the module's hole pairs. They stay inside the module outline,
  because U2 and J1 come up to its edges, and only the bosses round the holes touch the module
  back.
- **Filter ring and `module_gap`.** The ring follows `module_gap` from 3.6 to 7 mm. Below that
  the lens holder comes up into the cutout and the ring has no room.

## Hardware

| Qty | Part | Where |
|---|---|---|
| 4 | M3 × 20 socket head (ISO 4762) | from the back, through the rear shell and the PCB; about 4.3 mm into the insert |
| 4 | M3 heat-set insert, 4.5 mm OD × 6 mm | front-shell columns (Ø4.0 holes), pressed from the PCB side |
| 4 | M2 × 6 thread-forming screw for plastics, head ≤ 2.0 mm tall | module holes into the cradle (Ø1.7 pilots); the head sits in the 4 mm gap between module and board |
| 1 | 850 nm band-pass filter, Ø8 × 1.0 mm | filter ring |

## Assembly order

1. Press the 4 inserts into the front shell with a soldering iron, and press the filter into
   the ring.
2. Unsolder J3. Screw the camera module onto the cradle, lens toward the open side and FFC edge
   north. Plug the FFC into the module. Solder the TRIG wires to the module's back pads (XVS,
   STROBE, GND) and route them north round the module.
3. Lay the PCB, top side up, on the rear-shell columns with the lens through the cutout. Wrap
   the FFC round the notch into J4 (contacts down, see
   [camera](../../docs/hardware/camera.md#ffc-orientation)). Bring the TRIG wires up through the
   notch, in the 1 mm between the cable and the notch's east edge (thin wire, ≤ 0.8 mm over the
   insulation), and solder them to J3's pads: pin 1 XVS, pin 3 STROBE, pins 2 and 4 GND
   ([camera](../../docs/hardware/camera.md#strobe)).
4. Press the filter ring into the lens cutout from the top.
5. Fit the front shell and fit the 4 M3 screws from the back.

## Build

From the dev shell, after `kicad_export --outputs step` (any revision of the board):

```sh
hardware/enclosure/build.sh                                # every output in build/
hardware/enclosure/build.sh --param module_gap="5 mm"      # with any enclosure parameter changed
```

| Output | What |
|---|---|
| `front-shell.3mf`, `rear-shell.3mf`, `filter-ring.3mf` | print files, each laid on its print face |
| `espion-cam-enclosure.sc`, `.step` | the three parts |
| `espion-cam-assembly.sc`, `.step` | board (KiCad STEP, without J3), OV9281 module, enclosure, filter, inserts, screws, FFC and TRIG wire stand-ins, and the `Optics` component (below) |

The `Optics` component shows the optics as see-through cones, up to 60 mm above the board's
bottom face. They don't take part in the checks below:

- `CameraFoV_79.3deg` (blue): the lens view, 79.3° from the lens tip (Ø5).
- `LedIllumination_90deg` (orange): the union of the 12 LEDs' 90° viewing-angle cones (Amicc
  ADE-880-017: half intensity at ±45°), each from its LED's dome top, one body.

`src/espion-cam-enclosure.json` and `src/espion-cam-assembly.json` are the sources. Edit them,
or rebuild in SolidCraft and write the change back into the script. `solidcraft-cli script`
cannot export these designs yet, because their bodies move into components.

## Checks

Run on this design (2026-12-01, board commit 32967e5):

- **Assembly interference:** no part of the enclosure touches the board or the module. The
  overlaps left are the intended fits:
  - the heat-set inserts in their holes;
  - the M2 screws in their pilots, and their heads on the module's mounting rings;
  - the filter and the ring's crush ribs;
  - the FFC stand-in in the two connectors.
- **View cone:** a cone at the 79.3° view angle from the lens tip (Ø5) reaches only the
  filter. The LED cones reach past the funnel's wall: the funnel cuts each LED's beam beyond
  39.7° outward, which is outside the camera's view at every distance.
- **Overhangs**, from the face normals in print orientation: no downward face steeper than 45°
  from vertical, except the bed faces, the counterbore bridge layers and the debossed labels.
  The funnel's inner face overhangs at 39.7° and its outer face leans the other way.
- **Funnel:** it clears every top-side part, the stems and the corner columns (part of the
  interference check above).
- **Parameters:** `module_gap` (3.6, 6, 7 mm), `top_h` and `bot_h` rebuild without errors.

## Risks and first-print checks

- **Module drawing.** The module comes from a drawing that is not to scale. Measure the module
  connector's height, the lens-holder height (`blk_h`), the lens tip height (`tip_h`) and the
  hole positions on the first module, then adjust the parameters
  ([camera](../../docs/hardware/camera.md#first-board-checks), check 7).
- **Back of the module.** The parts on the module's back are not modelled. The cradle touches
  only the rings round the holes.
- **FFC room.** The FFC stiffener and J4's insertion depth are not known. The loop has room up
  to `ffc_wall`, 3.2 mm past the notch edge (the board edge plus `edge_clr`); a longer stiffener
  would need the cover wall there thinner than `skin_t`.
- **USB-C plugs.** The receptacle sits about 0.5 mm behind the face. Plugs whose overmold
  meets the face before their shell is fully in would not latch; standard plugs leave more than
  that between overmold and receptacle. Try your cables on the first print.
- **Narrow band-pass filter off axis.** An interference filter's passband moves toward shorter
  wavelengths off axis, roughly 40 nm at the 39.7° field edge for a typical coating. The image
  edges may lose 850 nm light. Check this on the first images.
- **PLA heat.** PLA softens from about 55 °C. Measure the inside temperature during the
  board's thermal run, and reprint in PETG or ASA if it gets close.
- **Flexures and printed thread.** PLA flexures are for occasional presses. The printed tripod
  thread wears with repeated mounting; a heat-set insert can replace it by changing the
  `TripodHole` and `TripodThread` features.
