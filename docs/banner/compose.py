# /// script
# requires-python = ">=3.12"
# dependencies = ["fonttools>=4.55", "uharfbuzz>=0.50", "pillow>=11", "numpy>=2"]
# ///
"""README banner compositor: the wordmark, the board's KiCad layers projected on the board's plane
and the renders of `scene.py`, into the animated banner SVG.

  compose.py --build DIR --layers DIR --font FONT --out SVG

DIR holds stills/ from scene.py (with its view.json). Needs svgo and avifenc on PATH.
"""

import argparse
import base64
import io
import json
import math
import re
import subprocess
import tempfile
from pathlib import Path

import numpy as np
import uharfbuzz as hb
from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.ttLib import TTFont
from PIL import Image

# ---- design ----------------------------------------------------------------------------------------

WORDMARK = "espion"
TAGLINE = "Multi-camera IR marker tracking"
TITLE = "espion: multi-camera IR marker tracking. The espion-cam board as KiCad layers, as an assembled 3D board and in its enclosure."
WORD = {"size": 116, "wght": 700, "x": 54, "y": 222, "fill": "#848d97"}
TAG = {"size": 28, "wght": 500, "x": 59, "y": 273, "fill": "#768390"}

CANVAS = "#001023"  # KiCad's board canvas
# layer: opacity, bottom first, as pcbnew draws them
LAYERS = {"B.Cu": 0.4, "In2.Cu": 0.16, "In1.Cu": 0.16, "F.Cu": 0.85, "F.Silkscreen": 1.0, "Edge.Cuts": 1.0}
GRID = 1.27  # mm, the dots of the canvas
IRIS_CONTRAST = 60  # sharpness of the iris edge: the radius map's thresholding (CSS contrast)
GLOW = "#9be7ff"  # the iris ring
DEPTH_GAIN = 40  # sharpness of the depth test's edge

EASE = "cubic-bezier(.45,0,.55,1)"  # in and out
ARRIVE = "cubic-bezier(.16,.84,.44,1)"  # fast, then slowing down to rest
LEAVE = "cubic-bezier(.56,0,.84,.16)"  # slow, then faster away


# ---- text ------------------------------------------------------------------------------------------


class Glyphs:
    """Text outlined with HarfBuzz shaping; every glyph is stored once and placed with <use>."""

    def __init__(self, font: Path):
        self.font = hb.Font(hb.Face(hb.Blob.from_file_path(str(font))))
        self.tt = TTFont(font)
        self.order = self.tt.getGlyphOrder()
        self.paths: dict[str, str] = {}  # glyph id: outline

    def run(self, text: str, size: float, wght: int, x: float, y: float, fill: str) -> str:
        self.font.set_variations({"wght": wght})
        buf = hb.Buffer()
        buf.add_str(text)
        buf.guess_segment_properties()
        hb.shape(self.font, buf, {"kern": True, "liga": True})
        gs = self.tt.getGlyphSet(location={"wght": wght})
        k = size / self.tt["head"].unitsPerEm
        uses, pen_x = [], 0
        for info, pos in zip(buf.glyph_infos, buf.glyph_positions):
            gid = f"g{wght}{info.codepoint}"
            if gid not in self.paths:
                pen = SVGPathPen(gs)
                gs[self.order[info.codepoint]].draw(pen)
                self.paths[gid] = pen.getCommands()
            if self.paths[gid]:
                uses.append(f'<use href="#{gid}" x="{pen_x + pos.x_offset}"/>')
            pen_x += pos.x_advance
        return f'<g fill="{fill}" transform="translate({x} {y}) scale({k:.6f} {-k:.6f})">{"".join(uses)}</g>'

    def svg_defs(self) -> str:
        return "".join(f'<path id="{gid}" d="{d}"/>' for gid, d in self.paths.items())


# ---- 2D art ----------------------------------------------------------------------------------------


DRILLS = r'<g style="fill:#(?:000000|FFFFFF); fill-opacity:1.0000; stroke:none;">\s*((?:<circle[^>]*/>\s*)*)</g>'


def layer_body(path: Path) -> str:
    """A layer plot of kicad_export's `layers`, its body only, without its drill marks (the art's
    `holes` mask cuts the holes), minified by svgo (0.01 mm)."""
    s = path.read_text()
    s = s[s.index(">", s.index('<g id="layer"')) + 1 : s.rindex("</g>")]
    s = re.sub(r"<title>.*?</title>|<desc>.*?</desc>|<text\b.*?</text>", "", s, flags=re.DOTALL)
    s = re.sub(DRILLS, "", s)
    with tempfile.TemporaryDirectory() as tmp:
        src, out = Path(tmp) / "in.svg", Path(tmp) / "out.svg"
        src.write_text(f'<svg xmlns="http://www.w3.org/2000/svg">{s}</svg>')
        subprocess.run(["svgo", "--config", str(Path(__file__).with_name("svgo.config.mjs")), "-q", "-i", str(src), "-o", str(out)], check=True)
        s = out.read_text()
    return s[s.index(">") + 1 : s.rindex("</svg>")]


