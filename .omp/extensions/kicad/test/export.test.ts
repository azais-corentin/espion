import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { Board, flipToBack } from "../src/board";
import { type Component, pcbGerbers, run } from "../src/cli";
import { loadConfig, projectConfig } from "../src/config";
import { assemblyParts, bomCsv, bomRows, checkCorrections, correctionFor, cplCsv, cplRow, cplRows, handCsv, handParts, parsePos, type PosRow, runExport } from "../src/export";
import { parse } from "../src/sexpr";
import { type EditRequest, runEdit } from "../src/txn";
import { BOARD_PROJECT, cleanup, HAS_KICAD, stageBoardFixture } from "./helpers";

/** A netlist component with defaults: fitted, in the BOM, on the board. */
function comp(ref: string, more: Partial<Component> = {}, fields: Record<string, string> = {}): Component {
	return {
		ref,
		value: "10k",
		footprint: "Resistor_SMD:R_0603_1608Metric",
		datasheet: "",
		description: "",
		lib: "Device",
		part: "R",
		sheetName: "/",
		sheetFile: "x.kicad_sch",
		sheetPath: "/",
		uuids: [],
		fpFilters: "",
		fields,
		dnp: false,
		excludeFromBom: false,
		excludeFromBoard: false,
		...more,
	};
}

