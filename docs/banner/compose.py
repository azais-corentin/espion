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
import itertools
import json
import math
import re
import subprocess
import tempfile
import xml.etree.ElementTree as ET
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
TAG = {"size": 33, "wght": 550, "x": 59, "y": 273, "fill": "#657482"}

CANVAS = "#001023"  # KiCad's board canvas
# layer: opacity, bottom first, as pcbnew draws them
LAYERS = {"B.Cu": 0.4, "In2.Cu": 0.16, "In1.Cu": 0.16, "F.Cu": 0.85, "F.Silkscreen": 1.0, "Edge.Cuts": 1.0}
COPPER = {"B.Cu", "In2.Cu", "In1.Cu", "F.Cu"}
POUR_SIMPLIFY_MM = 0.05  # Douglas-Peucker tolerance on copper zone pours (~0.28 logical px)
TRACK_SIMPLIFY_MM = 0.02  # sub-pixel tolerance on copper tracks/pads (~0.11 logical px)
GRID = 1.27  # mm, the dots of the canvas
IRIS_WIDTH = 1.0  # mm across the transition, about two to three displayed pixels
GLOW = "#bcf6ff"  # the iris ring
DEPTH_GAIN = 40  # sharpness of the depth test's edge
MAP_AVIF_Q = 85  # monochrome AVIF quality for smooth radius/depth data maps

EASE = "cubic-bezier(.45,0,.55,1)"  # in and out
ARRIVE = "cubic-bezier(.24,.62,.42,1)"  # fast, then slowing down to rest
LEAVE = "cubic-bezier(.5,0,.68,.78)"  # ease away, slowing at the crop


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
        raw = "".join(f'<path id="{gid}" d="{d}"/>' for gid, d in self.paths.items())
        return svgo(raw, 0)


# ---- 2D art ----------------------------------------------------------------------------------------


SVGO_CFG = Path(__file__).with_name("svgo.config.mjs")
DRILLS = r'<g style="fill:#(?:000000|FFFFFF); fill-opacity:1.0000; stroke:none;">\s*((?:<circle[^>]*/>\s*)*)</g>'
STYLE_ATTRS = ("fill", "fill-opacity", "fill-rule", "stroke", "stroke-width", "stroke-linecap", "stroke-linejoin", "stroke-opacity")


def fmt(v: float, prec: int = 2) -> str:
    """Compact SVG number without trailing or leading zeros."""
    s = f"{v:.{prec}f}".rstrip("0").rstrip(".")
    if s.startswith("0."):
        s = s[1:]
    elif s.startswith("-0."):
        s = "-" + s[2:]
    return s or "0"


def svgo(body: str, precision: int) -> str:
    """Minify an SVG fragment with svgo at `precision` decimal places."""
    res = subprocess.run(
        ["svgo", "--config", str(SVGO_CFG), "-p", str(precision), "-q", "-i", "-", "-o", "-"],
        input=f'<svg xmlns="http://www.w3.org/2000/svg">{body}</svg>',
        text=True,
        capture_output=True,
        check=True,
    ).stdout
    return res[res.index(">") + 1 : res.rindex("</svg>")]


def dp_open(pts: list[tuple[float, float]], eps: float) -> list[tuple[float, float]]:
    """Iterative Douglas-Peucker simplification of an open polyline."""
    if len(pts) <= 2 or eps <= 0:
        return pts
    keep = [False] * len(pts)
    keep[0] = keep[-1] = True
    stack = [(0, len(pts) - 1)]
    eps2 = eps * eps
    while stack:
        a, b = stack.pop()
        if b - a <= 1:
            continue
        x1, y1 = pts[a]
        x2, y2 = pts[b]
        dx, dy = x2 - x1, y2 - y1
        l2 = dx * dx + dy * dy
        best_d2, best_i = -1.0, -1
        for i in range(a + 1, b):
            px, py = pts[i]
            if l2 == 0.0:
                d2 = (px - x1) ** 2 + (py - y1) ** 2
            else:
                t = max(0.0, min(1.0, ((px - x1) * dx + (py - y1) * dy) / l2))
                d2 = (px - (x1 + t * dx)) ** 2 + (py - (y1 + t * dy)) ** 2
            if d2 > best_d2:
                best_d2, best_i = d2, i
        if best_d2 > eps2:
            keep[best_i] = True
            stack.append((a, best_i))
            stack.append((best_i, b))
    return [p for p, k in zip(pts, keep) if k]