def outline_path(edge_svg: str) -> str:
    """The board outline from the Edge.Cuts plot (its lines and arcs, each a separate path in any
    order and direction) as one closed path."""
    segs = []
    for d in re.findall(r'<path d="([^"]+)"', edge_svg):
        n = [float(v) for v in re.findall(r"-?[\d.]+", d)]
        if "A" in d:  # M x0 y0 A rx ry rot large sweep x1 y1
            segs.append(((n[0], n[1]), (n[7], n[8]), (n[2], n[3], n[4], int(n[5]), int(n[6]))))
        else:
            segs.append(((n[0], n[1]), (n[2], n[3]), None))

    def same(p, q):
        return abs(p[0] - q[0]) < 1e-3 and abs(p[1] - q[1]) < 1e-3

    start, end, arc = segs.pop(0)
    d = [f"M{start[0]} {start[1]}"]
    while True:
        d.append(f"A{arc[0]} {arc[1]} {arc[2]} {arc[3]} {arc[4]} {end[0]} {end[1]}" if arc else f"L{end[0]} {end[1]}")
        if same(end, start) or not segs:
            break
        i = next(i for i, sg in enumerate(segs) if same(sg[0], end) or same(sg[1], end))
        a, b, arc = segs.pop(i)
        if same(b, end):  # walked backwards: swap the ends, and an arc's sweep
            a, b = b, a
            arc = arc and (*arc[:4], 1 - arc[4])
        end = b
    return "".join(d) + "Z"


class Art:
    """The 2D art: KiCad's canvas with its dots and the layers, in KiCad millimetres, with the board
    plane's affine to banner pixels. `defs` ends with the art itself, flat on the board plane (#art)."""

    def __init__(self, layers_dir: Path, view: dict):
        self.matrix = f'matrix({" ".join(f"{v:.5f}" for v in view["kicad_to_px"])})'
        cx, cy = view["board_centre_kicad_mm"]
        files = {p.stem.split("-", 2)[-1].replace("_", "."): p for p in layers_dir.glob("*.svg")}
        edge = files["Edge.Cuts"].read_text()
        # the lens cutout: the outline's largest circle
        x, y, r = max(((float(a), float(b), float(c)) for a, b, c in re.findall(r'<circle cx="([\d.]+)" cy="([\d.]+)" r="([\d.]+)"', edge)), key=lambda c: c[2])
        self.lens, self.lens_r = (x, y), r
        outline = f"{outline_path(edge)} M{x - r} {y}A{r} {r} 0 1 0 {x + r} {y}A{r} {r} 0 1 0 {x - r} {y}Z"
        canvas = f'<path d="{outline}" fill-rule="evenodd" fill="{CANVAS}" fill-opacity="0.94"/><path d="{outline}" fill-rule="evenodd" fill="url(#dots)"/>'
        layers = "".join(f'<g opacity="{opacity}">{layer_body(files[layer])}</g>' for layer, opacity in LAYERS.items())
        # every hole (vias, pads, mounting holes: the copper plot's drill marks) and the lens cutout
        drills = "".join(re.findall(DRILLS, files["F.Cu"].read_text()))
        drills = re.sub(r'\s*<circle cx="([\d.]+)" cy="([\d.]+)" r="([\d.]+)"\s*/>\s*', r'<circle cx="\1" cy="\2" r="\3"/>', drills)
        self.defs = (
            f'<pattern id="dots" patternUnits="userSpaceOnUse" x="{cx}" y="{cy}" width="{GRID}" height="{GRID}">'
            f'<circle cx="{GRID / 2}" cy="{GRID / 2}" r="0.09" fill="#8c95a8" fill-opacity="0.5"/></pattern>'
            f'<mask id="holes" maskUnits="userSpaceOnUse" x="{cx - 100}" y="{cy - 100}" width="200" height="200">'
            f'<rect x="{cx - 100}" y="{cy - 100}" width="200" height="200" fill="#fff"/><g fill="#000">{drills}</g></mask>'
            f'<g id="art" transform="{self.matrix}"><g mask="url(#holes)">{canvas}{layers}</g></g>'
        )


# ---- SVG -------------------------------------------------------------------------------------------