describe("assembly: CPL", () => {
	const at = (side: "top" | "bottom", rot: number): PosRow => ({ ref: "U1", x: 10, y: -20, rot, side });

	test("rotation: top as KiCad's, bottom as 180° − KiCad's, plus the correction, in [0, 360)", () => {
		expect(cplRow(at("top", 0))).toEqual({ ref: "U1", x: 10, y: -20, rot: 0, layer: "Top" });
		expect(cplRow(at("top", -90)).rot).toBe(270);
		expect(cplRow(at("top", 90), { rot: 270 }).rot).toBe(0);
		expect(cplRow(at("top", 180), { rot: 180 }).rot).toBe(0);
		expect(cplRow(at("bottom", 0))).toEqual({ ref: "U1", x: 10, y: -20, rot: 180, layer: "Bottom" });
		expect(cplRow(at("bottom", 30)).rot).toBe(150);
		expect(cplRow(at("bottom", 30), { rot: 90 }).rot).toBe(240);
		expect(cplRow(at("bottom", -90)).rot).toBe(270);
		expect(cplRow(at("bottom", 180), { rot: -90 }).rot).toBe(270);
	});

	test("offset: footprint frame turned with the footprint, mirrored on the bottom; CPL y up", () => {
		// top, unrotated: 1 mm right, 2 mm down on the board, so y − 2 in the CPL
		expect(cplRow(at("top", 0), { offset: [1, 2] })).toMatchObject({ x: 11, y: -22 });
		// top, turned 90° counter-clockwise: the footprint's "down" points right on the board
		expect(cplRow(at("top", 90), { offset: [0, 0.5] })).toMatchObject({ x: 10.5, y: -20 });
		// bottom, unrotated: pcbnew's flip mirrors y, so "down" in the footprint is up on the board
		expect(cplRow(at("bottom", 0), { offset: [1, 2] })).toMatchObject({ x: 11, y: -18 });
		// Reference rows worked out by hand from Bouni's kicad-jlcpcb-tools, fabrication.py at commit
		// b5e193b5166d4e47fea68dbbf96d88dae33ad3ec: rotation lines 622-625 (bottom: (180 − rot) % 360),
		// correction offset lines 648-656 (offset turned by that rotation, x negated on the bottom, board
		// y down), Mid X/Y lines 955-956 (y negated). Footprint at board (10, 20), offset [0.7, −1.3],
		// correction rot 90: [side, KiCad rot, Mid X, Mid Y, rotation without and with the correction].
		const bouni: [side: "top" | "bottom", rot: number, x: number, y: number, plain: number, corrected: number][] = [
			["top", 30, 9.9562, -18.5242, 30, 120],
			["top", 90, 8.7, -19.3, 90, 180],
			["top", -45, 11.4142, -19.5757, 315, 45],
			["bottom", 30, 11.2562, -20.7758, 150, 240],
			["bottom", 90, 11.3, -19.3, 90, 180],
			["bottom", -45, 9.5757, -21.4142, 225, 315],
		];
		for (const [side, rot, x, y, plain, corrected] of bouni) {
			const row = cplRow(at(side, rot), { offset: [0.7, -1.3] });
			expect([row.x, row.y, row.rot]).toEqual([expect.closeTo(x, 4), expect.closeTo(y, 4), plain]);
			expect(cplRow(at(side, rot), { rot: 90, offset: [0.7, -1.3] }).rot).toBe(corrected);
		}
	});

	test("first matching pattern wins, case-insensitive, `*` and `?`", () => {
		const c = { "Fixture:LED_*": { rot: 180 }, "Resistor_SMD:R_0?0?_*": { rot: 0 }, "*:SOT-23*": { rot: 90 }, "*": { rot: 270 } };
		expect(correctionFor("Fixture:LED_Fixture_0603", c)?.pattern).toBe("Fixture:LED_*");
		expect(correctionFor("resistor_smd:r_0603_1608metric", c)?.pattern).toBe("Resistor_SMD:R_0?0?_*");
		expect(correctionFor("Resistor_SMD:R_0402_1005Metric", c)?.pattern).toBe("Resistor_SMD:R_0?0?_*");
		expect(correctionFor("Resistor_SMD:R_1206_3216Metric", c)?.pattern).toBe("*");
		expect(correctionFor("Package_TO_SOT_SMD:SOT-23-5", c)?.pattern).toBe("*:SOT-23*");
		expect(correctionFor("Package_TO_SOT_SMD:SOT-23-5", { "Package_TO_SOT_SMD:SOT-23": {} })).toBeUndefined();
	});

	test("an LCSC-code key wins over any footprint pattern, whatever its order; other parts fall back to the patterns", () => {
		const c = { "*:SOT-23-6": { rot: 180 }, c7519: { rot: -90 }, "C1": { rot: 90 } };
		expect(correctionFor("Package_TO_SOT_SMD:SOT-23-6", c, " C7519 ")).toEqual({ pattern: "c7519", correction: { rot: -90 } });
		expect(correctionFor("Package_TO_SOT_SMD:SOT-23-6", c, "C131941")?.pattern).toBe("*:SOT-23-6");
		expect(correctionFor("Package_TO_SOT_SMD:SOT-23-6", c)?.pattern).toBe("*:SOT-23-6");
		// a code key matches the whole code only
		expect(correctionFor("Package_TO_SOT_SMD:SOT-23-5", c, "C12")).toBeUndefined();
	});

	test("rows of the assembled parts only; corrected and unconfirmed footprints; rot 0 confirms", () => {
		const pos: PosRow[] = [
			{ ref: "R10", x: 1, y: -1, rot: 0, side: "top" },
			{ ref: "R2", x: 2, y: -1, rot: 90, side: "top" },
			{ ref: "C1", x: 3, y: -1, rot: 0, side: "top" },
			{ ref: "D1", x: 4, y: -1, rot: 0, side: "bottom" },
			{ ref: "U1", x: 5, y: -1, rot: 0, side: "top" },
		];
		const parts = new Map([
			["R2", { footprint: "Resistor_SMD:R_0603_1608Metric", lcsc: "C22" }],
			["R10", { footprint: "Resistor_SMD:R_0603_1608Metric", lcsc: "C23" }],
			["D1", { footprint: "LED_SMD:LED_0603_1608Metric", lcsc: "C72041" }],
			["U1", { footprint: "Package_SO:SOIC-8_3.9x4.9mm_P1.27mm", lcsc: "C7593" }],
		]);
		const r = cplRows(pos, parts, { "LED_SMD:*": { rot: 180 }, "Package_SO:*": { rot: 0, offset: [0, 0] }, C22: { rot: 0 } });
		// C1 (not assembled) has no row; natural order
		expect(r.rows.map(x => [x.ref, x.rot, x.layer])).toEqual([
			["D1", 0, "Bottom"],
			["R2", 90, "Top"],
			["R10", 0, "Top"],
			["U1", 0, "Top"],
		]);
		expect([...r.corrected]).toEqual([["D1", "LED_SMD:*"]]);
		// R2 is confirmed by its LCSC code; R10, on the same footprint, is not
		expect([...r.unconfirmed]).toEqual([["Resistor_SMD:R_0603_1608Metric", ["R10"]]]);
		expect(cplCsv(r.rows.slice(0, 2))).toBe('"Designator","Mid X","Mid Y","Layer","Rotation"\r\n"D1","4mm","-1mm","Bottom","0"\r\n"R2","2mm","-1mm","Top","90"\r\n');
	});

	test("KiCad's position file parsed by column name; malformed corrections named", () => {
		const src = 'Ref,Val,Package,PosX,PosY,Rot,Side\n"C1","100nF","C_0603_1608Metric",12.500000,-7.250000,90.000000,top\n"U1","X, Y","SOIC-8",3.000000,-4.000000,-45.000000,bottom\n';
		expect(parsePos(src)).toEqual([
			{ ref: "C1", x: 12.5, y: -7.25, rot: 90, side: "top" },
			{ ref: "U1", x: 3, y: -4, rot: -45, side: "bottom" },
		]);
		expect(() => parsePos("Ref,Val\n")).toThrow("KiCad's position file has no PosX column");
		expect(() => checkCorrections({ "A:*": { rot: "90" } }, "k.json")).toThrow('k.json assembly.corrections["A:*"]: rot must be a number of degrees');
		expect(() => checkCorrections({ "A:*": { offset: [1] } }, "k.json")).toThrow("offset must be [x, y] in mm");
		expect(() => checkCorrections({ "A:*": { rotation: 90 } }, "k.json")).toThrow('unknown key "rotation"');
		expect(() => checkCorrections({ "A:*": 90 }, "k.json")).toThrow("must be an object");
		expect(checkCorrections({ "A:*": { rot: 90, offset: [0, 0.5] } }, "k.json")).toEqual({ "A:*": { rot: 90, offset: [0, 0.5] } });
	});

	test("config: a project's corrections come before the defaults' (first match wins) and override equal patterns", () => {
		const root = fs.mkdtempSync(path.join(os.tmpdir(), "kicad-export-cfg-"));
		try {
			fs.mkdirSync(path.join(root, ".omp"));
			fs.writeFileSync(
				path.join(root, ".omp", "kicad.json"),
				JSON.stringify({
					defaults: { assembly: { corrections: { "*": { rot: 0 }, "LED_SMD:*": { rot: 90 } } } },
					projects: { p: { assembly: { corrections: { "LED_SMD:LED_0603*": { rot: 180 }, "LED_SMD:*": { rot: 270 } } } } },
				}),
			);
			const cfg = loadConfig(root);
			const pc = projectConfig(cfg, path.join(root, "p")).assembly.corrections;
			expect(Object.entries(pc)).toEqual([
				["LED_SMD:LED_0603*", { rot: 180 }],
				["LED_SMD:*", { rot: 270 }],
				["*", { rot: 0 }],
			]);
			expect(projectConfig(cfg, path.join(root, "other")).assembly.corrections).toEqual({ "*": { rot: 0 }, "LED_SMD:*": { rot: 90 } });
		} finally {
			cleanup(root);
		}
	});
});

