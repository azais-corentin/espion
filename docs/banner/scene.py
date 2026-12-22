"""Blender scene of the README banner: the espion-cam board (KiCad GLB) in its enclosure (SolidCraft
snapshot), seen by one fixed orthographic camera.

Run headless:  blender -b -P scene.py -- --glb BOARD.glb --snapshot ASM.json --layers DIR --out DIR [...]

Writes board.png (board with filter, no floor), case.png (the board in its enclosure),
front.png and rear.png (the enclosure's halves), board_shaded.png and rear_shaded.png
(with closed-case shadows), radius.png (the
board's distance from the lens axis), board_depth.png and rear_depth.png (their view depth), plus
view.json (what compose.py needs to place things on them).

Frame: metres, origin at the board centre on its bottom face, x east, y north, z up (the
enclosure's frame, hardware/enclosure/README.md, scaled to metres).
"""

import argparse
import colorsys
import json
import math
import re
import sys
import time
from pathlib import Path

import bpy
from bpy_extras.object_utils import world_to_camera_view
from mathutils import Vector

# ---- view: tuned by eye on previews; compose.py places the text and 2D art from view.json ----------

WIDTH, HEIGHT = 1280, 400  # logical banner size; rendered at RENDER_SCALE times
RENDER_SCALE = 2
CAM_AZIMUTH = -50.0  # degrees, from +x towards +y, of the direction from the target to the camera
CAM_ELEVATION = 34.0  # degrees above the horizon
PX_PER_MM = 4.65  # logical pixels per millimetre
BOARD_AT = (870.0, 186.5)  # logical pixel of the board centre (top face)
RADIUS_MAX = 0.110  # metres: radius.png's full scale

SHIELDED = ("RJ45_",)  # board models with a metal shield, finished in build()

# Bodies of the enclosure assembly drawn with the board GLB; the rest of the snapshot is the board
# STEP again (the GLB has it with copper, mask and silkscreen) and the optics' view cones.
CASE_BODIES = ("FrontShell", "RearShell", "FilterFront", "FilterBack")
INSIDE_BODIES = (
    "IRFilter_850nm_D8x1", "HeatSetInsert_M3_", "Body", "FFC_stand-in", "TRIG_", "ModulePCB", "MountPlating", "SmallPlating",
    "PadXVS", "PadSTROBE", "PadIL_PWM", "PadGPIO2", "Pad3V3", "PadGND", "Lens", "Latch", "Housing", "Contact", "Silk",
)
# The SVG's assembly drops these in with the front shell; the camera module rises with the rear shell.
FRONT_PIECE = ("FrontShell", "HeatSetInsert_M3_")
# The filter and its holder stay on the PCB. The lens itself stays on the rear camera module.
BOARD_PIECE = ("FilterFront", "FilterBack", "IRFilter_850nm_D8x1")


def args():
    p = argparse.ArgumentParser()
    p.add_argument("--glb", required=True)
    p.add_argument("--snapshot", required=True)
    p.add_argument("--layers", required=True, help="kicad_export's layers/ (the lens cutout comes from Edge.Cuts)")
    p.add_argument("--out", required=True)
    p.add_argument("--engine", choices=["CYCLES", "BLENDER_EEVEE"], default="CYCLES")
    p.add_argument("--samples", type=int, default=128)
    p.add_argument("--percent", type=int, default=100, help="resolution percentage (quick looks)")
    return p.parse_args(sys.argv[sys.argv.index("--") + 1 :])


def matches(name: str, names) -> bool:
    """`name` is one of `names`, or one with a number appended, or starts with one ending in "_"."""
    return any(name == n or (name.startswith(n) and (n.endswith("_") or name[len(n) :].isdigit())) for n in names)


def direction(az_deg: float, el_deg: float) -> Vector:
    """Unit vector at azimuth `az_deg` (from +x towards +y) and elevation `el_deg`."""
    az, el = math.radians(az_deg), math.radians(el_deg)
    return Vector((math.cos(el) * math.cos(az), math.cos(el) * math.sin(az), math.sin(el)))


def add_object(scn, name, data, at: Vector, facing: Vector):
    """A new object at `at`, looking along `facing`."""
    o = bpy.data.objects.new(name, data)
    scn.collection.objects.link(o)
    o.location = at
    o.rotation_euler = facing.to_track_quat("-Z", "Y").to_euler()
    return o


# ---- materials -------------------------------------------------------------------------------------