def simplify_path(d: str, eps: float) -> str:
    """Simplify absolute M/L/Z polyline subpaths from KiCad plots without collapsing closed loops."""
    if eps <= 0 or any(c in d for c in "AaCcQqHhVv"):
        return d
    out = []
    for sp in re.findall(r"M[^M]*", d):
        closed = sp.rstrip().endswith(("Z", "z"))
        nums = [float(x) for x in re.findall(r"-?\d+(?:\.\d+)?", sp)]
        if len(nums) < 8 or len(nums) % 2 != 0:
            out.append(sp)
            continue
        pts = [(nums[i], nums[i + 1]) for i in range(0, len(nums), 2)]
        if closed:
            if len(pts) > 1 and pts[0] == pts[-1]:
                pts = pts[:-1]
            if len(pts) <= 4:
                out.append(sp)
                continue
            # split at the vertex farthest from pts[0] so small closed shapes never collapse
            x0, y0 = pts[0]
            far = max(range(1, len(pts)), key=lambda i: (pts[i][0] - x0) ** 2 + (pts[i][1] - y0) ** 2)
            spts = dp_open(pts[: far + 1], eps)[:-1] + dp_open(pts[far:] + [pts[0]], eps)[:-1]
            if len(spts) < 3:
                out.append(sp)
                continue
        else:
            spts = dp_open(pts, eps)
            if len(spts) < 2:
                out.append(sp)
                continue
        out.append(f"M{spts[0][0]:.3f} {spts[0][1]:.3f}" + "".join(f"L{x:.3f} {y:.3f}" for x, y in spts[1:]) + ("Z" if closed else ""))
    return "".join(out)


def norm_style(st: dict[str, str]) -> tuple[tuple[str, str], ...]:
    """Canonical presentation attributes of a KiCad SVG element."""
    norm: dict[str, str] = {}
    fill = st.get("fill", "#000000")
    if fill != "#000000":
        norm["fill"] = fill
    if st.get("fill-opacity", "1") not in ("1", "1.0", "1.0000"):
        norm["fill-opacity"] = st["fill-opacity"]
    if st.get("fill-rule", "nonzero") != "nonzero" and fill != "none":
        norm["fill-rule"] = st["fill-rule"]
    if st.get("stroke", "none") != "none":
        norm["stroke"] = st["stroke"]
        if "stroke-width" in st:
            norm["stroke-width"] = fmt(float(st["stroke-width"]), 4)
        if st.get("stroke-linecap", "butt") != "butt":
            norm["stroke-linecap"] = st["stroke-linecap"]
        if st.get("stroke-linejoin", "miter") != "miter":
            norm["stroke-linejoin"] = st["stroke-linejoin"]
        if st.get("stroke-opacity", "1") not in ("1", "1.0", "1.0000"):
            norm["stroke-opacity"] = st["stroke-opacity"]
    return tuple(sorted(norm.items()))


def parse_layer(path: Path, eps_pour: float, eps_other: float):
    """Parse a raw KiCad layer plot (absolute M paths, no drill marks) into style-grouped paths,
    filled circles and stroked circles."""
    s = path.read_text()
    s = s[s.index(">", s.index('<g id="layer"')) + 1 : s.rindex("</g>")]
    s = re.sub(r"<title>.*?</title>|<desc>.*?</desc>|<text\b.*?</text>", "", s, flags=re.DOTALL)
    s = re.sub(DRILLS, "", s)
    root = ET.fromstring(f'<svg xmlns="http://www.w3.org/2000/svg">{s}</svg>')
    paths_by_style: dict[tuple[tuple[str, str], ...], list[str]] = {}
    filled_circles: list[tuple[str, str, str, str]] = []
    stroked_circles: list[tuple[str, str, str, tuple[tuple[str, str], ...]]] = []

    def walk(el: ET.Element, inh: dict[str, str]) -> None:
        st = dict(inh)
        if "style" in el.attrib:
            for part in el.attrib["style"].split(";"):
                if ":" in part:
                    k, v = part.split(":", 1)
                    st[k.strip()] = v.strip()
        for k in STYLE_ATTRS:
            if k in el.attrib:
                st[k] = el.attrib[k]
        tag = el.tag.split("}")[-1]
        if tag == "path":
            d = el.attrib["d"].strip()
            key = norm_style(st)
            eps = eps_pour if dict(key).get("fill-rule") == "evenodd" else eps_other
            if eps > 0:
                d = simplify_path(d, eps)
            paths_by_style.setdefault(key, []).append(d)
        elif tag == "circle":
            fill, stroke = st.get("fill", "#000000"), st.get("stroke", "none")
            c0, c1, r = fmt(float(el.attrib["cx"]), 2), fmt(float(el.attrib["cy"]), 2), fmt(float(el.attrib["r"]), 2)
            if fill != "none" and stroke == "none":
                filled_circles.append((c0, c1, r, fill))
            else:
                stroked_circles.append((c0, c1, r, norm_style(st)))
        for child in el:
            walk(child, st)

    walk(root, {})
    return paths_by_style, filled_circles, stroked_circles