describe("assembly: BOM", () => {
	const board = new Map([
		["R1", "Resistor_SMD:R_0603_1608Metric"],
		["R2", "Resistor_SMD:R_0603_1608Metric"],
		["R10", "Resistor_SMD:R_0603_1608Metric"],
		["C1", "Capacitor_SMD:C_0603_1608Metric"],
		["C2", "Capacitor_SMD:C_0603_1608Metric"],
		["U6", "Module:Hand"],
		["U7", "Package_SO:SOIC-8"],
		["H1", "MountingHole:MountingHole_3.2mm_M3"],
		["LOGO1", "Logo:Espion"],
	]);
	const comps = [
		comp("R10", {}, { LCSC: "C25804" }),
		comp("R1", {}, { LCSC: "C25804" }),
		comp("R2", { value: "10k 1%" }, { LCSC: "c25804" }),
		comp("C1", { dnp: true, value: "100nF", footprint: "Capacitor_SMD:C_0603_1608Metric" }, { LCSC: "C14663" }),
		comp("C2", { excludeFromBom: true }, { LCSC: "C14663" }),
		comp("U6", { value: "ESP32-P4" }, { MPN: "X" }),
		comp("U7", { value: "TPS" }, { LCSC: " C123 " }),
		comp("J1", { excludeFromBoard: true }, { LCSC: "C999" }),
		comp("J2", {}, { LCSC: "C998" }),
		comp("#PWR01", { value: "GND" }),
		comp("H1", { value: "M3" }),
	];

	test("one row per LCSC part; DNP, BOM-excluded, no LCSC, not on the board and position-file-excluded parts left out with the reason; board-only footprints", () => {
		const a = assemblyParts(comps, board, new Set(["R1", "R2", "R10", "C1", "C2", "U6", "H1", "LOGO1"]));
		expect(a.parts.map(p => p.ref)).toEqual(["R1", "R2", "R10"]);
		expect(a.left).toEqual([
			{ ref: "C1", reason: "DNP" },
			{ ref: "C2", reason: "excluded from the BOM" },
			{ ref: "H1", reason: "no LCSC field" },
			{ ref: "J1", reason: "not on the board" },
			{ ref: "J2", reason: "not on the board" },
			{ ref: "U6", reason: "no LCSC field" },
			{ ref: "U7", reason: "excluded from position files" },
		]);
		expect(a.boardOnly).toEqual(["LOGO1"]);
		// without the position file U7 is assembled, its LCSC trimmed
		const all = assemblyParts(comps, board);
		expect(all.parts.map(p => [p.ref, p.lcsc])).toEqual([
			["R1", "C25804"],
			["R2", "c25804"],
			["R10", "C25804"],
			["U7", "C123"],
		]);
		const rows = bomRows(all.parts);
		expect(rows).toEqual([
			{ comment: "10k / 10k 1%", designators: ["R1", "R2", "R10"], footprint: "R_0603_1608Metric", lcsc: "C25804" },
			{ comment: "TPS", designators: ["U7"], footprint: "SOIC-8", lcsc: "C123" },
		]);
		expect(bomCsv(rows)).toBe(
			'"Comment","Designator","Footprint","JLCPCB Part #"\r\n"10k / 10k 1%","R1,R2,R10","R_0603_1608Metric","C25804"\r\n"TPS","U7","SOIC-8","C123"\r\n',
		);
	});
});

describe("assembly: hand-assembly list", () => {
	test("hand parts leave the BOM and CPL with their reason, before BOM exclusion and a missing LCSC field; DNP and not on the board stay so", () => {
		const board = new Map([
			["R1", "Resistor_SMD:R_0603_1608Metric"],
			["R2", "Resistor_SMD:R_0603_1608Metric"],
			["U6", "Module:Hand"],
			["C1", "Capacitor_SMD:C_0603_1608Metric"],
		]);
		const comps = [
			comp("R1", {}, { LCSC: "C25804" }),
			comp("R2", { excludeFromBom: true }, { LCSC: "C25804" }),
			comp("U6", { value: "ESP32-P4" }, { MPN: "X" }),
			comp("C1", { dnp: true }, { LCSC: "C14663" }),
			comp("J1", { excludeFromBoard: true }, { LCSC: "C999" }),
		];
		const a = assemblyParts(comps, board, undefined, { R2: "fine pitch", U6: "hand-soldered module", C1: "x", J1: "y" });
		expect(a.parts.map(p => p.ref)).toEqual(["R1"]);
		expect(a.left).toEqual([
			{ ref: "C1", reason: "DNP" },
			{ ref: "J1", reason: "not on the board" },
			{ ref: "R2", reason: "hand assembly (assembly.hand): fine pitch" },
			{ ref: "U6", reason: "hand assembly (assembly.hand): hand-soldered module" },
		]);
	});

	test("rows from KiCad's position file, else the board file (excluded from position files: y negated, rotation as stored); DNP and missing references apart", () => {
		const fp = (ref: string, layer: string, at: string, attr: string) =>
			parse(`(footprint "Lib:${ref}_FP" (layer "${layer}") (at ${at}) (attr ${attr}) (property "Reference" "${ref}") (property "Value" "V${ref}") (property "MPN" " FP-MPN "))`);
		const fps = [fp("U6", "F.Cu", "10 20 90", "smd"), fp("J2", "B.Cu", "30 5.5 -90", "through_hole exclude_from_pos_files"), fp("C1", "F.Cu", "1 1", "smd dnp")];
		const comps = new Map([
			["U6", comp("U6", { value: "ESP32-P4" }, { MPN: "ESP32-P4-MPN" })],
			["J2", comp("J2", { value: "Conn, 2 pins" })],
			["C1", comp("C1")],
		]);
		const pos: PosRow[] = [{ ref: "U6", x: 10, y: -20, rot: 90, side: "top" }];
		const h = handParts({ U6: "module", R5: "gone", J2: 'through-hole "J2"', C1: "x" }, comps, fps, pos);
		expect(h.dnp).toEqual(["C1"]);
		expect(h.missing).toEqual(["R5"]);
		expect(h.rows.map(({ fp: _, ...r }) => r)).toEqual([
			{ ref: "J2", value: "Conn, 2 pins", mpn: "FP-MPN", footprint: "Lib:J2_FP", layer: "Bottom", x: 30, y: -5.5, rot: -90, reason: 'through-hole "J2"', fromBoard: true },
			{ ref: "U6", value: "ESP32-P4", mpn: "ESP32-P4-MPN", footprint: "Lib:U6_FP", layer: "Top", x: 10, y: -20, rot: 90, reason: "module", fromBoard: false },
		]);
		expect(handCsv(h.rows)).toBe(
			'"Designator","Value","MPN","Footprint","Layer","Mid X","Mid Y","Rotation","Reason"\r\n' +
				'"J2","Conn, 2 pins","FP-MPN","Lib:J2_FP","Bottom","30mm","-5.5mm","-90","through-hole ""J2"""\r\n' +
				'"U6","ESP32-P4","ESP32-P4-MPN","Lib:U6_FP","Top","10mm","-20mm","90","module"\r\n',
		);
	});

	test("config: malformed entries rejected naming the entry; the project's entries over the defaults'", () => {
		const root = fs.mkdtempSync(path.join(os.tmpdir(), "kicad-export-hand-"));
		const write = (cfg: unknown) => fs.writeFileSync(path.join(root, ".omp", "kicad.json"), JSON.stringify(cfg));
		const load = () => projectConfig(loadConfig(root), path.join(root, "p")).assembly;
		try {
			fs.mkdirSync(path.join(root, ".omp"));
			write({ projects: { p: { assembly: { hand: { U6: " " } } } } });
			expect(load).toThrow('projects["p"].assembly.hand["U6"]: give the reason as a non-empty string, got " "');
			write({ projects: { p: { assembly: { hand: ["U6"] } } } });
			expect(load).toThrow('projects["p"].assembly.hand: give an object {"<reference>": "<reason>"}, got ["U6"]');
			write({ projects: { p: { assembly: { hand: { "U*": "all" } } } } });
			expect(load).toThrow('assembly.hand["U*"]: give a footprint reference ("U6"), not a pattern, pad or blank');
			write({ defaults: { assembly: { hand: { J1: 5 } } } });
			expect(load).toThrow('defaults.assembly.hand["J1"]: give the reason as a non-empty string, got 5');
			write({ defaults: { assembly: { hand: { J1: "a", U6: "b" }, corrections: { "*": { rot: 0 } } } }, projects: { p: { assembly: { hand: { U6: "c" } } } } });
			expect(load()).toEqual({ corrections: { "*": { rot: 0 } }, hand: { J1: "a", U6: "c" } });
		} finally {
			cleanup(root);
		}
	});
});