def principled(name, color, rough=0.5, metal=0.0, coat=0.0):
    m = bpy.data.materials.new(name)
    m.use_nodes = True
    b = m.node_tree.nodes["Principled BSDF"]
    b.inputs["Base Color"].default_value = (*color, 1.0)
    b.inputs["Roughness"].default_value = rough
    b.inputs["Metallic"].default_value = metal
    b.inputs["Coat Weight"].default_value = coat
    b.inputs["Coat Roughness"].default_value = 0.08
    return m


def pla(name, color):
    """Matte printed PLA with 0.2 mm layer lines along z."""
    m = principled(name, color, rough=0.62)
    nt = m.node_tree
    b = nt.nodes["Principled BSDF"]
    b.inputs["Specular IOR Level"].default_value = 0.3
    geo = nt.nodes.new("ShaderNodeNewGeometry")
    sep = nt.nodes.new("ShaderNodeSeparateXYZ")
    nt.links.new(geo.outputs["Position"], sep.inputs[0])
    mul = nt.nodes.new("ShaderNodeMath")
    mul.operation = "MULTIPLY"
    mul.inputs[1].default_value = 2 * math.pi / 0.0002
    nt.links.new(sep.outputs["Z"], mul.inputs[0])
    sin = nt.nodes.new("ShaderNodeMath")
    sin.operation = "SINE"
    nt.links.new(mul.outputs[0], sin.inputs[0])
    bump = nt.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.25
    bump.inputs["Distance"].default_value = 0.00003
    nt.links.new(sin.outputs[0], bump.inputs["Height"])
    nt.links.new(bump.outputs["Normal"], b.inputs["Normal"])
    return m


def bsdf(m):
    """The material's Principled BSDF, if it has one."""
    return next((n for n in m.node_tree.nodes if n.type == "BSDF_PRINCIPLED"), None) if m else None


def light_grey(m) -> bool:
    b = bsdf(m)
    if b is None:
        return False
    _, s, v = colorsys.rgb_to_hsv(*b.inputs["Base Color"].default_value[:3])
    return s < 0.12 and v > 0.45


def dark(m) -> bool:
    b = bsdf(m)
    return b is not None and max(b.inputs["Base Color"].default_value[:3]) < 0.1


def tune_component(m):
    """KiCad's model colours with plausible finishes: light greys are metal, the rest plastic."""
    b = bsdf(m)
    if b is None:
        return
    h, s, v = colorsys.rgb_to_hsv(*b.inputs["Base Color"].default_value[:3])
    if light_grey(m):
        metal, rough = 1.0, 0.28
    elif 0.08 < h < 0.17 and s > 0.5 and v > 0.5:  # gold pins and pads
        metal, rough = 1.0, 0.22
    else:
        metal, rough = 0.0, 0.42
    b.inputs["Metallic"].default_value = metal
    b.inputs["Roughness"].default_value = rough


# ---- geometry --------------------------------------------------------------------------------------


def import_board(path):
    before = set(bpy.data.objects)
    bpy.ops.import_scene.gltf(filepath=path)
    objs = [o for o in bpy.data.objects if o not in before]
    meshes = [o for o in objs if o.type == "MESH"]
    pcb = next(o for o in meshes if o.data.name.startswith("espion-cam_PCB"))
    lo, hi = bbox([pcb])
    centre = Vector(((lo.x + hi.x) / 2, (lo.y + hi.y) / 2, lo.z))
    for o in objs:
        if o.parent is None:
            o.location -= centre
    bpy.context.view_layer.update()
    # KiCad page millimetres of the board centre: KiCad's y points down, the GLB's y up
    return meshes, (centre.x * 1000, -centre.y * 1000), (hi.z - lo.z)


def import_snapshot(path, names):
    data = json.loads(Path(path).read_text())
    assert data["unit"] == "mm", data["unit"]
    objs = []
    for body in data["bodies"]:
        name = body["name"]
        if not matches(name, names):
            continue
        pos = body["positions"]
        verts, faces = [], []
        for f in body["faces"]:  # each CAD face its own vertices: smooth inside, sharp at its edges
            local = {}
            for tri in f["triangles"]:
                idx = []
                for i in tri:
                    if i not in local:
                        local[i] = len(verts)
                        verts.append(tuple(c / 1000 for c in pos[i]))
                    idx.append(local[i])
                faces.append(idx)
        me = bpy.data.meshes.new(name)
        me.from_pydata(verts, [], faces)
        me.shade_smooth()
        o = bpy.data.objects.new(name, me)
        bpy.context.scene.collection.objects.link(o)
        objs.append(o)
    return objs


