# 24 cm calibration wand

A 3D-printed T with four reflective balls: LONG, ORIGIN and SHORT on the bar (150 and 90 mm apart, 240 mm in all) and
SIDE, 135 mm square to the bar at ORIGIN. The frame is one flat print with its handle, so no glued joint sets the
balls' spacing. Licensed under CERN-OHL-P-2.0 (`../LICENSE`).

**For cameras 1 to 4 m from the wand**, best at 2 to 3 m (in simulation:
[espion-calib](../../host/espion-calib/README.md#wand-size)).

## Printing

For a bed of 256 × 256 mm: the frame is 247 × 245.5 mm. PLA, 0.4 mm nozzle, 0.20 mm layers, no supports. Each file lies on
its print face, and all fit on one plate: 1 h 7 min in all on a Bambu Lab P2S (OrcaSlicer, *0.20mm Standard*), 51 min for the
frame alone.

| File in `build/` | Copies | Notes |
|---|---|---|
| `wand-frame.3mf` | 1 | Matte black if you have it: the cameras should see only the balls |
| `wand-ball.3mf` | 5 | Four and one to practise the tape on. Any colour |
| `wand-tape-template.3mf` | 1 | To draw the tape's outline |

The balls are 15.2 mm across two opposite faces, for tape 0.4 mm thick without its backing. For another tape:
`./build.sh --param film_t="0.3 mm"` (0.1 to 0.6 mm); it resizes the template too.

## Covering the balls

A ball has 8 faces, each curved one way only, so stiff tape lies flat on them without creases. Two pieces of tape cover a
ball, 4 faces each. A piece is 25 × 20 mm; a triangle with two sides of 14 cm gives 12.

1. Hold a scrap of the tape in front of a camera with its LEDs on: it must be the brightest thing in the picture.
2. Draw round the template on the tape's backing, 8 times. Cut just inside the line, and the slits to about 1.5 mm from the middle:
   the band left there holds the piece together.
3. Degrease the balls. Stick the band round the ball's widest part, a crease of the band on each edge between two faces,
   then press each petal down: the long ones to the tip, the short ones to the foot (the flat side with the hole).
4. The second piece goes on the other 4 faces. Close the gaps, never overlap: an overlap moves the ball's centre in the picture.
5. Trim the tape at the foot's edge: tape under the foot would move the ball. If a tip lifts, hold it with a
   trace of superglue.

## Assembly

1. Push a ball on without glue. If a peg is tight, scrape its edges; don't force it.
2. Glue each ball on, pressed down until its foot sits on the shoulder of the stem.

## Measuring

The calibration takes its scale from this wand: 0.1 mm of error on the bar is 0.04 % on every distance in the room, 1 mm in
2.5 m. After the glue has dried, measure to 0.05 mm, three times each; 150 mm calipers are enough:

- `diameter`: each ball across two opposite faces, seen from the end of its stem; the mean.
- `long`: the gap between LONG and ORIGIN, plus the diameter.
- `short`: the outside width over ORIGIN and SHORT, less the diameter.
- `side`: 135 × (`long` + `short`) / 240, the printer's scale. The stem of ORIGIN is in the way of a direct measurement.

Write them into [`wand-24cm.toml`](wand-24cm.toml).

## Calibrating

```sh
cargo run -p espion-viewer --release -- --wand hardware/wand/wand-24cm.toml
cargo run -p espion-server --release -- calibrate --wand hardware/wand/wand-24cm.toml --out rig.toml
```

- Take everything shiny out of the pictures first.
- Hold it by the handle, the handle's end away from the cameras: from behind, the stems hide part of the balls and pull their
  centres by up to 1.5 mm.
- Wave it through all of every camera's picture, corners too, turning it all the time.
- Then lay it on the floor or the table for 2 s, **the small foot at the end of the handle down**: it stands on its four balls and
  the foot, the frame's flat side up. The other way up it tips onto the handle by 3°, and the world with it. Turn it so that
  two cameras see the four balls apart. The world's origin is under ORIGIN, +x towards SHORT, +y towards SIDE.
- A shiny floor (parquet) is fine: the balls' mirror images and the cameras' light on the floor are told from the balls. A camera
  that looks along the floor sees ball and mirror image alike and can't help there: two others must see the wand.

## Design

- Four balls: three in a triangle calibrate as accurately, but any three spots can be taken for a triangle. The T is
  recognised in a single picture, and strays are rejected.
- The size costs little time (the frame alone: 40 min for a 100 mm bar, 51 min for this one) and brings accuracy. The bar is as long
  as the bed allows; SIDE is shorter than the bar would like, to leave room for the handle on the same print.
- Spine, arm and handle are 8 mm thick, against sagging; the stems 5.2 mm. The extra is on the side away from the print bed, which
  faces the floor.
- 8 faces are nearly as good as a sphere for the centre of the spot (0.13 mm rms at worst, seen from the side); 6 are not (0.7 mm).
- A ball's place is set by its foot on the stem's shoulder, not by the peg's length. The foot ends a 45° taper, so the ball
  prints without supports.

`./build.sh` rebuilds the print files, `wand-24cm.step` and `wand-24cm.sc` (all four balls in place) from
`src/wand-24cm.json`. Edge and face picks in it are numbers for the default lengths: check them after changing one.

## Checks

After a change, from `build/wand-24cm.sc` and the print files:

- The balls' centres: LONG (−150, 0), ORIGIN (0, 0), SHORT (90, 0), SIDE (0, 135), all at z = 0; each printed ball `ball_d` less
  2 × `film_t` across, in x and z (SIDE: y and z), also with `film_t` 0.1 and 0.6 mm.
- No overlap between any two bodies (`inspect.interference`), no feature warning, every sketch at dof 0.
- The handle's foot at z = −`ball_d`/2, as the balls with their tape.
- Print files closed, their lowest face at z = 0, no downward face steeper than 45° (`inspect.overhang.report`) except
  the ceiling of the ball's socket (a 4 mm bridge). The frame fits the bed.