def anim(cls: str, loop: float, stops: list[tuple]) -> str:
    """A looping CSS animation of class `cls` through `stops`: (seconds, declarations[, easing to the next stop])."""
    body = "".join(f"{100 * t / loop:.3f}%{{{decl};animation-timing-function:{ease[0] if ease else EASE}}}" for t, decl, *ease in stops)
    return f"@keyframes {cls}{{{body}}}.{cls}{{animation:{cls} {loop}s infinite}}"


def at(x: float, y: float) -> str:
    return f"transform:translate({x:.2f}px,{y:.2f}px)"


def data_map(png: Path) -> np.ndarray:
    """A 16-bit data still of scene.py as 0..1 values."""
    return np.asarray(Image.open(png), dtype=np.float32) / 65535


def png_uri(v: np.ndarray) -> str:
    """0..1 values as an 8-bit grey PNG data URI."""
    buf = io.BytesIO()
    Image.fromarray((np.clip(v, 0, 1) * 255 + 0.5).astype(np.uint8), "L").save(buf, "PNG", optimize=True)
    return f"data:image/png;base64,{base64.b64encode(buf.getvalue()).decode()}"


def box3(a: np.ndarray) -> np.ndarray:
    """Sums over each pixel's 3×3 neighbourhood."""
    h, w = a.shape
    p = np.pad(a, 1)
    return sum(p[i : i + h, j : j + w] for i in range(3) for j in range(3))


class Svg:
    """What the animation draws with: the view, the 2D art and the renders (in <defs>), and its CSS."""

    def __init__(self, stills: Path, view: dict, art: Art):
        self.stills, self.view, self.art = stills, view, art
        self.W, self.H = view["width"], view["height"]
        self.defs = [art.defs]
        self.boxes = {}  # render: its box in logical px
        for r in ("board", "front", "rear", "case"):
            self.avif_image(r)
        self.css = ""

    def avif_image(self, name: str) -> None:
        """A render as an <image> for <defs>, AVIF (with alpha) cropped to its non-transparent box."""
        png = self.stills / f"{name}.png"
        im = Image.open(png)
        x0, y0, x1, y1 = im.getchannel("A").getbbox()
        crop, out = png.with_suffix(".crop.png"), png.with_suffix(".avif")
        im.crop((x0, y0, x1, y1)).save(crop)
        subprocess.run(["avifenc", "-q", "62", "--qalpha", "90", "-s", "4", "-j", "all", str(crop), str(out)], check=True, capture_output=True)
        k = self.view["render_scale"]
        box = self.boxes[name] = (x0 / k, y0 / k, x1 / k, y1 / k)
        data = base64.b64encode(out.read_bytes()).decode()
        self.defs.append(f'<image id="{name}" x="{box[0]}" y="{box[1]}" width="{box[2] - box[0]}" height="{box[3] - box[1]}" href="data:image/avif;base64,{data}"/>')

    def logical(self, v: np.ndarray) -> np.ndarray:
        """A render-resolution float map averaged down to the banner's logical size."""
        return np.asarray(Image.fromarray(v, "F").resize((self.W, self.H), Image.Resampling.BOX))

    def mask(self, mid: str, content: str) -> None:
        self.defs.append(f'<mask id="{mid}" maskUnits="userSpaceOnUse" x="0" y="0" width="{self.W}" height="{self.H}">{content}</mask>')