def dots_paths(circles: list[tuple[str, str, str]] | set[tuple[str, str, str]], prec: int = 2) -> str:
    """Filled circles grouped by radius as zero-length round-capped strokes (`M x y h0`)."""
    by_r: dict[str, list[tuple[str, str]]] = {}
    for cx, cy, r in sorted(circles):
        by_r.setdefault(r, []).append((cx, cy))
    out = []
    for r, pts in sorted(by_r.items()):
        w = fmt(float(r) * 2, prec + 1)
        d = "".join(f"M{fmt(float(cx), prec)} {fmt(float(cy), prec)}h0" for cx, cy in pts)
        out.append(f'<path stroke-width="{w}" d="{d}"/>')
    return "".join(out)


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
        self.lens = (x, y)
        outline = f"{outline_path(edge)} M{x - r} {y}A{r} {r} 0 1 0 {x + r} {y}A{r} {r} 0 1 0 {x - r} {y}Z"
        canvas = f'<path d="{outline}" fill-rule="evenodd" fill="{CANVAS}" fill-opacity="0.94"/><path d="{outline}" fill-rule="evenodd" fill="url(#dots)"/>'

        parsed = {
            layer: parse_layer(
                files[layer],
                POUR_SIMPLIFY_MM if layer in COPPER else 0.0,
                TRACK_SIMPLIFY_MM if layer in COPPER else 0.0,
            )
            for layer in LAYERS
        }
        # through-hole via/pad circles shared across all copper layers: stored once as #vias
        common_vias = set.intersection(*({(c0, c1, cr) for c0, c1, cr, _ in parsed[layer][1]} for layer in COPPER))
        vias_def = f'<g id="vias" fill="none" stroke-linecap="round">{dots_paths(common_vias, 2)}</g>'

        layers = []
        for layer, opacity in LAYERS.items():
            paths_by_style, fcs, scs = parsed[layer]
            pre_pour, pre_other = [], []
            for key, ds in paths_by_style.items():
                attrs = " ".join(f'{k}="{v}"' for k, v in key)
                if dict(key).get("fill-rule") == "evenodd":
                    # keep evenodd polygons separate so overlapping fills never cancel each other
                    inner = "".join(f'<path d="{d}"/>' for d in ds)
                    pre_pour.append(f"<g {attrs}>{inner}</g>" if len(ds) > 1 else f'<path {attrs} d="{ds[0]}"/>')
                else:
                    # raw KiCad paths all start with absolute M, so merging before svgo is exact
                    pre_other.append(f'<path {attrs} d="{"".join(ds)}"/>')
            if scs:
                by_st: dict[tuple[tuple[str, str], ...], list[tuple[str, str, str]]] = {}
                for c0, c1, cr, st_key in scs:
                    by_st.setdefault(st_key, []).append((c0, c1, cr))
                for st_key, pts in sorted(by_st.items()):
                    attrs = " ".join(f'{k}="{v}"' for k, v in st_key)
                    inner = "".join(f'<circle cx="{c0}" cy="{c1}" r="{cr}"/>' for c0, c1, cr in pts)
                    pre_other.append(f"<g {attrs}>{inner}</g>" if len(pts) > 1 else f'<circle {attrs} cx="{pts[0][0]}" cy="{pts[0][1]}" r="{pts[0][2]}"/>')
            # copper pours at 0.1 mm precision; tracks, pads, silkscreen and outline exact at 0.01 mm
            pour_prec = 1 if layer in COPPER else 2
            body = (svgo("".join(pre_pour), pour_prec) if pre_pour else "") + (svgo("".join(pre_other), 2) if pre_other else "")
            extra = []
            if layer in COPPER:
                fill = next(f for _, _, _, f in fcs).lower()
                extra.append(f'<use href="#vias" stroke="{fill}"/>')
                rem = [(c0, c1, cr, f) for c0, c1, cr, f in fcs if (c0, c1, cr) not in common_vias]
            else:
                rem = fcs
            if rem:
                by_rf: dict[tuple[str, str], list[tuple[str, str]]] = {}
                for c0, c1, cr, f in rem:
                    by_rf.setdefault((cr, f.lower()), []).append((c0, c1))
                for (cr, f), pts in sorted(by_rf.items()):
                    d = "".join(f"M{c0} {c1}h0" for c0, c1 in pts)
                    extra.append(f'<path fill="none" stroke="{f}" stroke-linecap="round" stroke-width="{fmt(float(cr) * 2, 3)}" d="{d}"/>')
            inner = body + "".join(extra)
            layers.append(f'<g opacity="{opacity}">{inner}</g>' if opacity != 1.0 else f"<g>{inner}</g>")

        # every hole (vias, pads, mounting holes: the copper plot's drill marks) and the lens cutout
        drills = "".join(re.findall(DRILLS, files["F.Cu"].read_text()))
        holes = [(a, b, c) for a, b, c in re.findall(r'<circle cx="([\d.]+)" cy="([\d.]+)" r="([\d.]+)"', drills)]
        self.defs = (
            f'<pattern id="dots" patternUnits="userSpaceOnUse" x="{cx}" y="{cy}" width="{GRID}" height="{GRID}">'
            f'<circle cx="{GRID / 2}" cy="{GRID / 2}" r="0.09" fill="#8c95a8" fill-opacity="0.5"/></pattern>'
            f"{vias_def}"
            f'<mask id="holes" maskUnits="userSpaceOnUse" x="{cx - 100}" y="{cy - 100}" width="200" height="200">'
            f'<rect x="{cx - 100}" y="{cy - 100}" width="200" height="200" fill="#fff"/>'
            f'<g fill="none" stroke="#000" stroke-linecap="round">{dots_paths(holes, 2)}</g></mask>'
            f'<g id="art" transform="{self.matrix}"><g mask="url(#holes)">{canvas}{"".join(layers)}</g></g>'
        )


