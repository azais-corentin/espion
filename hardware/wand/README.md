# 10 cm calibration wand

A 3D-printed T with four reflective balls: LONG, ORIGIN and SHORT on the bar (62.5 and 37.5 mm apart, 100 mm in
all) and SIDE, 75 mm square to the bar at ORIGIN. It has the proportions of the 40 cm wand built into
`espion-calib`, so the same search finds it. Licensed under CERN-OHL-P-2.0 (`../LICENSE`).

**For cameras 0.6 to 2.5 m from the wand.** Further away use the 40 cm one: at 3 m the world frame is 1.4 mm off, and
with the cameras in the corners of a 4 × 4 m room this one does not calibrate them (in simulation:
[espion-calib](../../host/espion-calib/README.md#the-10-cm-wand)).

## Printing

PLA, 0.4 mm nozzle, *0.20mm Standard*, no supports. Each file lies on its print face.

| File in `build/` | Copies | Notes |
|---|---|---|
| `wand-frame.3mf` | 1 | Matte black if you have it: the cameras should see only the balls. 133 mm long |
| `wand-handle.3mf` | 1 | On its side, as it comes |
| `wand-ball.3mf` | 5 | Four and one to practise the film on. Any colour |

The balls are 13.6 mm, for a film of 0.2 mm with its glue. Measure yours without its backing; if it differs by more
than 0.05 mm: `./build.sh --param film_t="0.3 mm"` (0 to 0.5 mm).

## Assembly

1. Push a ball and the handle on without glue. If a peg is tight, scrape its edges; don't force it.
2. Cover the four balls with film. The foot, the flat side with the square hole, is one pole. Wrap the uncut
   band round the middle, press the petals towards both poles and trim them at the foot's edge: film under the foot would move the ball.
3. Glue each ball on, pressed down until its foot sits on the shoulder of the stem.
4. Glue the handle on the tang. While it dries, let the wand lie on a flat table: LONG, SHORT and the handle's foot must
   touch it, and the frame must be level.

## Measuring

The calibration takes its scale from this wand: 0.1 mm of error is about 0.1 % on every distance in the room. After the glue has
dried, measure with calipers, to 0.05 mm, three times each:

- the diameter of each ball with its film, round the middle: `diameter` is the mean;
- the outside width over LONG and ORIGIN, over ORIGIN and SHORT, and over ORIGIN and SIDE. Less the diameter, these are
  `long`, `short` and `side`. Over LONG and SHORT, less the diameter, must give `long + short`.

Write them into [`wand-10cm.toml`](wand-10cm.toml).

## Calibrating

```sh
cargo run -p espion-viewer --release -- --wand hardware/wand/wand-10cm.toml
cargo run -p espion-server --release -- calibrate --wand hardware/wand/wand-10cm.toml --out rig.toml
```

- Take everything shiny out of the pictures first.
- Hold it by the handle and wave it through all of every camera's picture, corners too, turning it all the time.
- Then lay it flat on the floor or the table, on its balls and the handle's foot, for 2 s. Turn it so that two cameras see the four
  balls apart: at some angles one ball stands in front of another. The world's origin is under ORIGIN, +x towards
  SHORT, +y towards SIDE.

## Design

- Each ball sits on one stem, and the frame is thinner than the balls and lies in their plane, so the plastic covers no film seen from above
  or below.
- A ball's place is set by its foot on the stem's shoulder, not by the peg's length.
- The foot is a 45° cone under the sphere, so the ball prints without supports. The frame and the handle are straight extrusions.
- The handle's foot is as high as the balls. Without it the handle's weight would tip the wand off SIDE.

`./build.sh` rebuilds the print files, `wand-10cm.step` and `wand-10cm.sc` (all four balls in place) from
`src/wand-10cm.json`. Edge and face picks in it are numbers for the default lengths: check them after changing one.

## Checks

After a change, from `build/wand-10cm.sc` and the print files:

- The balls' centres: LONG (−62.5, 0), ORIGIN (0, 0), SHORT (37.5, 0), SIDE (0, 75), all at z = 0.
- No overlap between any two bodies (`inspect.interference`), no feature warning, every sketch at dof 0, also with `film_t` 0 and
  0.5 mm.
- The handle's foot at z = ±`ball_d`/2, as the balls with their film.
- Print files closed, their lowest face at z = 0, no downward face steeper than 45° except the ceiling of the ball's
  socket (a 4 mm bridge).