def depth_test(s: Svg, cls: str, rest_to_start: tuple[float, float]) -> None:
    """Mask `infront`: where the board is nearer the camera than the rear shell, as the shell (CSS
    class `cls`, starting at `rest_to_start` from rest) moves along the board's vertical.

    The board's and the shell's depth maps add up in an feComposite: the shell's (the filtered
    graphic) moves with the shell, the board's (an feImage) stays. Each carries a gradient along the
    motion, opposite in sign, so that the sum gains k per pixel the shell has moved away: the depth
    it gains, at k per pixel. The sum crosses 1 where the depths cross.

    The maps keep the renders' resolution, so that the mask's edges follow the renders' own
    antialiased edges on high-density screens: the board is drawn under the shell, then again over
    it where this mask is on."""
    v, W, H = s.view, s.W, s.H

    def depth_of(g: str) -> np.ndarray:
        # `g`'s depth per render pixel, far (1) where it is not. Its outline's pixels take their
        # covered neighbours' depth: the depth pass blends the background into them, which reads
        # as near and would put that outline in front of everything
        alpha = np.asarray(Image.open(s.stills / f"{g}.png").getchannel("A"))
        known = alpha == 255
        d = np.where(known, data_map(s.stills / f"{g}_depth.png"), 0)
        for _ in range(3):
            n = box3(known.astype(np.float32))
            grow = ~known & (n > 0)
            d = np.where(grow, box3(d) / np.maximum(n, 1), d)
            known |= grow
        return np.where(known & (alpha > 0), d, 1.0)

    board_d, rear_d = depth_of("board"), depth_of("rear")
    rh, rw = board_d.shape
    mx, my = rest_to_start
    n = math.hypot(mx, my)
    mx, my = mx / n, my / n  # the way the shell moves away
    # depth (in units of span) per logical pixel the shell moves away
    ux, uy = v["up_px_per_mm"]
    k_l = v["depth_per_m_down"] / (math.hypot(ux, uy) * 1000 * v["depth_m"][1])
    ys, xs = np.mgrid[0:rh, 0:rw].astype(np.float32) + 0.5
    pm = (xs * mx + ys * my) * (W / rw)  # logical pixels along the motion
    pm -= pm.min()
    reach = float(pm.max())
    a = 1 / (1 + k_l * reach)
    k = a * k_l
    board = a * (1 - board_d) + k * pm
    rear = a * rear_d + k * (reach - pm)
    g = DEPTH_GAIN
    s.defs.append(
        f'<filter id="ztest" filterUnits="userSpaceOnUse" primitiveUnits="userSpaceOnUse" x="0" y="0" width="{W}" height="{H}" color-interpolation-filters="sRGB">'
        f'<feImage href="{png_uri(board)}" x="0" y="0" width="{W}" height="{H}" preserveAspectRatio="none" result="b"/>'
        f'<feComposite in="SourceGraphic" in2="b" operator="arithmetic" k1="0" k2="{g}" k3="{g}" k4="{0.5 - g}"/></filter>'
    )
    s.mask("infront", f'<g filter="url(#ztest)"><g class="{cls}" style="{at(*rest_to_start)}"><image width="{W}" height="{H}" href="{png_uri(rear)}"/></g></g>')


def top_face(s: Svg) -> np.ndarray:
    """Where the board's top face is in sight in board.png (logical size, 0..1): its pixels whose
    radius map value is the radius of the board plane's own point."""
    v = s.view
    big = data_map(s.stills / "radius.png") * v["radius_max_m"] * 1000
    alpha = np.asarray(Image.open(s.stills / "board.png").getchannel("A"), dtype=np.float32) / 255
    h, w = big.shape
    k = w / s.W
    ys, xs = np.mgrid[0:h, 0:w].astype(np.float32)
    a, b, c, d, e, f = v["kicad_to_px"]
    u, t = (xs + 0.5) / k - e, (ys + 0.5) / k - f
    det = a * d - b * c
    x, y = (d * u - c * t) / det, (a * t - b * u) / det
    plane = np.hypot(x - s.art.lens[0], y - s.art.lens[1])
    face = (np.abs(big - plane) < 0.35) & (alpha > 0.75) & (plane > s.art.lens_r + 0.3)
    return s.logical(face.astype(np.float32))


