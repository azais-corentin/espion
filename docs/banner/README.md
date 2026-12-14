# README banner

The banner at the top of the repository's README is an animated SVG of espion-cam in a 20 s loop:

1. The board's KiCad layers (every copper layer, the front silkscreen and the outline), laid on the board's plane, with every hole cut out.
2. A ring opens from the lens and the assembled 3D board appears behind it. The reveal follows the 3D surfaces. Below the near edge it follows the projected board plane so the Ethernet jack grows out of the board.
3. The enclosure's halves slide in from outside the banner, the front shell from above and the rear shell from below. At rest the assembled render takes over.
4. Then all of it in reverse.

One fixed orthographic camera sees every state, so the board stays in the same place throughout. With reduced motion the banner shows one still picture: the board half revealed.

| File | What |
|---|---|
| `banner.svg` | The banner (committed). The layers are vector; the renders and depth maps are embedded as AVIF `data:` images, the radius and top-face masks as lossless WebP. The animation is CSS keyframes on masks, transforms and filters. |
| `scene.py` | Blender scene, run headless. Imports the board's GLB (KiCad's model, with copper, mask and silkscreen) and the enclosure assembly's bodies (SolidCraft snapshot), sets materials, lights and the camera, and writes the stills to `build/stills/` with `view.json` (the board plane's projection and the data maps' scales). |
| `compose.py` | Compositor (uv script). Outlines the text (Space Grotesk, SIL OFL 1.1), projects the layers onto the board plane (minified with svgo, `svgo.config.mjs`), and builds `banner.svg`. |
| `build.sh` | The whole pipeline. Intermediates go to `build/` (gitignored). |

## Stills

| Still | Used for |
|---|---|
| `board.png` | The bare 3D board, without floor or enclosure. |
| `case.png` | The board in its enclosure at rest, with a transparent background so the lighting never changes behind the text. |
| `front.png`, `rear.png` | The front keeps the assembled lighting. The open rear shell is lit without the board or front shell above it so its interior stays visible during the slide. |
| `radius.png` | Each pixel's distance from the lens axis, measured on the visible 3D surface. The iris thresholds it (CSS `brightness` and `contrast` on the map inside a mask). |
| `board_depth.png`, `rear_depth.png` | View depth of the board and of the rear shell. While the rear shell slides, an SVG filter compares them per pixel, so the board and the shell each hide the other where it is nearer the camera (see `depth_test` in `compose.py`). |

## Rebuild

After a change to the board or the enclosure, from the dev shell:

1. Export the board with the KiCad toolkit: `kicad_export --outputs glb layers`.
2. Run `docs/banner/build.sh`. It renders the stills with Cycles on the CPU (about 3 minutes) and writes `banner.svg`.

`build.sh` takes the newest export under `hardware/espion-cam/fab/`. It builds the enclosure assembly when `hardware/enclosure/build/` lacks it, so rerun `hardware/enclosure/build.sh` yourself after an enclosure change. Blender, uv, libavif and svgo come from the flake's nixpkgs.

`--preview` renders with EEVEE at half size, in seconds. Use it to tune the camera, lights and framing in `scene.py`; its stills are too rough for the committed banner.

## Checks

- **Registration.** The layers are placed through the board plane's projection from `view.json`, so the copper sits on the 3D board's pads. After changing the camera, compare the layers and `board.png` mid-iris.
- **Reveal.** During the opening (0.5 to 5 s) and closing (16 to 19.5 s), check that the Ethernet jack stays attached to the near edge.
- **Framing.** At rest (11 s), check the clearance above and below the case and the background behind the tagline.
- **Occlusion.** Step through the rear shell's slide (6 to 10 s): the RJ45 shows only through its opening, and the board's edges stay in front of the shell's rim until it closes.
- **GitHub.** The SVG must play inside `<img>`: no scripts, no external references, text as paths, images as `data:` URIs. Check it in Chromium and Firefox, in light and dark, at the README's column width (830 px).
- **Size.** Keep `banner.svg` under 1 MB.
