# espion-cam enclosure

3D-printed enclosure for the espion-cam board and its OV9281 camera module, and the assembly
of both with the enclosure. Built with SolidCraft from the command scripts in `src/`; every
other file is generated into `build/` (gitignored). Licensed under CERN-OHL-P-2.0
(`../LICENSE`).

| Part | Prints on | Supports | Holds |
|---|---|---|---|
| Front shell | its front face | none | M3 heat-set inserts and the crush bumps that clamp the PCB, RESET/BOOT flexure buttons, the funnel round the lens and the LED ring, side vents, RJ45 latch chamfer, pockets over C46/C47, the top of the USB-C opening |
| Rear shell | its back face | none (counterbores bridged in two 0.2 mm layers) | the PCB on 4 columns, the strip below the north seam with the bottom of the USB-C opening, the camera module on its cradle, the 1/4"-20 tripod thread, the rear vents, the RJ45 opening |
| Filter ring | its rear face, including the PCB bridges | none (bridge roofs and a one-line ledge) | the 850 nm filter just in front of the lens; clips to the PCB; shields the lens from the LED ring's sideways light |
| Filter installation base and reversible plunger | base bottom and broad installer rim | none | reusable bench tools for both assemblies, not left in the camera |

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
  Only the LED ring, the filter ring and the board between them show through it. Its inner face is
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
- **Material:** PLA, 0.4 mm nozzle, 0.2 mm layers for the shells and base. Use the
  [finer layer profile](#filter-fit-and-installation) for the holder and plunger.

User decisions, 2026-12-13 (assembly review):

- **North seam.** Below the north seam (`z_seam`, at the front column faces) the wall in front of
  the board's north edge belongs to the rear shell, so the front shell goes straight down past
  J2's mouth. The north face stays flat and shows no board.
- **USB-C overmould recess.** Keep a pocket around the USB-C opening so the overmould
  can enter the wall. The original single-line web under the socket disappeared in print.
- **Filter ring.** The [removable holder](#filter-fit-and-installation) sits flat on the PCB around
  the lens opening. Three curved bridges catch behind the board. The filter sits on a flat annular seat
  above the 45° underside bore, `filter_gap` = 0.8 mm above the nominal lens tip. The ring rises
  above the LED domes to act as the flare shield.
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
- **Filter ring and `module_gap`.** The ring follows `module_gap` from 3.6 to 6 mm. Below that
  the lens holder comes up into the cutout and the ring has no room; above it the view cone
  reaches the skirt.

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
| 1 | 850 nm band-pass filter, Ø8 × 1.0 mm | filter ring |
| 3 | thin wire, ≤ 0.8 mm over the insulation | TRIG: module XVS, STROBE and GND back pads to J3 pads 1, 3 and 4 |

## Filter fit and installation

Use the same holder and tools for either shell set. The defaults target the first measured board
(`cut_d` = 16.15 mm, `ring_board_t` = 1.61 mm) and Ø8 × 1 mm glass. The PCB's nominal drawing
and shell stack-up are unchanged. The shoulder has a flat 0.4 mm land: the board face, not the
diameter of the routed edge, sets the holder height.

**Print calibration.** The original Ø15.4 skirt printed at Ø15.2. `skirt_comp` adds half the
diameter shortfall (0.10 mm) to the skirt and hook radii, not to the glass fit, optical bore
or shield. For a dimensionally accurate printer use `--param 'skirt_comp=0 mm'`. Aim for a
printed Ø15.75 skirt, measured away from the catches, and `hook_bite` = 0.30 mm radial catch
past the hole. Check the hooks independently: they need not shrink like the skirt.

**PCB catches.** Three double-ended bridges run around the skirt, each 1.0 mm thick over
an 80° arc (about 10.4 mm along its centre). Both ends join the fixed skirt in the first
layer. A 45° ramp guides the centred hook into the board opening. Before installing glass,
check that no strings or sagging strands join a bridge to the shoulder above it. Press each
pad inward and check it returns. Test on the bare board first; stop if a bridge whitens,
cracks or fails to spring back. Release the print by flexing the bed, not by prying on a hook.

**Holder and plunger only:** use a 0.20 mm first layer, then fixed 0.14 mm layers,
0.45 mm wall lines and no supports. At the default dimensions this gives 1.10 mm from
the rim to the seated glass and eight layers (1.12 mm) of plunger projection in OrcaSlicer.
At 0.20 mm throughout, these can round to 1.00 and 1.20 mm respectively. The 3MF files
set orientation, not slicer settings.

**Glass fit trials.** Three curved arms hold the edge of the glass. The through slots let the
arms flex outward, independently of the PCB clips. Each shoe has a 0.6 mm entry ramp and a
0.4 mm straight contact face. Clear strings from the slots and check that all three arms
can flex and return before inserting anything. Reject any print with a damaged PCB clip.

The suffix gives nominal radial spring travel, not a scale factor. Start with
`filter-ring-spring-0.10.3mf`, then try 0.15 and 0.20 if needed. The unnumbered holder uses
`spring_press` (default 0.15 mm). Use fresh prints and a gauge disc first. With the glass
seated, invert over a soft tray and tap the holder repeatedly; reject a fit that shifts,
rattles or releases the glass. Repeat after a warm run. Check for stray light through
the new slots with the LEDs on and off. Check the slicer preview for open slots and
continuous paths up all three clips. Print the plunger broad rim down:
the last few layers should show a raised ring (Ø7.8 outside, Ø5.4 inside, 1.2 mm
wide) with continuous perimeters. A flat end cannot seat the filter.

1. **Off the PCB**, put the holder hooks down in the base. The slotted inner ring sits on
   the raised support; the bridges hang free. The rim and plunger must both slide freely in the
   guide without rocking. Remove any burrs. Keep particles away from the glass.
2. With the broad end up, try the plunger in the empty holder. Its shoulder must stop on the
   rim. Compare the printed nose projection with the measured seat depth minus the actual
   glass thickness (nominal difference 1.12 mm). The previous 1.07 mm nose allowed for a
   protective film. Smooth and clean the bare face; trapped grit can scratch the coating.
   If the glass seats before the stop, do not force the shoulder down.
3. Lay the glass flat in the entrance. Press by hand, straight down, watching through the
   open centre. Stop at the seat or rim, whichever comes first. If the glass tilts or binds,
   **stop**;
   check the print and use a lighter fit, not a clamp. Check the recess at three points and
   inspect the edge and coating. Lift the holder by the rim through the two side openings.
4. After soldering, support the PCB and centre the holder over the opening. Reverse the
   plunger: the broad, hollow end presses the outer rim, not the glass. Keep clear of the LED
   domes. Press squarely until all three hooks engage and the land sits flat.
5. To remove, disconnect power and lift the PCB clear of the camera module. Compress the
   three release pads inward from the rear and lift the holder out. Do not pull against the
   catches. Qualify an empty holder over ten installation/release cycles: no cracks, permanent
   set, rattle or release when inverted and gently shaken. Repeat the retention check after
   the thermal run. A CAD fit does not qualify a printed spring.

## Assembly order

Check [U2's fit](#poe-fit) first, for either set of shells.

1. Press the 4 inserts into the front shell with a soldering iron, 0.2 mm below the column faces.
   [Seat the filter off the board](#filter-fit-and-installation), steps 1–3.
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
4. Fit the holder with the reversed plunger after all soldering is finished
   ([filter installation](#filter-fit-and-installation), step 4).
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
| `front-shell.3mf`, `rear-shell.3mf`, `filter-ring.3mf` | print files, each laid on its print face |
| `filter-ring-spring-0.10.3mf`, `filter-ring-spring-0.15.3mf`, `filter-ring-spring-0.20.3mf` | glass fit trials; only the radial travel at the spring shoes changes |
| `filter-installation-base.3mf`, `filter-installation-plunger.3mf` | print one of each for the bench |
| `filter-installation-tools.sc`, `.step` | fixture at its travel stop; the editable design includes the holder for reference, the STEP contains the two tools only |
| `espion-cam-enclosure.sc`, `.step` | the three parts |
| `espion-cam-assembly.sc`, `.step` | the enclosure design with the board (KiCad STEP, without J3), OV9281 module, filter, inserts, screws, FFC and TRIG wire stand-ins, and the `Optics` component (below) |
| `jst-sh-4.sc`, `espion-cam-j3.sc` | J3 and its cable, alone and in the unmodified case for a [fit study](#j3-fit-study); not the assembly to print |
| `front-shell-j3.3mf`, `rear-shell-j3.3mf` | prototype shells for the plugged-in cable; use the same `filter-ring.3mf` |
| `espion-cam-prototype.sc`, `.step` | first prototype with both openings and the four-wire return |

The `Optics` component shows the optics as see-through cones, up to 60 mm above the board's
bottom face. They don't take part in the checks below:

- `CameraFoV_79.3deg` (blue): the lens view, 79.3° from the lens tip (Ø5). The module's 79.3°
  is the diagonal angle, so the cone covers the image corners.
- `LedIllumination_90deg` (orange): the union of the 12 LEDs' 90° viewing-angle cones (Amicc
  ADE-880-017: half intensity at ±45°), each from its LED's dome top, one body.

The enclosure, fixture and assembly sources are `src/espion-cam-enclosure.json`,
`src/filter-installation-tools.json` and `src/espion-cam-assembly.json`. Edit them,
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
plug opening cuts through the front shell and lowers the rear shell's lip locally. Directly
below it the 4.6 × 1.6 mm slot takes four wires in one row. The slot roof bridges 4.6 mm.
`port_clr` sets the clearance on each side; move `return_z` down if the cable needs a gentler
bend. The model shows the loop and the first 4 mm of wire inside the wall, not the route to
the module or the slack needed to unplug it.

Print `front-shell-j3.3mf`, `rear-shell-j3.3mf` and `filter-ring.3mf`. Follow the standard
[assembly order](#assembly-order) with these changes:

- Leave J3 on the board. Before soldering to the module, feed the four loose wire ends from
  outside through the rear slot, side by side, with the plug outside. Check pin numbers rather
  than colours: 1 XVS, 2 GND, 3 STROBE, 4 GND. Insulate any unused ground end.
- Only the FFC goes through the PCB notch. Keep slack inside, away from the board supports.
  Close the case, then seat the plug through the upper opening. Feed slack back through the
  slot without pulling on the crimps. Check the printed bridge and the actual bend before use.

## Checks

Checks for the standard assembly, with J3 plugged in only on the prototype shells:

- **Assembly interference:** the overlaps are the intended fits:
  - the heat-set inserts in their holes;
  - the M2 screws in their pilots, and their heads on the module's mounting rings;
  - the filter and three spring shoes in their unloaded position (default 0.15 mm radial travel);
  - the heels of the snap hooks at the nominal PCB cutout (the STEP differs from the measured
    thickness and opening; use the measured dimensions to judge the fit);
  - the crush bumps on the board (the board STEP is 0.1 mm thinner than the stack-up);
  - the FFC stand-in in the two connectors.

  The TRIG wires touch only their pads and clear the front shell by ≥ 0.30 mm.
  The flat ring land is at the measured PCB top, not the thinner STEP surface.
- **PoE insertion:** at the [16.9 mm limit](#poe-fit) the transformer clears the nominal
  camera PCB by 0.30 mm, the two west screw heads by 0.40 mm and the cradle by 0.60 mm
  all the way down.
- **Clearances and fitting:** the front shell clears J2 by 0.30 mm (rear shell 0.28 mm against the
  STEP, 0.30 mm nominal), clears the switch actuators by 0.42 mm, clears the rear shell by 0.20 mm
  across all vertical mating faces as it lowers into place, and clears RJ45 by ≥ 0.45 mm. The
  filter ring must clear the lens holder and the LED bodies.
- **View cone:** a cone at the 79.3° view angle from the lens tip (Ø5) reaches only the
  filter and clears the ring bore above the filter by `fov_m` = 0.3 mm radially. The LED cones
  reach past the funnel's wall: the funnel cuts each LED's beam beyond 39.7° outward, which is
  outside the camera's view at every distance.
- **Overhangs**, from the face normals in print orientation: no downward face steeper than 45°
  from vertical, except the bed chamfers, the counterbore bridge layers, the debossed labels, the
  ring's PCB bridge roofs and one-line land, the prototype's 4.6 mm wire-slot bridge and the tripod
  thread's upper flank (60°, as any printed 60° thread). The funnel's inner face overhangs
  at 39.7° and its outer face leans the other way. The side vents end in 45° points.
- **Funnel:** it clears every top-side part, the stems and the corner columns (part of the
  interference check above).
- **Parameters:** the printed parts rebuild at `module_gap` (3.6, 6 mm), `top_h` (9, 11 mm)
  and `bot_h` (13.1, 16, 18 mm) with no feature errors, warnings or unconstrained sketches.
  These are geometry checks, not guaranteed assembly fits. Recheck the board, module
  and screw lengths before printing a non-default size.

## Risks and first-print checks

- **Module drawing.** The module comes from a drawing that is not to scale. Measure the module
  connector's height, the lens-holder height (`blk_h`), the lens tip height (`tip_h`), the lens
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