def iris_assemble(s: Svg) -> str:
    """The 3D board grows out of the lens through the layers: everything nearer the lens axis than
    a growing radius, measured on the 3D surfaces themselves (scene.py's radius.png), so each part
    appears as the ring reaches its own position. Then the enclosure's halves slide in from
    outside the banner, the front shell from above and the rear shell from below, and its
    assembled render takes over at rest; then all of it in reverse."""
    loop = 17.0
    rmax = s.view["radius_max_m"] * 1000
    closed, end, still = -3.0, 95.0, 24.0  # mm: nothing shown; everything; the reduced-motion picture
    opening, closing = (1.2, 4.7), (14.5, 16.5)

    def radius(t: float) -> float:
        # how open the iris is, 0..1, eased in and out
        u = max(0, min(1, (t - opening[0]) / (opening[1] - opening[0]), (closing[1] - t) / (closing[1] - closing[0])))
        return closed + (end - closed) * u * u * (3 - 2 * u)

    times = sorted({0.0, loop, *opening, *closing, *(opening[0] + i * 0.25 for i in range(15)), *(closing[0] + i * 0.25 for i in range(9))})

    def threshold(r: float, outside: bool) -> str:
        # brightness b then contrast C: the map's g = 1 - r/rmax turns white where g*b > 1/2
        b = 0.5 / (1 - r / rmax)
        return f"filter:brightness({b:.4f}) contrast({IRIS_CONTRAST})" + (" invert(1)" if outside else "")

    def masked(cls: str, outside: bool) -> str:
        s.css += anim(cls, loop, [(t, threshold(radius(t), outside), "linear") for t in times])
        return f'<use href="#rmap" class="{cls}" style="{threshold(still, outside)}"/>'

    # the radius map inverted: bright on the axis, dark at radius_max
    s.defs.append(f'<image id="rmap" width="{s.W}" height="{s.H}" href="{png_uri(1 - s.logical(data_map(s.stills / "radius.png")))}"/>')
    s.mask("in", masked("ti", False))
    s.mask("out", masked("to", True))
    # the ring of light: a circle on the board's top face, drawn only where that face is in sight
    # (not over the parts standing on it, not in the lens cutout, not past the board)
    lx, ly = s.art.lens
    s.css += anim("ir", loop, [(t, f"transform:scale({max(radius(t), 0.01):.3f})", "linear") for t in times])
    s.defs.append(f'<image id="topmask" width="{s.W}" height="{s.H}" href="{png_uri(top_face(s))}"/>')
    s.mask("top", '<use href="#topmask"/>')
    s.defs.append('<filter id="soft" x="-10%" y="-10%" width="120%" height="120%"><feGaussianBlur stdDeviation="2"/></filter>')

    def line(w, o):
        return (
            f'<g transform="{s.art.matrix}"><g transform="translate({lx} {ly})"><g class="ir" transform="scale({still})"><circle r="1" fill="none" stroke="{GLOW}" '
            f'stroke-width="{w}" stroke-opacity="{o}" vector-effect="non-scaling-stroke"/></g></g></g>'
        )

    ring = f'<g mask="url(#top)"><g filter="url(#soft)">{line(5, 0.5)}</g>{line(1.2, 0.9)}</g>'

    # each half starts just outside the banner, moving along the board's vertical
    ux, uy = s.view["up_px_per_mm"]
    n = math.hypot(ux, uy)
    ux, uy = ux / n, uy / n
    d_front = (s.boxes["front"][3] + 8) / -uy
    d_rear = (s.H - s.boxes["rear"][1] + 8) / -uy
    out_f, out_r, z = (ux * d_front, uy * d_front), (-ux * d_rear, -uy * d_rear), (0, 0)
    # the board again over the rear shell, where it is nearer the camera
    depth_test(s, "rr", out_r)
    for cls, off in (("fr", out_f), ("rr", out_r)):
        s.css += anim(cls, loop, [(0, at(*off)), (6, at(*off), ARRIVE), (9, at(*z)), (12.4, at(*z), LEAVE), (14.4, at(*off)), (loop, at(*off))])
    # at rest, the assembled render itself: its enclosure is the halves' pixels, so only what the
    # layers cannot show changes (the funnel's shade on the board, the RJ45 in its opening, the
    # floor's shadow)
    s.css += anim("cs", loop, [(t, f"opacity:{o}") for t, o in ((0, 0), (9, 0), (9.4, 1), (12, 1), (12.4, 0), (loop, 0))])
    # the board, the rear shell over it, then the board again where it is nearer the camera than the
    # shell (the depth test): each hides the other where it is in front
    return (
        '<g mask="url(#out)"><use href="#art"/></g>'
        '<g mask="url(#in)"><use href="#board"/></g>'
        f'<g class="rr" style="{at(*out_r)}"><use href="#rear"/></g>'
        '<g mask="url(#in)"><g mask="url(#infront)"><use href="#board"/></g></g>'
        + ring
        + f'<g class="fr" style="{at(*out_f)}"><use href="#front"/></g>'
        '<g class="cs" opacity="0"><use href="#case"/></g>'
    )


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--build", type=Path, required=True)
    p.add_argument("--layers", type=Path, required=True)
    p.add_argument("--font", type=Path, required=True)
    p.add_argument("--out", type=Path, required=True)
    a = p.parse_args()
    stills = a.build / "stills"
    view = json.loads((stills / "view.json").read_text())
    s = Svg(stills, view, Art(a.layers, view))
    body = iris_assemble(s)
    glyphs = Glyphs(a.font)
    text = glyphs.run(WORDMARK, **WORD) + glyphs.run(TAGLINE, **TAG)  # before svg_defs(): shaping it stores the glyphs
    css = s.css + "@media (prefers-reduced-motion:reduce){*{animation:none!important}}"
    a.out.write_text(
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {s.W} {s.H}" width="{s.W}" height="{s.H}" role="img" aria-labelledby="t">'
        f'<title id="t">{TITLE}</title><style>{css}</style><defs>{glyphs.svg_defs()}{"".join(s.defs)}</defs>{body}{text}</svg>\n'
    )
    print(f"{a.out}: {a.out.stat().st_size / 1e3:.0f} kB")


if __name__ == "__main__":
    main()