describe.skipIf(!HAS_KICAD)("kicad_export on the board fixture", () => {
	let root: string;
	let dir: string;
	const NOW = new Date(2026, 9, 30, 12, 0, 0);
	const edit = async (ops: Record<string, unknown>[], more: Partial<EditRequest> = {}) => {
		const r = await runEdit({ project: BOARD_PROJECT, ops, ...more }, root, undefined, undefined, () => []);
		expect(r.applied).toBe(true);
	};
	const config = (assembly: unknown, fields?: unknown) =>
		fs.writeFileSync(path.join(root, ".omp", "kicad.json"), JSON.stringify({ projects: { [BOARD_PROJECT]: { assembly, ...(fields ? { fields } : {}) } } }));
	/** The fixture placed and routed on a 30 × 20 mm outline, R1 on the bottom: it passes the gate. */
	const routedBoard = async () => {
		// ERC: the fixture's GND has no power source
		await edit([
			{ op: "add_symbol", sheet: "root", lib_id: "power:PWR_FLAG", at: [139.7, 105.41] },
			{ op: "add_wire", sheet: "root", points: [[139.7, 105.41], [139.7, 106.68]] },
			{ op: "add_power", sheet: "root", net: "GND", at: [139.7, 106.68] },
		]);
		await edit([{ op: "update_from_schematic" }]);
		// R1 to the back, as pcbnew's flip leaves it (the toolkit has no flip op)
		const boardFile = path.join(dir, "board.kicad_pcb");
		const flipped = Board.load(boardFile);
		flipToBack(flipped.footprint("R1"));
		fs.writeFileSync(boardFile, flipped.serialize());
		await edit([
			{ op: "set_board_edges", outline: { rect: { x: 0, y: 0, width: 30, height: 20 } } },
			{ op: "place_footprint", ref: "R1", at: [8, 6], rot: 90 },
			{ op: "place_footprint", ref: "C1", at: [8, 14] },
			{ op: "place_footprint", ref: "D1", at: [20, 6] },
		]);
		// the toolkit has no routing op: tracks and vias written into the temp copy, as pcbnew saves them;
		// R1's pads (B.Cu, turned 90°): pad 1 at (8, 6.825), pad 2 at (8, 5.175)
		const seg = (a: number[], b: number[], net: string, layer = "F.Cu") =>
			`\t(segment\n\t\t(start ${a[0]} ${a[1]})\n\t\t(end ${b[0]} ${b[1]})\n\t\t(width 0.25)\n\t\t(layer "${layer}")\n\t\t(net "${net}")\n\t\t(uuid "${crypto.randomUUID()}")\n\t)\n`;
		const track = (pts: number[][], net: string, layer?: string) => pts.slice(1).map((p, i) => seg(pts[i]!, p, net, layer)).join("");
		const via = (x: number, y: number, net: string) =>
			`\t(via\n\t\t(at ${x} ${y})\n\t\t(size 0.6)\n\t\t(drill 0.3)\n\t\t(layers "F.Cu" "B.Cu")\n\t\t(net "${net}")\n\t\t(uuid "${crypto.randomUUID()}")\n\t)\n`;
		const src = fs.readFileSync(boardFile, "utf8");
		const end = src.lastIndexOf("\t(embedded_fonts");
		const copper =
			track([[8, 6.825], [8, 10]], "/VIN", "B.Cu") +
			via(8, 10, "/VIN") +
			track([[8, 10], [7.225, 14]], "/VIN") +
			track([[8, 5.175], [8, 3]], "LED_A", "B.Cu") +
			via(8, 3, "LED_A") +
			track([[8, 3], [20.7875, 3], [20.7875, 6]], "LED_A") +
			track([[8.775, 14], [19.2125, 14], [19.2125, 6]], "GND") +
			via(14, 14, "GND");
		fs.writeFileSync(boardFile, src.slice(0, end) + copper + src.slice(end));
	};

	beforeEach(() => {
		root = stageBoardFixture();
		dir = path.join(root, BOARD_PROJECT);
		fs.mkdirSync(path.join(root, ".omp"));
	});
	afterEach(() => cleanup(root));

	test("an unrouted, unplaced board: gerbers and assembly refused with what failed, an earlier run's files of them removed, step still written", async () => {
		await edit([{ op: "update_from_schematic" }]);
		// an earlier run's outputs in the same directory, and a file of the user's
		const fab = path.join(dir, "fab", "draft-2026-10-30");
		fs.mkdirSync(path.join(fab, "gerbers"), { recursive: true });
		for (const f of ["board-gerbers.zip", "gerbers/board-F_Cu.gtl", "board-bom.csv", "board-cpl.csv", "board.step", "notes.txt"]) fs.writeFileSync(path.join(fab, f), "old");
		const r = await runExport(root, { project: BOARD_PROJECT, outputs: ["step", "gerbers", "assembly"] }, undefined, NOW);
		expect(r.refused).toEqual(["gerbers", "assembly"]);
		expect(r.files).toEqual([`${BOARD_PROJECT}/fab/draft-2026-10-30/board.step`]);
		const step = fs.readFileSync(path.join(root, r.files[0]!), "utf8");
		expect(step.startsWith("ISO-10303-21;")).toBe(true);
		// the LED's stock 3D model made it in
		expect(step).toContain("LED_0603");
		expect(r.text).toContain("REFUSED gerbers and assembly: the board is not ready for fabrication:");
		expect(r.text).toContain("- KiCad DRC errors (zones refilled): 1\n    - invalid_outline:");
		expect(r.text).toContain("- unconnected items (connections not routed): 3");
		expect(r.text).toContain("- ERC errors: 1\n    - power_pin_not_driven:");
		expect(r.text).not.toContain("schematic parity");
		expect(r.text).toContain("Board: no outline, 2 copper layers (F.Cu, B.Cu); 3 footprints (3 top, 0 bottom); schematic: 3 parts, 1 DNP; to assemble: 2 parts, 2 LCSC part numbers.");
		expect(r.text).toContain("STEP: 3 3D models referenced, all found.");
		expect(fs.readdirSync(fab).sort()).toEqual(["board.step", "notes.txt"]);
		expect(r.text).toContain(
			"Removed the refused outputs' files from an earlier run: board/fab/draft-2026-10-30/board-gerbers.zip, board/fab/draft-2026-10-30/gerbers, board/fab/draft-2026-10-30/board-bom.csv, board/fab/draft-2026-10-30/board-cpl.csv",
		);

		await expect(runExport(root, { project: BOARD_PROJECT, outputs: [] })).rejects.toThrow("outputs: give one or more of gerbers, assembly, step, glb, layers, drawings, schematic");
		await expect(runExport(root, { project: BOARD_PROJECT, outputs: ["gerber"] })).rejects.toThrow('outputs: unknown output "gerber"');
		await expect(runExport(root, { project: BOARD_PROJECT, outputs: ["step"], rev: " " })).rejects.toThrow("rev: give a revision");
		await expect(runExport(root, { project: BOARD_PROJECT, outputs: ["step"], commit: " " })).rejects.toThrow("commit: give a git commit");
		await expect(runExport(root, { project: BOARD_PROJECT, outputs: ["schematic"], commit: "HEAD" })).rejects.toThrow('"HEAD" needs git');

		// drawings: refused without an outline; with one, the top side only (no footprint on the bottom), the hand-assembly LED highlighted
		config({ hand: { D1: "hand-placed LED" } });
		const none = await runExport(root, { project: BOARD_PROJECT, outputs: ["layers", "drawings"] }, undefined, NOW);
		expect(none.refused).toEqual(["layers", "drawings"]);
		expect(none.files).toEqual([]);
		expect(none.text).toContain("REFUSED layers: the board has no outline (Edge.Cuts) to draw them on.");
		expect(none.text).toContain("REFUSED drawings: the board has no outline (Edge.Cuts) to draw them on.");
		await edit([{ op: "set_board_edges", outline: { rect: { x: -5, y: -5, width: 40, height: 25 } } }]);
		const top = await runExport(root, { project: BOARD_PROJECT, outputs: ["drawings"] }, undefined, NOW);
		expect(top.refused).toEqual([]);
		expect(top.files).toEqual([`${BOARD_PROJECT}/fab/draft-2026-10-30/board-assembly-top.svg`, `${BOARD_PROJECT}/fab/draft-2026-10-30/board-assembly-top.pdf`]);
		expect(top.text).toContain("Drawings: top side (no footprints on the bottom; PDF rasterised at 300 dpi); hand-assembly parts highlighted: D1 (Top).");
		const svg = fs.readFileSync(path.join(fab, "board-assembly-top.svg"), "utf8");
		expect(svg).toMatch(/<g id="hand-assembly"><path data-ref="D1" d="M[^"]+ Z" fill="#FF5A00" fill-opacity="0.35"/);
		// the 40 × 25 mm outline at 3.5:1 (longer side to 140 mm) centred on the 150 mm page: its corner (−5, −5) lands at (5, 5)
		expect(svg).toContain('<g id="board" transform="matrix(3.5 0 0 3.5 22.5000 22.5000)">');
		expect(svg).toContain("Scale 3.5:1.");
		expect(svg).toContain("board: assembly drawing, top side (seen from above)");
		expect(svg).toContain("D1 (red): hand-placed LED");
		// KiCad's plots of the outline, fab layer and silkscreen made it in
		expect(svg).toMatch(/<g id="silkscreen">[\s\S]*#8C8C8C[\s\S]*<g id="outline-fab">[\s\S]*<path/);
		expect(fs.readFileSync(path.join(fab, "board-assembly-top.pdf")).subarray(0, 5).toString()).toBe("%PDF-");

		// glb and layers: never gated; the layers stack on the outline's bounding box, in KiCad's colours
		const render = await runExport(root, { project: BOARD_PROJECT, outputs: ["glb", "layers"] }, undefined, NOW);
		expect(render.refused).toEqual([]);
		const layerNames = ["B_Cu", "F_Cu", "B_Mask", "F_Mask", "B_Silkscreen", "F_Silkscreen", "Edge_Cuts"];
		expect(render.files).toEqual([
			`${BOARD_PROJECT}/fab/draft-2026-10-30/board.glb`,
			...layerNames.map(l => `${BOARD_PROJECT}/fab/draft-2026-10-30/layers/board-${l}.svg`),
		]);
		expect(render.text).toContain("GLB: 3 3D models referenced, all found.");
		expect(render.text).toContain("Layers: 7 SVGs in layers/ (B.Cu, F.Cu, B.Mask, F.Mask, B.Silkscreen, F.Silkscreen, Edge.Cuts; stacked bottom first in that order)");
		const glb = fs.readFileSync(path.join(fab, "board.glb"));
		expect(glb.subarray(0, 4).toString()).toBe("glTF");
		// the LED's stock 3D model made it in
		expect(glb.toString("latin1")).toContain("LED");
		for (const l of layerNames) {
			const layer = fs.readFileSync(path.join(fab, "layers", `board-${l}.svg`), "utf8");
			expect(layer).toContain('viewBox="-5.0000 -5.0000 40.0000 25.0000"');
			expect(layer).toContain(`data-layer="${l.replace("_", ".")}"`);
		}
		// D1's pads on the front copper in KiCad's front copper colour
		expect(fs.readFileSync(path.join(fab, "layers", "board-F_Cu.svg"), "utf8")).toMatch(/#C83434/i);

		// the schematic: both sheets in one PDF, never gated
		const sch = await runExport(root, { project: BOARD_PROJECT, outputs: ["schematic"] }, undefined, NOW);
		expect(sch.refused).toEqual([]);
		expect(sch.files).toEqual([`${BOARD_PROJECT}/fab/draft-2026-10-30/board-schematic.pdf`]);
		expect(sch.text).toContain("Schematic: 2 sheets in board-schematic.pdf (KiCad's PDF plot).");
		const pdf = fs.readFileSync(path.join(fab, "board-schematic.pdf"), "latin1");
		expect(pdf.startsWith("%PDF-")).toBe(true);
		expect(pdf.match(/\/Type\s*\/Page\b/g)?.length).toBe(2);
	}, 180_000);

	test("a placed, routed board with a bottom part passes the gate: zipped Gerbers and drill files, JLCPCB BOM and CPL from KiCad's position file with corrections; the fields check gates assembly only", async () => {
		await routedBoard();

		config({ corrections: { "Fixture:LED_*": { rot: 180, offset: [0, 0.5] } } });
		const first = await runExport(root, { project: BOARD_PROJECT, outputs: ["gerbers", "assembly"], rev: "A 1" }, undefined, NOW);
		expect(first.refused).toEqual([]);
		expect(first.text).not.toContain("REFUSED");
		const fab = path.join(dir, "fab", "A_1-2026-10-30");
		const gerbers = fs.readdirSync(path.join(fab, "gerbers")).sort();
		expect(gerbers).toEqual([
			"board-B_Cu.gbl",
			"board-B_Mask.gbs",
			"board-B_Paste.gbp",
			"board-B_Silkscreen.gbo",
			"board-Edge_Cuts.gm1",
			"board-F_Cu.gtl",
			"board-F_Mask.gts",
			"board-F_Paste.gtp",
			"board-F_Silkscreen.gto",
			"board-NPTH-drl_map.pdf",
			"board-NPTH.drl",
			"board-PTH-drl_map.pdf",
			"board-PTH.drl",
			"board-job.gbrjob",
		]);
		expect(first.files).toEqual([
			`${BOARD_PROJECT}/fab/A_1-2026-10-30/board-gerbers.zip`,
			...gerbers.map(g => `${BOARD_PROJECT}/fab/A_1-2026-10-30/gerbers/${g}`),
			`${BOARD_PROJECT}/fab/A_1-2026-10-30/board-bom.csv`,
			`${BOARD_PROJECT}/fab/A_1-2026-10-30/board-cpl.csv`,
		]);
		// Excellon in mm with the vias' 0.3 mm plated holes, (14, 14) among them
		const pth = fs.readFileSync(path.join(fab, "gerbers", "board-PTH.drl"), "utf8");
		expect(pth).toContain("METRIC");
		expect(pth).toMatch(/T1C0\.30*\n/);
		expect(pth).toContain("X14.0Y-14.0");
		// the zip holds exactly the plotted files, intact (Python's zipfile checks names, sizes and CRCs)
		const check = await run(
			[
				"python3",
				"-c",
				"import json,sys,zipfile; z=zipfile.ZipFile(sys.argv[1]); print(json.dumps([z.testzip(), sorted((i.filename, i.file_size, i.compress_type) for i in z.infolist())]))",
				path.join(fab, "board-gerbers.zip"),
			],
			{ cwd: root, repoRoot: root },
		);
		expect(check.stderr).toBe("");
		expect(JSON.parse(check.stdout)).toEqual([null, gerbers.map(g => [g, fs.statSync(path.join(fab, "gerbers", g)).size, 8])]);

		// C1 is DNP: left out of both
		expect(fs.readFileSync(path.join(fab, "board-bom.csv"), "utf8")).toBe(
			'"Comment","Designator","Footprint","JLCPCB Part #"\r\n"red","D1","LED_Fixture_0603","C72044"\r\n"1k","R1","R_0603_1608Metric","C21190"\r\n',
		);
		// D1 at (20, 6) turned 180 and its centre 0.5 mm down in the footprint (y − 0.5 in the CPL);
		// R1 on the bottom at KiCad rotation 90: 180 − 90
		expect(fs.readFileSync(path.join(fab, "board-cpl.csv"), "utf8")).toBe(
			'"Designator","Mid X","Mid Y","Layer","Rotation"\r\n"D1","20mm","-6.5mm","Top","180"\r\n"R1","8mm","-6mm","Bottom","90"\r\n',
		);
		expect(first.text).toContain("Board: 30 × 20 mm, 2 copper layers (F.Cu, B.Cu); 3 footprints (2 top, 1 bottom)");
		expect(first.text).toContain('Assembly: BOM 2 lines, 2 parts; CPL 2 rows, 1 corrected (D1 by "Fixture:LED_*").');
		expect(first.text).toContain("Left out of the BOM and CPL:\n- DNP: C1");
		expect(first.text).toContain("Not confirmed in JLCPCB's placement preview (no assembly.corrections entry in .omp/kicad.json;");
		expect(first.text).toContain("\n- Resistor_SMD:R_0603_1608Metric: R1");

		// a correction on the bottom part: Bouni's kicad-jlcpcb-tools (fabrication.py at b5e193b, lines
		// 622-625, 648-656, 955-956) gives rotation (180 − 90 + 90) = 180 and, for offset [0.5, 0.25]
		// turned by 90 with x negated on the bottom, board (8 − 0.25, 6 − 0.5): Mid (7.75, −5.5)
		config({ corrections: { "Fixture:LED_*": { rot: 180, offset: [0, 0.5] }, "Resistor_SMD:*": { rot: 90, offset: [0.5, 0.25] } } });
		const second = await runExport(root, { project: BOARD_PROJECT, outputs: ["assembly"], rev: "A 1" }, undefined, NOW);
		expect(second.refused).toEqual([]);
		expect(fs.readFileSync(path.join(fab, "board-cpl.csv"), "utf8")).toBe(
			'"Designator","Mid X","Mid Y","Layer","Rotation"\r\n"D1","20mm","-6.5mm","Top","180"\r\n"R1","7.75mm","-5.5mm","Bottom","180"\r\n',
		);
		expect(second.text).toContain("Every placed footprint is confirmed by an assembly.corrections entry.");

		// a required field the parts lack: assembly refused and its earlier files removed, gerbers written
		config({ corrections: {} }, { required: ["Tolerance"] });
		const third = await runExport(root, { project: BOARD_PROJECT, outputs: ["gerbers", "assembly"], rev: "A 1" }, undefined, NOW);
		expect(third.refused).toEqual(["assembly"]);
		expect(third.text).toContain("REFUSED assembly: the board is not ready for fabrication:\n- fields check errors: 2\n    - R1 (1k) has no Tolerance\n    - D1 (red) has no Tolerance");
		expect(third.text).toContain(
			"Removed the refused outputs' files from an earlier run: board/fab/A_1-2026-10-30/board-bom.csv, board/fab/A_1-2026-10-30/board-cpl.csv",
		);
		expect(third.text).not.toContain("REFUSED gerbers");
		expect(fs.readdirSync(fab).sort()).toEqual(["board-gerbers.zip", "gerbers"]);
		expect(fs.readdirSync(path.join(fab, "gerbers")).sort()).toEqual(gerbers);

		// hand assembly: R1 (bottom) leaves the BOM and CPL for the hand list, positioned from KiCad's position file;
		// C1 (DNP) and U9 (not on the board) named in the answer; drawings of both sides, R1 highlighted on the mirrored bottom
		config({ corrections: { "*": { rot: 0 } }, hand: { R1: "hand-soldered: test", C1: "DNP part", U9: "gone" } });
		const fourth = await runExport(root, { project: BOARD_PROJECT, outputs: ["assembly", "drawings"], rev: "A 1" }, undefined, NOW);
		expect(fourth.refused).toEqual([]);
		expect(fs.readFileSync(path.join(fab, "board-bom.csv"), "utf8")).toBe('"Comment","Designator","Footprint","JLCPCB Part #"\r\n"red","D1","LED_Fixture_0603","C72044"\r\n');
		expect(fs.readFileSync(path.join(fab, "board-cpl.csv"), "utf8")).toBe('"Designator","Mid X","Mid Y","Layer","Rotation"\r\n"D1","20mm","-6mm","Top","0"\r\n');
		expect(fs.readFileSync(path.join(fab, "board-hand-assembly.csv"), "utf8")).toBe(
			'"Designator","Value","MPN","Footprint","Layer","Mid X","Mid Y","Rotation","Reason"\r\n' +
				'"R1","1k","0603WAF1001T5E","Resistor_SMD:R_0603_1608Metric","Bottom","8mm","-6mm","90","hand-soldered: test"\r\n',
		);
		expect(fourth.text).toContain("- hand assembly (assembly.hand): hand-soldered: test: R1");
		expect(fourth.text).toContain("Hand assembly (assembly.hand): 1 parts in board-hand-assembly.csv, left out of the BOM and CPL:\n- R1 (1k, Resistor_SMD:R_0603_1608Metric, Bottom): hand-soldered: test");
		expect(fourth.text).toContain("In assembly.hand but DNP (not listed, not highlighted): C1.");
		expect(fourth.text).toContain("In assembly.hand but not on the board (stale config, kicad_check placement flags it): U9.");
		expect(fourth.text).toContain("to assemble: 1 parts, 1 LCSC part numbers.");
		expect(fourth.text).toContain("Drawings: top and bottom sides (bottom mirrored, seen from below; PDF rasterised at 300 dpi); hand-assembly parts highlighted: R1 (Bottom).");
		const names = ["board-assembly-top.svg", "board-assembly-top.pdf", "board-assembly-bottom.svg", "board-assembly-bottom.pdf"];
		expect(fourth.files.slice(-4)).toEqual(names.map(n => `${BOARD_PROJECT}/fab/A_1-2026-10-30/${n}`));
		const topSvg = fs.readFileSync(path.join(fab, "board-assembly-top.svg"), "utf8");
		const bottomSvg = fs.readFileSync(path.join(fab, "board-assembly-bottom.svg"), "utf8");
		expect(topSvg).toContain('<g id="hand-assembly"></g>');
		expect(topSvg).toContain("Hand assembly (assembly.hand): none on this side");
		// the 30 × 20 mm board at 4:1 (120 mm) centred on the 150 mm page: the top from x 15, the bottom mirrored (x 0..30 lands at 135..15), R1's courtyard highlighted
		expect(topSvg).toContain('<g id="board" transform="matrix(4 0 0 4 15.0000 5.0000)">');
		expect(bottomSvg).toContain('<g id="board" transform="matrix(-4 0 0 4 135.0000 5.0000)">');
		expect(bottomSvg).toMatch(/<path data-ref="R1" d="M[^"]+ Z" fill="#FF5A00"/);
		expect(bottomSvg).toContain("board: assembly drawing, bottom side, mirrored (seen from below)");
		expect(bottomSvg).toContain("R1 (1k): hand-soldered: test");
	}, 300_000);

	test("a board showing ${GIT_COMMIT}: the plots carry HEAD's short hash (-dirty with uncommitted changes) and the outputs go to a folder named after it; its gerbers refused outside git and while the project has uncommitted changes", async () => {
		await routedBoard();
		await edit([
			{ op: "set_text_variable", name: "GIT_COMMIT", value: "dev" },
			{ op: "add_board_text", text: "${GIT_COMMIT}", at: [24, 17.5], layer: "F.SilkS" },
		]);
		const silk = (file: string) =>
			fs
				.readFileSync(file, "utf8")
				.split("\n")
				.filter(l => !/CreationDate|^G04 Created by/.test(l))
				.join("\n");

		const noRepo = await runExport(root, { project: BOARD_PROJECT, outputs: ["gerbers"] }, undefined, NOW);
		expect(noRepo.refused).toEqual(["gerbers"]);
		expect(noRepo.text).toContain("REFUSED gerbers: the board is not ready for fabrication:\n- the board shows ${GIT_COMMIT}, but the project is in no git repository with a commit to fill it with");

		const git = (...args: string[]) => {
			const r = Bun.spawnSync(["git", "-C", root, "-c", "user.name=Test", "-c", "user.email=test@example.com", ...args], { stdout: "pipe", stderr: "pipe" });
			if (r.exitCode !== 0) throw new Error(`git ${args.join(" ")}: ${r.stderr.toString()}`);
			return r.stdout.toString().trim();
		};
		git("init", "-q");
		fs.writeFileSync(path.join(root, ".gitignore"), "fab/\n");
		git("add", "-A");
		git("commit", "-q", "-m", "board");
		const head = git("rev-parse", "--short=7", "HEAD");

		// an untracked file in the project: gerbers refused naming it, the STEP plotted with HEAD-dirty
		fs.writeFileSync(path.join(dir, "notes.txt"), "draft");
		const dirty = await runExport(root, { project: BOARD_PROJECT, outputs: ["gerbers", "step"] }, undefined, NOW);
		expect(dirty.refused).toEqual(["gerbers"]);
		expect(dirty.text).toContain(
			"REFUSED gerbers: the board is not ready for fabrication:\n- uncommitted changes in the project or its library (the board shows ${GIT_COMMIT}: commit them first): 1\n    - board/notes.txt",
		);
		expect(dirty.text).toContain(`\${GIT_COMMIT} in the plots: ${head}-dirty (HEAD with uncommitted changes in the project or its library).`);
		expect(dirty.files).toEqual([`${BOARD_PROJECT}/fab/${head}-dirty-2026-10-30/board.step`]);

		// committed: gerbers written, the silkscreen showing HEAD's hash exactly as a literal text would, not the project's "dev"
		git("add", "-A");
		git("commit", "-q", "-m", "notes");
		const head2 = git("rev-parse", "--short=7", "HEAD");
		const clean = await runExport(root, { project: BOARD_PROJECT, outputs: ["gerbers"] }, undefined, NOW);
		expect(clean.refused).toEqual([]);
		expect(clean.text).toContain(`\${GIT_COMMIT} in the plots: ${head2} (HEAD).`);
		expect(clean.text).toContain(`Fabrication outputs of ${BOARD_PROJECT}, commit ${head2}, in ${BOARD_PROJECT}/fab/${head2}-2026-10-30/`);
		const fab = path.join(dir, "fab", `${head2}-2026-10-30`);
		const plotted = silk(path.join(fab, "gerbers", "board-F_Silkscreen.gto"));
		const plot = async (name: string) => {
			const out = path.join(root, name);
			await pcbGerbers(path.join(dir, "board.kicad_pcb"), ["F.SilkS"], out, { cwd: dir, repoRoot: root });
			return silk(path.join(out, "board-F_Silkscreen.gto"));
		};
		const placeholder = await plot("dev-plot");
		await edit([
			{ op: "remove_board_item", text: "${GIT_COMMIT}" },
			{ op: "add_board_text", text: head2, at: [24, 17.5], layer: "F.SilkS" },
		]);
		expect(plotted).toBe(await plot("literal-plot"));
		expect(plotted).not.toBe(placeholder);

		// the working tree moved on from head2 (R1's value, the board's commit text): exported from head2 as committed,
		// the same silkscreen as head2's own export, R1 at its committed value, the working tree untouched but for fab/
		await edit([{ op: "set_fields", ref: "R1", fields: { Value: "2k2" } }]);
		const status = git("status", "--porcelain");
		const past = await runExport(root, { project: BOARD_PROJECT, outputs: ["gerbers", "assembly", "schematic"], commit: head2 }, undefined, NOW);
		expect(past.refused).toEqual([]);
		expect(past.text).toContain(`Fabrication outputs of ${BOARD_PROJECT}, commit ${head2}, in ${BOARD_PROJECT}/fab/${head2}-2026-10-30/`);
		expect(past.text).toContain(`From commit ${head2} ("${head2}"): the project, its library and the toolkit config as committed`);
		expect(past.text).toContain(`\${GIT_COMMIT} in the plots: ${head2} (${head2}, the commit exported).`);
		expect(silk(path.join(fab, "gerbers", "board-F_Silkscreen.gto"))).toBe(plotted);
		expect(fs.readFileSync(path.join(fab, "board-bom.csv"), "utf8")).toContain('"1k","R1"');
		expect(fs.readFileSync(path.join(fab, "board-schematic.pdf")).subarray(0, 5).toString()).toBe("%PDF-");
		expect(git("status", "--porcelain")).toBe(status);
		await expect(runExport(root, { project: BOARD_PROJECT, outputs: ["schematic"], commit: "nope" })).rejects.toThrow('"nope" is not a commit, branch or tag');
	}, 300_000);
});