# ---- SVG -------------------------------------------------------------------------------------------

def anim(cls: str, loop: float, stops: list[tuple], default_ease: str = EASE) -> str:
    """A looping CSS animation of class `cls` through `stops`: (seconds, declarations[, easing to the next stop])."""
    body = []
    for t, decl, *ease in stops:
        e = ease[0] if ease else default_ease
        ef = f";animation-timing-function:{e}" if e != default_ease else ""
        body.append(f"{fmt(100 * t / loop, 2)}%{{{decl}{ef}}}")
    return f"@keyframes {cls}{{{''.join(body)}}}.{cls}{{animation:{cls} {loop:g}s {default_ease} infinite}}"


def at(x: float, y: float) -> str:
    return f"transform:translate({fmt(x, 2)}px,{fmt(y, 2)}px)"


def data_map(png: Path) -> np.ndarray:
    """A 16-bit data still of scene.py as 0..1 values."""
    return np.asarray(Image.open(png), dtype=np.float32) / 65535


def to_u8(v: np.ndarray) -> np.ndarray:
    return (np.clip(v, 0, 1) * 255 + 0.5).astype(np.uint8)


def gray_avif_uri(v: np.ndarray, q: int = MAP_AVIF_Q) -> str:
    """0..1 values as a monochrome AVIF (`--yuv 400`) data URI."""
    with tempfile.TemporaryDirectory() as tmp:
        src, out = Path(tmp) / "in.png", Path(tmp) / "out.avif"
        Image.fromarray(to_u8(v), "L").save(src)
        subprocess.run(["avifenc", "--yuv", "400", "-q", str(q), "-s", "0", "-j", "all", str(src), str(out)], check=True, capture_output=True)
        return f"data:image/avif;base64,{base64.b64encode(out.read_bytes()).decode()}"