def bbox(objs):
    lo = Vector((math.inf,) * 3)
    hi = Vector((-math.inf,) * 3)
    for o in objs:
        for c in o.bound_box:
            w = o.matrix_world @ Vector(c)
            lo = Vector(map(min, lo, w))
            hi = Vector(map(max, hi, w))
    return lo, hi


# ---- scene -----------------------------------------------------------------------------------------


def build(a):
    bpy.ops.wm.read_factory_settings(use_empty=True)
    scn = bpy.context.scene
    board, board_centre_mm, board_top = import_board(a.glb)
    snap = import_snapshot(a.snapshot, CASE_BODIES + INSIDE_BODIES)

    # board: KiCad's colours, with real finishes for the PCB itself
    mask = principled("SolderMask", (0.010, 0.085, 0.035), rough=0.32, coat=0.3)
    silk = principled("Silkscreen", (0.86, 0.86, 0.82), rough=0.55)
    enig = principled("ENIG", (0.93, 0.72, 0.38), rough=0.2, metal=1.0)
    copper = principled("CopperUnderMask", (0.05, 0.16, 0.06), rough=0.3, coat=0.6)
    fr4 = principled("FR4", (0.36, 0.33, 0.20), rough=0.7)
    by_part = {"_soldermask": mask, "_silkscreen": silk, "_pad": enig, "_via": enig, "_copper": copper, "_PCB": fr4}
    tuned = set()
    for o in board:
        part = next((k for k in by_part if o.data.name.startswith("espion-cam" + k)), None)
        if part:
            o.data.materials.clear()
            o.data.materials.append(by_part[part])
            continue
        for s in o.material_slots:
            if s.material and s.material not in tuned:
                tune_component(s.material)
                tuned.add(s.material)
    # the RJ45's shield: KiCad's model has it polished (its faces would mirror the empty dark
    # surroundings and read black) and its front face black; satin silver, front face included,
    # black inside the mouth only
    satin = principled("SatinSilver", (0.62, 0.62, 0.60), rough=0.4, metal=0.7)
    for o in board:
        if not o.data.name.startswith(SHIELDED):
            continue
        grey = {i for i, sl in enumerate(o.material_slots) if light_grey(sl.material)}
        black = {i for i, sl in enumerate(o.material_slots) if dark(sl.material)}
        o.data.materials.append(satin)
        k = len(o.data.materials) - 1
        mw, rot = o.matrix_world, o.matrix_world.to_3x3()
        front = max((mw @ v.co).x for v in o.data.vertices) - 0.0001  # the shield's front plane (+x)
        for f in o.data.polygons:
            if f.material_index in grey or (f.material_index in black and (rot @ f.normal).normalized().x > 0.9 and (mw @ f.center).x > front):
                f.material_index = k

    # the enclosure and what it holds
    case = [o for o in snap if o.name in CASE_BODIES]
    pla_black = pla("PLA", (0.010, 0.010, 0.011))
    for o in case:
        o.data.materials.append(pla_black)
    metal = principled("Steel", (0.05, 0.05, 0.055), rough=0.35, metal=1.0)
    brass = principled("Brass", (0.80, 0.62, 0.30), rough=0.3, metal=1.0)
    glass = principled("Filter", (0.06, 0.0, 0.01), rough=0.04, coat=1.0)
    kapton = principled("Kapton", (0.75, 0.42, 0.08), rough=0.35)
    module = principled("ModulePCB", (0.02, 0.09, 0.04), rough=0.35, coat=0.5)
    plastic = principled("Plastic", (0.03, 0.03, 0.03), rough=0.5)
    for o in snap:
        if o in case:
            continue
        n = o.name
        m = (
            brass if n.startswith("HeatSet")
            else metal if n.startswith("Body")
            else glass if n.startswith("IRFilter")
            else kapton if n.startswith(("FFC", "TRIG"))
            else module if n == "ModulePCB"
            else enig if n.startswith(("Pad", "Mount", "Small", "Contact"))
            else silk if n == "Silk"
            else plastic
        )
        o.data.materials.append(m)

    # camera: orthographic, the board centre at BOARD_AT
    d = direction(CAM_AZIMUTH, CAM_ELEVATION)
    cam = add_object(scn, "Camera", bpy.data.cameras.new("Camera"), Vector((0, 0, board_top)) + d * 0.5, -d)
    scn.camera = cam
    cam.data.type = "ORTHO"
    cam.data.ortho_scale = WIDTH / PX_PER_MM / 1000
    cam.data.clip_start, cam.data.clip_end = 0.01, 2.0
    cam.data.shift_x = (WIDTH / 2 - BOARD_AT[0]) / WIDTH
    cam.data.shift_y = (BOARD_AT[1] - HEIGHT / 2) / WIDTH
    scn.render.resolution_x = WIDTH * RENDER_SCALE
    scn.render.resolution_y = HEIGHT * RENDER_SCALE
    scn.render.resolution_percentage = a.percent
    scn.render.film_transparent = True
    scn.render.image_settings.file_format = "PNG"
    scn.render.image_settings.color_mode = "RGBA"
    scn.view_settings.view_transform = "AgX"
    scn.view_settings.look = "AgX - Medium High Contrast"

    # light: a soft key from the front left, a fill, and a rim from behind that draws the black case
    world = bpy.data.worlds.new("World")
    world.use_nodes = True
    world.node_tree.nodes["Background"].inputs["Color"].default_value = (0.045, 0.047, 0.052, 1)
    scn.world = world
    for name, energy, size, az, el, color in (
        ("Key", 5, 0.35, CAM_AZIMUTH - 55, 58, (1, 1, 1)),
        ("Fill", 1.5, 0.5, CAM_AZIMUTH + 70, 30, (0.9, 0.95, 1.0)),
        ("Rim", 6, 0.25, CAM_AZIMUTH + 125, 14, (0.85, 0.92, 1.0)),
        ("Top", 0.8, 0.6, 0, 90, (1, 1, 1)),
    ):
        li = bpy.data.lights.new(name, "AREA")
        li.energy, li.size, li.color = energy, size, color
        v = direction(az, el)
        add_object(scn, name, li, v * 0.35, -v)

    # Background for the radius data pass only. Keep the beauty renders transparent.
    bpy.ops.mesh.primitive_plane_add(size=1.0, location=(0, 0, bbox(case)[0].z))
    floor = bpy.context.object

    scn.render.engine = a.engine
    if a.engine == "CYCLES":
        scn.cycles.device = "CPU"
        scn.cycles.samples = a.samples
        scn.cycles.use_denoising = True
        scn.cycles.denoiser = "OPENIMAGEDENOISE"
    else:
        scn.eevee.taa_render_samples = a.samples
        scn.eevee.use_raytracing = True
    front = [o for o in snap if matches(o.name, FRONT_PIECE)]
    optics = [o for o in snap if matches(o.name, BOARD_PIECE)]
    groups = {"board": board + optics, "front": front, "rear": [o for o in snap if o not in front + optics], "floor": [floor]}
    return scn, cam, board_centre_mm, board_top, groups


