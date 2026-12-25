# espion-lens

Measures a camera's lens in about a minute, by hand: hold the camera in front of this computer's screen, move it
slowly, and follow the hints on your phone. The result is the focal lengths, the optical centre and the distortion of
the whole picture, up to its corners. It is **saved and shown only**: the wand calibration doesn't read it. It starts from
the mean of three such measurements (`espion_calib::camera::LENS`).

## Use

```sh
cargo run -p espion-lens --release
```

1. The screen shows a QR code. Scan it: the phone shows one hint at a time, the camera's picture, the progress and the
   lens so far. The phone needs Tailscale, on the same tailnet as the computer. Without a phone, press Space: the hints
   are then in the corner of the screen.
2. Hold a camera 15 to 35 cm from the screen. Every camera on the network is looked at; the one that sees the board is
   measured.
3. Follow the hints, slowly. The part of the picture that hasn't seen enough of the board is veiled.
4. It ends by itself when the result no longer changes. **Finish now** (Enter on the keyboard) ends it early, with a less
   certain result.
5. **Measure another camera** (Space), or **End** (Escape, or Ctrl-C in the terminal).

Set the screen's brightness high and avoid lamps reflected in it. Turn the screen's scaling and the browser's zoom to
anything you like: the board is drawn pixel for pixel. Don't touch the focus between measuring and using a lens.

|Option|What|
|---|---|
|`--cameras ADDRESS`|Only this camera, repeatable, instead of those found|
|`--out FOLDER`|Where results are saved; default `espion/lens` in the user's data directory|
|`--listen ADDRESS`|Where the pages are served; default `127.0.0.1:8767`|
|`--no-browser`|Don't open the board here: open `/screen` in a browser on the screen to use, full screen|
|`--no-tailscale`|No page for the phone|

However the program ends, the camera gets its settings back, and the `tailscale serve` on port 8443 and the browser window
end with it. The page is reachable on the tailnet only, never from the internet.

## The result

One TOML file a measurement: the camera's MAC, the lens at 1280×800 and in the binned 640×400 picture, and the error on
frames left out of the fit. The model is `espion-calib`'s (pinhole, Brown-Conrady, there with four radial terms), with as many
radial terms as the lens needs, three to five: a fourth or fifth is used only if it lowers the error on the frames left out by 2 %. The terms belong
together: dropping the last one of four doesn't give the best three.

It is measured in visible light. At the 850 nm of the tracking the focal length can differ slightly.

## How it works

- **The board** (`board`, `detect`) is a chessboard whose squares carry a code, so a few squares in view tell which part of
  the screen they are: the picture's corners are measured as well as its middle.
- **The frames** (`camera`, `keep`): full resolution at 60 Hz, 1 ms exposure, every other half second brighter if the
  picture's edges are dark. Frames unlike those kept are kept, blurred ones never; one in five is left out of the fit to
  measure the error.
- **The fit** (`solve`): lens, screen shape and one pose per frame together, with outliers weighted down. The screen's
  cover glass bends the light: its thickness is a constant, because fitted it can't be told from the lens.
- **The end** (`progress`): the whole picture covered, tilted to eight sides and straight, turned by 60°, and the lenses
  from either half of the frames within 0.1 px of each other in the median.

## Tests

`cargo test -p espion-lens`. No camera is needed: `sim` draws the board through a known lens, `tests/guided.rs` moves it
as the hints say, and `tests/live.rs` runs the whole program with a simulated camera board on loopback.