def webp_ll_uri(v: np.ndarray) -> str:
    """0..1 values as a lossless WebP data URI."""
    buf = io.BytesIO()
    Image.fromarray(to_u8(v), "L").convert("RGB").save(buf, "WEBP", lossless=True, quality=100, method=6)
    return f"data:image/webp;base64,{base64.b64encode(buf.getvalue()).decode()}"


def bbox_of(mask: np.ndarray, pad: int = 2) -> tuple[int, int, int, int]:
    """(x0, y0, x1, y1) bounding box of truthy pixels in `mask`, padded and clamped."""
    ys, xs = np.where(mask)
    h, w = mask.shape
    return max(0, int(xs.min()) - pad), max(0, int(ys.min()) - pad), min(w, int(xs.max()) + 1 + pad), min(h, int(ys.max()) + 1 + pad)


def clean_alpha(png: Path, strip_border_noise: bool) -> tuple[np.ndarray, tuple[int, int, int, int]]:
    """Alpha channel and (x0, y0, x1, y1) crop box. For floorless renders (`front`, `rear`), trims
    Cycles denoiser border noise (`alpha <= 20`) so they crop cleanly to the geometry."""
    a = np.asarray(Image.open(png).getchannel("A"))
    if strip_border_noise:
        x0, y0, x1, y1 = bbox_of(a > 20, pad=4)
        clean = np.zeros_like(a)
        clean[y0:y1, x0:x1] = a[y0:y1, x0:x1]
        return clean, (x0, y0, x1, y1)
    return a, bbox_of(a > 0, pad=0)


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
        self.alphas = {}  # render: cleaned alpha at render resolution
        for r in ("board", "front", "rear", "case", "board_shaded", "rear_shaded"):
            self.avif_image(r)
        self.css = ""

    def avif_image(self, name: str) -> None:
        """A render as an <image> for <defs>, AVIF (with alpha) cropped to its non-transparent box."""
        png = self.stills / f"{name}.png"
        im = Image.open(png)
        alpha, (x0, y0, x1, y1) = clean_alpha(png, strip_border_noise=name.startswith(("front", "rear")))
        self.alphas[name] = alpha
        crop, out = png.with_suffix(".crop.png"), png.with_suffix(".avif")
        im.crop((x0, y0, x1, y1)).save(crop)
        subprocess.run(["avifenc", "-q", "62", "--qalpha", "90", "-s", "0", "-j", "all", str(crop), str(out)], check=True, capture_output=True)
        k = self.view["render_scale"]
        box = self.boxes[name] = (x0 / k, y0 / k, x1 / k, y1 / k)
        data = base64.b64encode(out.read_bytes()).decode()
        self.defs.append(f'<image id="{name}" x="{box[0]}" y="{box[1]}" width="{box[2] - box[0]}" height="{box[3] - box[1]}" href="data:image/avif;base64,{data}"/>')

    def mask(self, mid: str, content: str, box: tuple[float, float, float, float] | None = None) -> None:
        x, y, w, h = box if box else (0, 0, self.W, self.H)
        self.defs.append(f'<mask id="{mid}" maskUnits="userSpaceOnUse" x="{x}" y="{y}" width="{w}" height="{h}">{content}</mask>')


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
    v, W, k_s = s.view, s.W, s.view["render_scale"]

    def depth_of(g: str) -> tuple[np.ndarray, np.ndarray]:
        # `g`'s depth per render pixel, far (1) where it is not. Its outline's pixels take their
        # covered neighbours' depth: the depth pass blends the background into them, which reads
        # as near and would put that outline in front of everything
        alpha = s.alphas[g]
        known = alpha == 255
        d = np.where(known, data_map(s.stills / f"{g}_depth.png"), 0)
        for _ in range(3):
            n = box3(known.astype(np.float32))
            grow = ~known & (n > 0)
            d = np.where(grow, box3(d) / np.maximum(n, 1), d)
            known |= grow
        valid = known & (alpha > 0)
        return np.where(valid, d, 1.0), valid

    board_d, board_valid = depth_of("board")
    rear_d, rear_valid = depth_of("rear")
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

    # Flatten empty background outside each object and crop to its bbox: outside the board `#board`
    # is transparent anyway (dilate 8 px so AVIF never rings across the board edge); outside the
    # rear shell `rear = 1.0` keeps `board + rear > 1` (white, board in front) everywhere.
    b_dil_v = board_valid.copy()
    b_dil = np.where(board_valid, board, 0.0)
    for _ in range(8):
        nb = box3(b_dil_v.astype(np.float32))
        grow = ~b_dil_v & (nb > 0)
        b_dil = np.where(grow, box3(b_dil) / np.maximum(nb, 1), b_dil)
        b_dil_v |= grow
    bx0, by0, bx1, by1 = bbox_of(board_valid, pad=4)
    rx0, ry0, rx1, ry1 = bbox_of(rear_valid, pad=4)
    fx, fy, fw, fh = bx0 / k_s, by0 / k_s, (bx1 - bx0) / k_s, (by1 - by0) / k_s
    rx, ry, rw_l, rh_l = rx0 / k_s, ry0 / k_s, (rx1 - rx0) / k_s, (ry1 - ry0) / k_s
    rear_flat = np.where(rear_valid, rear, 1.0)

    g = DEPTH_GAIN
    s.defs.append(
        f'<filter id="ztest" filterUnits="userSpaceOnUse" primitiveUnits="userSpaceOnUse" x="{fx}" y="{fy}" width="{fw}" height="{fh}" color-interpolation-filters="sRGB">'
        f'<feImage href="{gray_avif_uri(b_dil[by0:by1, bx0:bx1])}" x="{fx}" y="{fy}" width="{fw}" height="{fh}" preserveAspectRatio="none" result="b"/>'
        f'<feComposite in="SourceGraphic" in2="b" operator="arithmetic" k1="0" k2="{g}" k3="{g}" k4="{0.5 - g}"/></filter>'
    )
    s.mask(
        "infront",
        f'<g filter="url(#ztest)"><rect x="{fx}" y="{fy}" width="{fw}" height="{fh}" fill="#fff"/>'
        f'<g class="{cls}" style="{at(*rest_to_start)}"><image x="{rx}" y="{ry}" width="{rw_l}" height="{rh_l}" href="{gray_avif_uri(rear_flat[ry0:ry1, rx0:rx1])}"/></g></g>',
        (fx, fy, fw, fh),
    )