def lens_centre(layers: str, centre_mm) -> Vector:
    """The lens axis in the scene (x, y): the largest circle of the board outline (KiCad mm)."""
    edge = next(Path(layers).glob("*-Edge_Cuts.svg")).read_text()
    x, y, _ = max(((float(a), float(b), float(r)) for a, b, r in re.findall(r'<circle cx="([\d.]+)" cy="([\d.]+)" r="([\d.]+)"', edge)), key=lambda c: c[2])
    return Vector(((x - centre_mm[0]) / 1000, -(y - centre_mm[1]) / 1000, 0))


def render(scn, path: Path) -> None:
    scn.render.filepath = str(path)
    t = time.time()
    bpy.ops.render.render(write_still=True)
    print(f"rendered {path.name} in {time.time() - t:.1f} s", flush=True)


def data_passes(scn, out: Path, groups: dict, passes) -> None:
    """Data renders, raw (no view transform), 16-bit grey: per pixel, a quantity of the visible
    surface mapped from lo..lo + span to 0..1. Each pass is (name, the groups shown, the quantity's
    socket in a material's node tree (a function of it), (lo, span)). These renders come last, so
    the settings they need stay."""
    scn.view_settings.view_transform, scn.view_settings.look = "Raw", "None"
    scn.render.film_transparent = False
    scn.cycles.samples, scn.cycles.use_denoising = 16, False
    scn.render.image_settings.color_mode, scn.render.image_settings.color_depth = "BW", "16"
    for name, shown, quantity, (lo, span) in passes:
        m = bpy.data.materials.new(name)
        m.use_nodes = True
        nt = m.node_tree
        nt.nodes.clear()
        scale = nt.nodes.new("ShaderNodeMapRange")
        scale.inputs["From Min"].default_value, scale.inputs["From Max"].default_value = lo, lo + span
        nt.links.new(quantity(nt), scale.inputs["Value"])
        em = nt.nodes.new("ShaderNodeEmission")
        nt.links.new(scale.outputs["Result"], em.inputs["Color"])
        nt.links.new(em.outputs[0], nt.nodes.new("ShaderNodeOutputMaterial").inputs["Surface"])
        for g, objs in groups.items():
            for o in objs:
                o.hide_render = g not in shown
        scn.view_layers[0].material_override = m
        render(scn, out / f"{name}.png")


