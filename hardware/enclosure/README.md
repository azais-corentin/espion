# espion-cam enclosure

3D-printed enclosure for the espion-cam board and its OV9281 camera module, and the assembly
of both with the enclosure. Built with SolidCraft from the command scripts in `src/`; every
other file is generated into `build/` (gitignored), but for the STEP file of the
[web viewer's assembly](../assembly/README.md). Licensed under CERN-OHL-P-2.0 (`../LICENSE`).

| Part | Prints on | Supports | Holds |
|---|---|---|---|
| Front shell | its front face | none | M3 heat-set inserts and the crush bumps that clamp the PCB, RESET/BOOT flexure buttons, the funnel round the lens and the LED ring, side vents, RJ45 latch chamfer, pockets over C46/C47, the top of the USB-C opening |
| Rear shell | its back face | none (counterbores bridged in two 0.2 mm layers) | the PCB on 4 columns, the strip below the north seam with the bottom of the USB-C opening, the camera module on its cradle, the 1/4"-20 tripod thread, the rear vents, the RJ45 opening |
| Filter holder, front part | its front face | none | the 850 nm filter behind its lip, just in front of the lens; three ribs wedge it into the PCB's lens hole; shields the lens from the LED ring's sideways light |
| Filter holder, back part | its knob | none | screws into the front part from behind the PCB and presses the filter against the lip |

For the **first prototype with J3 fitted**, use the [prototype shells and wiring order](#j3-prototype)
instead of removing J3. The standard shells below are for direct soldering.

## Decisions

User decisions, 2026-12-01:

- **Front opening.** A cone on the lens axis that clears the lens view (79.3°) and the
  outermost ray of every LED over that angle. Its wall is the view-cone slope (39.7° from
  vertical), so it prints face-down without supports. There is no window.
- **Funnel.** The opening's wall carries on inside the case as a 1.6 mm thick funnel (`fun_t`),
  down to `fun_gap` = 0.5 mm above the LED domes. It hides the board and the inside of the case
  and keeps stray light (LED light bounced inside the case, ambient light) away from the lens.
  Only the LED ring, the filter holder and the board between them show through it. Its inner face is
  the opening's cone, so it blocks no LED light over the camera's view. A dark filament for the
  front shell helps with the stray light.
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
  as a parametric modeled custom 60° thread 0.25 mm over the UNC major diameter, for PLA, with a
  0.8 mm 45° entry chamfer.
- **Vents.** Slots through the back under U2 and U6, plus six diamond-ended 45° slots on both the
  east and west front-shell walls so heat from U4/LEDs/U6 escapes without trapping hot air at the
  top of the case.
- **Material:** PLA, 0.4 mm nozzle, 0.20 mm layers for every part: Bambu Studio's default
  *0.20mm Standard* profile on a P2S (user decision, 2026-12-21).

User decisions, 2026-12-13 (assembly review):

- **North seam.** Below the north seam (`z_seam`, at the front column faces) the wall in front of
  the board's north edge belongs to the rear shell, so the front shell goes straight down past
  J2's mouth. The north face stays flat and shows no board.
- **USB-C overmould recess.** Keep a pocket around the USB-C opening so the overmould
  can enter the wall. The original single-line web under the socket disappeared in print.
- **Filter holder** (user decision, 2026-12-22). The [holder](#filter-fit-and-installation) is two
  rigid parts that screw together through the lens hole, one from each side of the PCB, and pinch
  the filter between two flat rings. It has no flexing parts: the snap-in ring before it broke a
  clip on removal and the filter during assembly. The front part rises above the LED domes to act
  as the flare shield.
- **C46 / C47.** Ø11 × 1.0 mm pockets in the inside of the front wall leave the electrolytic
  capacitors room up to their datasheet maximum height.
- **Board clamp.** The shells meet only at the parting face. The board is clamped by crush bumps
  under the front columns, which flatten by whatever the board's thickness asks.
- **Stand-ins.** The TRIG wires are three wires from the module's back pads to J3's pads, and the
  FFC bends round the notch edge with a 1 mm inner radius.

## Geometry

The shells grow outwards: 3.2 mm sides, 2.4 mm front and 2.9 mm back, for 71.4 × 69.5 ×
33.02 mm overall at the default settings. Print both halves together as a matched pair;
the tongue and rabbet moved with the outside walls.

Frame: origin at the board centre on the board's bottom face. X points east, Y north, Z toward
the scene (the board's top side). A board point (x, y) in KiCad is at (x − 132, 132 − y). The
script's parameters name every size. The board values come from the board STEP
(`kicad_export --outputs step`) and are rechecked against it when the board changes:

- `top_h` and `bot_h`: the tallest part on each side.
- `lens_x` and `lens_y`: the lens cutout centre.
- `hole_x`: the mounting holes.
- `usb_*`, `rec_*` and `rj_*`: J2 (its shell width, height and mouth centre) and the J1 mouth.
- `sw*`: the switches.
- `c46_*`, `c47_*`, `c31_*` and `j3_x`: C46, C47, C31 and J3.

The camera module comes from `../lib/Module_SZYTF.3dshapes/` (its drawing is not to scale).

- **North face.** A 1.6 mm wall (`skin_t`) covers the board's north edge, `edge_clr` =
  0.2 mm in front of it. The recess (`usb_rec`) leaves 0.8 mm of plastic in the rear strip
  below J2. The opening follows the connector shell with 0.3 mm clearance (`rec_w`, `rec_h`,
  `usb_clr`) inside the overmould recess. The front shell has the opening's top half and a U-slot down to
  the seam through the whole wall; the rear shell's strip has its bottom half (no thin knife-edge
  cusps). Behind the wall a pocket (`ffc_wall`, `notch_hw`, down to `ffc_bot`) leaves room for the
  FFC and the TRIG wires over and below the board's FFC notch, a pocket over the board's north
  edge takes the wires to J3's pads, and a widened relief clears C31.
- **J3 removed.** The flat face leaves no room for a plug in J3 (TRIG): its wires are soldered
  to J3's pads instead and run down through the FFC notch beside the cable (user decision
  2026-12-01; the PCB is unchanged). The assembly leaves J3 out.
- **Parting line.** The shells part at the board's bottom face, with a tongue on the front
  shell in a rabbet of the rear shell, except along the north wall, where the board edge sits.
  All vertical mating faces between the shells (the tongue/rabbet, the north seam against the
  rear strip, and the rear step under the board's north edge, which also clears J2's shield pads
  by 0.4 mm) keep `lip_clr` = 0.2 mm radial/horizontal clearance so the shells slide together
  without binding. The tongue stops `lip_gap` = 0.3 mm short of the rabbet floor, so the parting
  face is the only place the shells meet. The front columns' faces sit `z_cf` = 0.2 mm above the
  nominal board top, clear of a board at its thickest; their crush bumps (`bump_d` = 0.8 mm at
  `bump_r` = 3.25 mm, 0.6 mm clear of the insert OD, `bump_h` = 0.4 mm) reach a board at its
  thinnest, so every board within ±0.16 mm is clamped.
- **RJ45 opening.** A U-shaped slot, open at the parting line, so it prints without bridges, with
  a 45° chamfer starting 1 mm out from the inner face over the jack for thumb clearance
  on the RJ45 plug's release latch.
- **RESET / BOOT flexures.** Both tongues share the same 10 mm lever length (`tg2_root` = −18.8 mm,
  clear of the front opening up to `top_h` = 11 mm) with `stem_gap` = 0.4 mm above the nominal
  switch actuators so a thick board or high-tolerance switch never pre-presses a button. Labels
  are 3.0 mm tall (`txt_h`), placed clear of both flexure slots.
- **Cradle.** Two ribs support the four mounting pads inside the module's hole rings. The
  [PoE relief](#poe-fit) trims the west rib and **both** west bosses, not the camera or
  its mounting centres. The east rib is unchanged.
- **Tripod.** The thread is `tri_depth` = 6.0 mm deep, its drill tip 0.8 mm under the boss top,
  and the boss top `tri_gap` behind the module back, which leaves room for the TRIG wires and
  their joints. When the module moves back far enough, the rear floor goes deeper to keep this
  (`z_bi`).
- **Filter holder and `module_gap`.** The holder sits at a fixed height on the PCB and allows a
  `module_gap` of 3.5 to 4.4 mm. Below that the filter comes closer than 0.6 mm to the lens tip;
  above it the lip gets into the view.
- **Filter lip.** The lip and the pressing ring have the same inner radius (`fh_ring_r` = 3.6 mm),
  so they squeeze the glass without bending it. The lip reaches about 0.65 mm into the view cone of
  the full Ø5 lens, but clears the cone from the lens opening (about Ø1.5, estimated from a photo)
  with a 0.5 mm margin around it. With the lens 0.35 mm off centre it just touches that margin.
- **Filter play.** The filter must stop the screw before the back part reaches the PCB, or it would
  rattle. `fh_steps` makes the back part a whole number of layers longer than needed for that, and
  the rest is axial play between holder and PCB: `fh_gap`, 0.19 mm for the measured filter and
  board, ±0.1 mm for the print. The three ribs (`fh_rib_r`) are there to take it up.

## PoE fit

Measure perpendicular to U2's pin row, from the **west edge of the main PCB** to the
transformer face nearest the lens. This is not the loose module's thickness. Tack one pin
and check both ends of that face at camera height (4–6 mm above the board) and again at
the free end. **Aim for 16.9 mm or less over the entire height** so the board can drop in
straight past the camera. Check the upright module and the far side of the transformer
against the shell as well. Finish soldering only after a dry fit, then check again.

The nominal camera PCB starts at 17.2 mm (17.1 mm at maximum centred width). The west
boss flats start at 17.5 mm, leaving 0.85 mm around the Ø1.7 pilots on that side. Beyond
the blind pilots the rib slopes away at 45° to 19.5 mm at the floor. That helps a leaning
module **once seated**; it does not make an oversized transformer pass through the camera
PCB during insertion. Even a face that reaches 17 mm at 5 mm above the board but leans
out to 18 or 19 mm at the tip fouls the cradle. If the parts touch, reseat U2 or select
another module. Don't pull the board down with the case screws.

The [footprint and STEP](../lib/README.md#converter_dcdc_sdapodp1435-5v-converter_dcdc_sdapoconverter_dcdc_sdapo_dp1435_tht)
show the fitted limit. Use the **PoE transformer and west M2 pilot** and **USB-C recess and
rear strip** sections in `espion-cam-assembly.sc` to inspect the two fits.

## Hardware

| Qty | Part | Where |
|---|---|---|
| 4 | M3 × 20 socket head (ISO 4762) | from the back, through the rear shell (Ø6.1 × 3.8 mm counterbores at the default size) and the PCB; about 3.8 mm into the insert (a deeper cavity needs a longer screw) |
| 4 | M3 heat-set insert, 4.5 mm OD × 6 mm | front-shell columns (Ø4.0 holes), pressed from the PCB side to 0.2 mm below the column face |
| 4 | M2 × 6 thread-forming screw for plastics, head ≤ Ø3.8 × 2.0 mm | through the module into Ø1.7 × 5 mm blind pilots; about 4.4 mm of engagement; the head sits in the 4 mm gap between module and board |
| 1 | 850 nm band-pass filter, Ø8 × 1.0 mm | filter holder |
| 3 | thin wire, ≤ 0.8 mm over the insulation | TRIG: module XVS, STROBE and GND back pads to J3 pads 1, 3 and 4 |

## Filter fit and installation

Use the same holder for either shell set. It can only be fitted and removed with the PCB out of the
case, because it is screwed together from both sides. The defaults are the measured lens hole
(`fh_hole_d` = 16.15 mm), board (`fh_board_t` = 1.615 mm) and filter (`filter_t` = 1.00 mm). The
PCB's nominal drawing and the shell stack-up are unchanged.

**Another filter or board.** Measure both and set `filter_t` and `fh_board_t`. Without
measurements, set `fh_stack_tol` to 0.25 mm, which covers filters of ±0.1 mm at the cost of more
play.

**Slicing (P2S, Bambu Studio).** Import the 3MF files and keep the defaults: *0.20mm Standard* and
*Bambu PLA Basic*, no supports, no variable layer height. Bambu Studio 2.8 adds no brim to these
parts. The heights are set on 0.20 mm layers. The 3MF files set orientation, not slicer settings.
`nix run .#bambu-studio` starts the slicer from this repo's flake.

1. Screw the two parts together without the filter. The thread must turn freely; clear any strings.
2. Lay the front part face down on the table and press the PCB onto it, LEDs down, until the flange
   sits flat. Keep clear of the LED domes.
3. Drop the filter into the front part from the back. It must fall in and lie flat; never push it.
4. Screw in the back part with a fingertip, or tweezers in two opposite notches, and **stop when it
   first resists**. The knob must still have a visible gap to the PCB. Every 3° after first contact
   adds about 10 N on the glass, and a firm finger pinch gives about 60 to 85 N, which may crack it
   (calculated, not measured). Practise with a spare disc first.
5. Shake the board gently. If the filter rattles, tighten a few degrees more.

To take the filter out, unscrew the back part and tip the filter out. To take the front part off,
push it out from the back.

- **Loose front part.** If the ribs do not grip the hole, raise `fh_rib_r` by 0.05 mm and print the
  front part again.
- **Loosening.** Only thread friction holds the back part. Check it after a warm run. If it works
  loose, tighten it again, or wrap one turn of PTFE tape round the thread.

## Assembly order

Check [U2's fit](#poe-fit) first, for either set of shells.

1. Press the 4 inserts into the front shell with a soldering iron, 0.2 mm below the column faces.
   [Fit the filter holder and the filter](#filter-fit-and-installation) to the bare PCB. Tape over
   both sides of the holder until the soldering is done.
2. Unsolder J3 and wick its pads flat. Solder the three TRIG wires to the module's back pads
   (XVS, STROBE, GND), leave a small service loop behind the module, and lay them along the module
   back toward its FFC edge. Then screw the module onto the cradle, lens toward the open side and
   FFC edge north, and plug the FFC into the module.
3. Lay the PCB, top side up, on the rear-shell columns with the lens through the cutout. Wrap the
   FFC round the notch into J4 (contacts down, see
   [camera](../../docs/hardware/camera.md#ffc-orientation)). Bring the TRIG wires up through the
   notch, in the 1 mm between the cable and the notch's east edge, in a row from the south: GND,
   STROBE, XVS. Tilt the board's north edge slightly up (or shield the rear shell's north strip
   with Kapton tape) while soldering them to J3's pads: pin 1 XVS, pin 3 STROBE, pin 4 GND
   ([camera](../../docs/hardware/camera.md#strobe)), so the soldering iron cannot soften the PLA
   strip.
4. Take the tape off and check that the filter is clean.
5. Lower the front shell straight onto the rear shell and fit the 4 M3 screws from the back.

## Build

From the dev shell, after `kicad_export --outputs step` (any revision of the board):

```sh
hardware/enclosure/build.sh                                # every output in build/
hardware/enclosure/build.sh --param module_gap="5 mm"      # with any enclosure parameter changed
```

The assembly is built on the enclosure design, so the board, module, filter, fasteners, stand-ins
and optics follow its parameters, a `--param` value included.

| Output | What |
|---|---|
| `front-shell.3mf`, `rear-shell.3mf`, `filter-front.3mf`, `filter-back.3mf` | print files, each laid on its print face |
| `espion-cam-enclosure.sc`, `.step` | the four parts |
| `espion-cam-assembly.sc`, `.step` | the enclosure design with the board (KiCad STEP, without J3), OV9281 module, filter, inserts, screws, FFC and TRIG wire stand-ins, and the `Optics` component (below) |
| `espion-cam-mechanics.step` | the assembly without the board, for the [web viewer](../assembly/README.md). Without `--param`, also copied to `../assembly/` and committed there |
| `jst-sh-4.sc`, `espion-cam-j3.sc` | J3 and its cable, alone and in the unmodified case for a [fit study](#j3-fit-study); not the assembly to print |
| `front-shell-j3.3mf`, `rear-shell-j3.3mf` | prototype shells for the plugged-in cable; use the same filter holder |
| `espion-cam-prototype.sc`, `.step` | first prototype with both openings and the four-wire return |

The `Optics` component shows the optics as see-through cones, up to 60 mm above the board's
bottom face. They don't take part in the checks below:

- `CameraFoV_79.3deg` (blue): the lens view, 79.3° from the lens tip (Ø5). The module's 79.3°
  is the diagonal angle, so the cone covers the image corners.
- `LedIllumination_90deg` (orange): the union of the 12 LEDs' 90° viewing-angle cones (Amicc
  ADE-880-017: half intensity at ±45°), each from its LED's dome top, one body.

The enclosure and assembly sources are `src/espion-cam-enclosure.json` and
`src/espion-cam-assembly.json`. Edit them,
or rebuild in SolidCraft and write the change back into the script. `solidcraft-cli script`
cannot export these designs yet, because their bodies move into components. Edge and face picks
are numbers: the bed chamfers and print faces are picked with each part moved onto its bed at
z = 0, so they hold for any size.

## J3 fit study

Open `build/espion-cam-j3.sc`. The front shell is translucent. Expand **J3 TRIG** to hide
the wire exits or the plug independently of the header. Pair the **J3 side clearance** view
with the **Through J3 pin 2** section, or **J3 plan** with **Through J3 blades**. The case
has not been relieved for J3: interference here is intentional.

`src/jst-sh-4.json` models the [JST SH](https://www.jst-mfg.com/product/pdf/eng/eSH.pdf)
side-entry pair (pp. 1–3) with the solder plane at Z = 0, the rear of the header moulding at
Y = 0 and the cable leaving toward +Y. The plastic envelopes and pitch follow the drawing;
the keys, contacts and clips are approximations from the drawing and
[photos](https://www.adafruit.com/product/4208). The [lead photo](https://www.amazon.fr/dp/B01N6S8S21)
shows pull tabs, so the model uses the 7 mm shoulder (`shoulder_w`; 5 mm without tabs).
Wire colours are illustrative, not a pinout. `lead_out` shows the straight exit only, not a
bend or a route to the module. `src/espion-cam-j3.json` replaces the three direct wires with
this pair, located from J3's pad row and the original board STEP. Recheck `j3_back` and
`j3_base` when that STEP changes.

## J3 prototype

`src/espion-cam-prototype.json` builds on the fit study. On the north face the 7.8 × 3.6 mm
plug opening cuts through the front shell and lowers the rear shell's lip locally. Below it a
4.6 mm wide slot in the rear shell takes four wires in one row. The slot is open at the top, into
the plug opening: with the front shell and the board off, a ready-made cable drops in from above,
and the module comes out with its cable attached. `port_clr` sets the clearance on each side; move
`return_z` down if the cable needs a gentler bend. The model shows the loop and the first 4 mm of
wire inside the wall, not the route to the module or the slack needed to unplug it.

Print `front-shell-j3.3mf`, `rear-shell-j3.3mf`, `filter-front.3mf` and `filter-back.3mf`. Follow the standard
[assembly order](#assembly-order) with these changes:

- Leave J3 on the board. Solder the cable's loose ends to the module before it goes into the case.
  Check pin numbers rather than colours: 1 XVS, 2 GND, 3 STROBE, 4 GND. Insulate any unused
  ground end.
- After screwing the module in, lay the four wires side by side at the bottom of the rear slot,
  plug outside, before the PCB goes in.
- Only the FFC goes through the PCB notch. Keep slack inside, away from the board supports.
  Close the case, then seat the plug through the upper opening. Feed slack back through the
  slot without pulling on the crimps. Check the actual bend before use.

## Checks

Checks for the standard assembly, with J3 plugged in only on the prototype shells:

- **Assembly interference:** the overlaps are the intended fits:
  - the heat-set inserts in their holes;
  - the M2 screws in their pilots, and their heads on the module's mounting rings;
  - the filter holder's three ribs in the lens hole;
  - the crush bumps on the board (the board STEP is 0.1 mm thinner than the stack-up);
  - the FFC stand-in in the two connectors.

  The TRIG wires touch only their pads and clear the front shell by ≥ 0.30 mm.
  The holder's flange is at the measured PCB top, not the thinner STEP surface.
- **PoE insertion:** at the [16.9 mm limit](#poe-fit) the transformer clears the nominal
  camera PCB by 0.30 mm, the two west screw heads by 0.40 mm and the cradle by 0.60 mm
  all the way down.
- **Clearances and fitting:** the front shell clears J2 by 0.30 mm (rear shell 0.28 mm against the
  STEP, 0.30 mm nominal), clears the switch actuators by 0.42 mm, clears the rear shell by 0.20 mm
  across all vertical mating faces as it lowers into place, and clears RJ45 by ≥ 0.45 mm. The
  filter holder clears the LED bodies by 0.375 mm, the lens-holder block by 0.65 mm and the
  filter's underside is 1.1 mm above the lens tip.
- **View cone:** a cone at the 79.3° view angle from the lens tip (Ø5) reaches only the
  filter and the holder's lip ([filter lip](#geometry)). The LED cones
  reach past the funnel's wall: the funnel cuts each LED's beam beyond 39.7° outward, which is
  outside the camera's view at every distance.
- **Overhangs**, from the face normals in print orientation: no downward face steeper than 45°
  from vertical, except the bed chamfers, the counterbore bridge layers, the debossed labels, the
  roofs of the holder's grip notches (straight, about 1.1 mm) and the tripod
  thread's upper flank (60°, as any printed 60° thread). The funnel's inner face overhangs
  at 39.7° and its outer face leans the other way. The side vents end in 45° points.
- **Funnel:** it clears every top-side part, the stems and the corner columns (part of the
  interference check above).
- **Parameters:** the printed parts rebuild at `module_gap` (3.5, 4.4 mm), `filter_t` (0.9, 1.1 mm), `top_h` (9, 11 mm)
  and `bot_h` (13.1, 16, 18 mm) with no feature errors, warnings or unconstrained sketches.
  These are geometry checks, not guaranteed assembly fits. Recheck the board, module
  and screw lengths before printing a non-default size.

## Risks and first-print checks

- **Module drawing.** The module comes from a drawing that is not to scale. Measure the module
  connector's height, the lens-holder height, the lens tip height (`tip_h`), the lens
  axis's distance from the FFC edge and the hole positions on the first module, then adjust the
  parameters ([camera](../../docs/hardware/camera.md#first-board-checks), check 7).
- **Back of the module.** The parts on the module's back are not modelled. The cradle touches
  only the rings round the holes; the TRIG wires run along the back.
- **FFC room.** J4's insertion depth is 3.8 mm (JUSHUO AFA07 drawing section A-A), while the
  supplied cable's stiffener length/thickness and minimum bend radius remain to be measured. The
  cable has room up to `ffc_wall`, 3.2 mm past the notch edge (the board edge plus `edge_clr`); a
  longer stiffener would need the cover wall there thinner than `skin_t`.
- **USB-C plugs.** Check the cable on the bare board. Fully inserted, its shoulder should
  sit **at least 1.05 mm past the PCB edge** (about 0.56 mm past J2's mouth). The recess
  accepts a 12.35 × 6.5 mm overmould with 0.3 mm clearance all round. The extra 0.05 mm
  in the seating check follows [USB Type-C 2.0, Fig. 3-80](https://www.usb.org/sites/default/files/USB%20Type-C%20Spec%20R2.0%20-%20August%202019.pdf#page=136).
  A short plug may bottom out on the thicker web before it latches. Try the actual
  cable; do not force it. Check the sliced rear strip for two continuous lines below J2.
- **Board clamp.** The crush bumps print as two layers; check that the shells close fully at
  the parting face with the screws tight.
- **Narrow band-pass filter off axis.** An interference filter's passband moves toward shorter
  wavelengths off axis, roughly 40 nm at the 39.7° field edge for a typical coating. The image
  edges may lose 850 nm light. Check this on the first images.
- **PLA heat.** PLA softens from about 55 °C. Measure the inside temperature during the
  board's thermal run, and reprint in PETG or ASA if it gets close.
- **Flexures and printed thread.** PLA flexures are for occasional presses. The printed tripod
  thread wears with repeated mounting; a heat-set insert can replace it by changing the
  `TripodHole` feature.
- **Filter lip and the picture.** On the first images, check that the corners are not darker than
  the rest. If they are, the lens opening is wider than estimated: raise `fh_ring_r` by up to 0.2 mm.
- **Filter holder.** Not printed yet. Check that the thread turns freely, the ribs hold the front
  part, the filter does not rattle, and it is still tight after a day.