def plane_radius(s: Svg, shape: tuple[int, int]) -> np.ndarray:
    """Distance (mm) from the lens axis on the board's top plane, for every pixel of `shape`."""
    h, w = shape
    k = w / s.W
    ys, xs = np.mgrid[0:h, 0:w].astype(np.float32)
    a, b, c, d, e, f = s.view["kicad_to_px"]
    u, t = (xs + 0.5) / k - e, (ys + 0.5) / k - f
    det = a * d - b * c
    x, y = (d * u - c * t) / det, (a * t - b * u) / det
    return np.hypot(x - s.art.lens[0], y - s.art.lens[1])


def iris_assemble(s: Svg) -> str:
    """The iris reveals the 3D board from the lens out, following the surfaces above the PCB
    and the projected board plane below its near edge. Then the enclosure's halves slide in from
    outside the banner, the front shell from above and the rear shell from below, and its
    assembled render takes over at rest; then all of it in reverse."""
    loop = 14.0
    rmax = s.view["radius_max_m"] * 1000
    opening, closing = (0.5, 2.8), (12.2, 13.7)

    # Render-resolution radius map with anti-aliased board edges filled from interior neighbours
    # (so the sky never bleeds a small radius into silhouettes) and empty pixels set to the board
    # plane's own radius (so holes clear cleanly as the iris crosses them). Mapped tightly to the
    # board's radius span and stored losslessly to keep the highlight smooth.
    k_s = s.view["render_scale"]
    rad = data_map(s.stills / "radius.png") * rmax
    alpha = s.alphas["board"]
    known = alpha == 255
    d = np.where(known, rad, 0.0)
    for _ in range(4):
        n = box3(known.astype(np.float32))
        grow = ~known & (n > 0)
        d = np.where(grow, box3(d) / np.maximum(n, 1), d)
        known |= grow
    valid = known & (alpha > 0)
    plane = plane_radius(s, rad.shape)
    # On the near side the underside projects below its footprint. Sweep down
    # from the PCB edge with the plane's radius, or the RJ45 appears in midair.
    # Raised components still use their own (larger) surface radius.
    lx, ly = s.art.lens
    yx, yy, y0 = s.view["kicad_to_px"][1::2]
    lens_row = round((yx * lx + yy * ly + y0) * k_s)
    d[lens_row:] = np.maximum(d[lens_row:], plane[lens_row:])
    r_clean = np.where(valid, d, plane)
    r_lo = math.floor(float(d[valid].min())) - 1.0
    end = math.ceil(float(d[valid].max())) + 2.0  # clear even the furthest edge
    r_hi = end + 6.0
    span = r_hi - r_lo

    def radius(t: float) -> float:
        # how open the iris is, 0..1, eased in and out
        u = max(0, min(1, (t - opening[0]) / (opening[1] - opening[0]), (closing[1] - t) / (closing[1] - closing[0])))
        return r_lo + (end - r_lo) * u * u * (3 - 2 * u)

    def brightness(r: float) -> float:
        re = max(r_lo - 1.0, min(r_hi - 2.0, r))
        return 0.5 / (1 - (re - r_lo) / span)

    def threshold(r: float, outside: bool) -> str:
        # brightness b then contrast C: the map's g = 1 - (r - r_lo)/span turns white where g*b > 1/2
        # Compensate for brightness so the feather stays the same width throughout.
        b = brightness(r)
        return f"filter:brightness({b:.4f}) contrast({span / (b * IRIS_WIDTH):.2f})" + (" invert(1)" if outside else "")

    # Subdivide until linear interpolation of brightness tracks the target radius.
    times = [0.0, *np.linspace(*opening, 11), *np.linspace(*closing, 11), loop]
    for _ in range(8):
        added = []
        for t0, t1 in itertools.pairwise(times):
            r0, r1 = radius(t0), radius(t1)
            if r0 == r1:
                continue
            tm = 0.5 * (t0 + t1)
            r_lin = 0.5 * (r0 + r1)
            b_lin = 0.5 * (brightness(r0) + brightness(r1))
            r_mask = r_lo + span * (1 - 0.5 / b_lin)
            if abs(r_mask - r_lin) > 0.03 or abs(radius(tm) - r_lin) > 0.08:
                added.append(tm)
        if not added:
            break
        times = sorted(set(times + added))

    def masked(cls: str, outside: bool) -> str:
        s.css += anim(cls, loop, [(t, threshold(radius(t), outside)) for t in times], default_ease="linear")
        return f'<use href="#rmap" class="{cls}" style="{threshold(end, outside)}"/>'

    bx0, by0, bx1, by1 = bbox_of(alpha > 0, pad=8)
    rmap = np.clip(1 - (r_clean[by0:by1, bx0:bx1] - r_lo) / span, 0.0, 1.0)
    s.defs.append(
        f'<image id="rmap" x="{bx0 / k_s}" y="{by0 / k_s}" width="{(bx1 - bx0) / k_s}" height="{(by1 - by0) / k_s}" href="{webp_ll_uri(rmap)}"/>'
    )
    s.mask("in", masked("ti", False))
    s.mask("out", masked("to", True))
    # Pick out the middle of the feather on the actual 3D surfaces, including raised parts.
    # Both ends of the transfer curve are black, so the highlight disappears at rest.
    curve = "".join(f'<feFunc{c} type="table" tableValues="0 0.85 1 0.85 0"/>' for c in "RGB")
    s.defs.append(f'<filter id="band" color-interpolation-filters="sRGB"><feComponentTransfer>{curve}</feComponentTransfer></filter>')
    s.mask("edge", '<g filter="url(#band)"><use href="#rmap" class="ti"/></g>')
    s.defs.append('<mask id="silhouette" mask-type="alpha"><use href="#board"/></mask>')
    ring = (
        f'<g mask="url(#silhouette)"><rect class="sweep" width="{s.W}" height="{s.H}" '
        f'fill="{GLOW}" mask="url(#edge)"/></g>'
    )

    # each half starts just outside the banner, moving along the board's vertical
    ux, uy = s.view["up_px_per_mm"]
    n = math.hypot(ux, uy)
    ux, uy = ux / n, uy / n
    d_front = (s.boxes["front"][3] + 8) / -uy
    d_rear = (s.H - s.boxes["rear"][1] + 8) / -uy
    out_f, out_r, z = (ux * d_front, uy * d_front), (-ux * d_rear, -uy * d_rear), (0, 0)
    # the board again over the rear shell, where it is nearer the camera
    depth_test(s, "rr", out_r)
    # Gaps are in mm along the board normal, positive towards the front.
    # Pause with the module and ribbon visible. The tray leads the lid in and follows it out.
    for cls, off, gap, enter, pause, seat, leave in (
        ("rr", out_r, -36, 4.0, 5.05, 7.8, 10.95),
        ("fr", out_f, 50, 4.15, 5.2, 8.0, 10.8),
    ):
        apart = at(ux * gap * n, uy * gap * n)
        s.css += anim(cls, loop, [
            (0, at(*off)), (enter, at(*off), ARRIVE), (pause, apart), (6.6, apart),
            (seat, at(*z)), (leave, at(*z), LEAVE), (12.2, at(*off)), (loop, at(*off)),
        ])

    # Fade in the shadows in each part's own coordinates. Hand off to the still only
    # in the last fraction of a pixel, while the shells are seating.
    def fade(cls, start, full, release, gone):
        stops = ((0, 0), (start, 0), (full, 1), (release, 1), (gone, 0), (loop, 0))
        s.css += anim(cls, loop, [(t, f"opacity:{o}") for t, o in stops])

    fade("trayShadow", 6.85, 7.8, 10.95, 11.6)
    fade("lidShadow", 7.0, 8.0, 10.8, 11.5)
    fade("cs", 7.94, 8.0, 10.8, 10.88)
    # A single soft reflection crosses the filter while the finished camera is still.
    fade("glint", 8.45, 8.95, 9.1, 9.65)
    s.css += anim("shine", loop, [(0, at(-18, 0)), (8.45, at(-18, 0)), (9.65, at(18, 0)), (loop, at(18, 0))])
    s.defs.append(
        '<radialGradient id="reflection"><stop stop-color="white" stop-opacity=".32"/>'
        '<stop offset="1" stop-color="white" stop-opacity="0"/></radialGradient>'
        '<clipPath id="glass"><ellipse rx="17" ry="9"/></clipPath>'
    )
    a, b, c, d, x, y = s.view["kicad_to_px"]
    cx, cy = a * lx + c * ly + x, b * lx + d * ly + y - n * 2
    board = '<use href="#board"/><use class="lidShadow" opacity="0" href="#board_shaded"/>'
    return (
        '<g mask="url(#out)"><use href="#art"/></g>'
        f'<g mask="url(#in)">{board}</g>'
        f'<g class="rr" style="{at(*out_r)}"><use href="#rear"/><use class="trayShadow" opacity="0" href="#rear_shaded"/></g>'
        f'<g mask="url(#in)"><g mask="url(#infront)">{board}</g></g>'
        + ring
        + f'<g class="fr" style="{at(*out_f)}"><use href="#front"/></g>'
        '<g class="cs" opacity="0"><use href="#case"/></g>'
        f'<g class="glint" opacity="0" transform="translate({cx:.2f} {cy:.2f})" clip-path="url(#glass)">'
        '<g class="shine"><ellipse rx="7" ry="16" transform="rotate(30)" fill="url(#reflection)"/></g></g>'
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
    # Shape both runs before svg_defs() collects the glyphs.
    text = glyphs.run(WORDMARK, **WORD) + f'<g class="tag">{glyphs.run(TAGLINE, **TAG)}</g>'
    css = (
        s.css
        + "@media (prefers-color-scheme:dark){.tag>g{fill:#a4b1bf}}"
        + "@media (prefers-reduced-motion:reduce){*{animation:none!important}.sweep{display:none}}"
    )
    a.out.write_text(
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {s.W} {s.H}" width="{s.W}" height="{s.H}" role="img" aria-labelledby="t">'
        f'<title id="t">{TITLE}</title><style>{css}</style><defs>{glyphs.svg_defs()}{"".join(s.defs)}</defs>{body}{text}</svg>\n'
    )
    print(f"{a.out}: {a.out.stat().st_size / 1e3:.0f} kB")


if __name__ == "__main__":
    main()