def depth_range(cam, objs) -> tuple[float, float]:
    """The view depths (metres) the objects span, with a millimetre either side: (nearest, span)."""
    inv = cam.matrix_world.inverted()
    zs = [-(inv @ (o.matrix_world @ Vector(c))).z for o in objs for c in o.bound_box]
    return min(zs) - 0.001, max(zs) - min(zs) + 0.002


def view_json(scn, cam, centre_mm, top, depth):
    """The board plane's KiCad mm → logical pixel affine and the scales of the data passes."""

    def px(p):  # world point → logical banner pixel (x right, y down)
        v = world_to_camera_view(scn, cam, Vector(p))
        return (v.x * WIDTH, (1 - v.y) * HEIGHT)

    def kicad(x, y):
        return px(((x - centre_mm[0]) / 1000, -(y - centre_mm[1]) / 1000, top))

    o, ex, ey = kicad(0, 0), kicad(1, 0), kicad(0, 1)
    up, centre = px((0, 0, top + 0.001)), px((0, 0, top))
    return {
        "width": WIDTH,
        "height": HEIGHT,
        "render_scale": RENDER_SCALE * scn.render.resolution_percentage / 100,
        # logical pixels of one millimetre straight up from the board (z), on screen
        "up_px_per_mm": [up[0] - centre[0], up[1] - centre[1]],
        "board_centre_kicad_mm": centre_mm,
        "board_top_m": top,
        "radius_max_m": RADIUS_MAX,
        # the depth passes' scale: view depth (metres) of 0 and its span, and how much deeper
        # (metres) a body gets as it moves one metre down
        "depth_m": depth,
        "depth_per_m_down": -(cam.matrix_world.to_3x3() @ Vector((0, 0, -1))).z,
        # x' = a*x + c*y + e, y' = b*x + d*y + f (SVG matrix(a b c d e f)), KiCad mm → logical px
        "kicad_to_px": [ex[0] - o[0], ex[1] - o[1], ey[0] - o[0], ey[1] - o[1], o[0], o[1]],
    }


def main():
    a = args()
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)
    scn, cam, centre_mm, top, groups = build(a)
    floor = groups["floor"][0]

    # the bare board floats: no floor under it, no assembly
    assembly = groups["front"] + groups["rear"]
    for o in assembly + [floor]:
        o.hide_render = True
    render(scn, out / "board.png")
    for o in assembly:
        o.hide_render = False
    render(scn, out / "case.png")
    # Isolate each layer with the other two still casting their contact shadows.
    # These passes follow the moving parts during the last few mm of closure.
    for layer, name in (("front", "front"), ("board", "board_shaded"), ("rear", "rear_shaded")):
        for group in ("board", "front", "rear"):
            for o in groups[group]:
                o.visible_camera = group == layer
        render(scn, out / f"{name}.png")
    for o in groups["board"] + assembly:
        o.visible_camera = True
    # The open tray is directly lit.
    for o in groups["board"] + groups["front"]:
        o.hide_render = True
    render(scn, out / "rear.png")

    lens = lens_centre(a.layers, centre_mm)

    def lens_distance(nt):  # from the lens axis, in the board's plane
        geo = nt.nodes.new("ShaderNodeNewGeometry")
        flat = nt.nodes.new("ShaderNodeVectorMath")
        flat.operation = "MULTIPLY"
        flat.inputs[1].default_value = (1, 1, 0)
        nt.links.new(geo.outputs["Position"], flat.inputs[0])
        r = nt.nodes.new("ShaderNodeVectorMath")
        r.operation = "DISTANCE"
        nt.links.new(flat.outputs[0], r.inputs[0])
        r.inputs[1].default_value = (lens.x, lens.y, 0)
        return r.outputs["Value"]

    def view_depth(nt):
        return nt.nodes.new("ShaderNodeCameraData").outputs["View Z Depth"]

    # the board's and the rear shell's view depths: the SVG's depth test while the shell moves
    depth = depth_range(cam, groups["board"] + groups["rear"])
    data_passes(scn, out, groups, [
        ("radius", ("board", "floor"), lens_distance, (0.0, RADIUS_MAX)),
        ("board_depth", ("board",), view_depth, depth),
        ("rear_depth", ("rear",), view_depth, depth),
    ])
    (out / "view.json").write_text(json.dumps(view_json(scn, cam, centre_mm, top, depth), indent=1))


main()
