#!/usr/bin/env python3
"""Regenerates src/provider_icons/catalog.rs: every provider mark Desktop draws (@opencode/ui's
components/provider-icons/sprite.svg, the sheet its ProviderIcon uses), as Rune icons.

usage:
  tools/provider-icons.py <opencode>/packages/ui/src > src/provider_icons/catalog.rs
  tools/provider-icons.py --extra-json <opencode>/packages/ui/src > provider-icons.json

Rune's icons take one square viewBox from 0. Each mark is flattened here, so every one is a flat
list of shapes, each carrying its own paint: a viewBox that isn't square from 0 is centred in a
square one (as the browser's xMidYMid meet places it), group and transform are baked into the path
data (strokes scale with them), the paint a shape inherits is written on it, and clip paths are
dropped (every clip here holds its whole mark). A mark that names its own colours keeps them,
written as #rrggbb so Rune draws it in colour as Desktop does.

Path data is simplified with bounded sub-pixel tolerance (<= 0.1% of viewBox: flat cubics become
lines, collinear/micro polylines simplify with Douglas-Peucker, coordinates quantize adaptively to
the viewBox, and commands emit in compact SVG 2 form). Identical bodies (including identical shapes
whose source viewBoxes differed only by a uniform scale) share a single `static` `BODY_*` string.
"""
import json
import math
import re
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

SVG = "{http://www.w3.org/2000/svg}"
SHAPES = {"path", "rect", "circle", "ellipse", "line", "polygon", "polyline"}
# Paint read from each element; the ones that inherit pass down through groups and the symbol.
PAINT = ["fill", "fill-rule", "stroke", "stroke-width", "stroke-linecap", "stroke-linejoin"]
OWN = ["opacity", "fill-opacity", "stroke-opacity"]
NAMED = {"black": "#000000", "white": "#ffffff"}

# Core marks kept inline even under the `slim-web-icons` Cargo feature so Frame 0 renders with
# zero fetch; every remaining mark can be loaded lazily via `register_provider_icons_json`.
CORE_PROVIDERS = {
    "amazon-bedrock",
    "anthropic",
    "azure",
    "claude-agent",
    "deepseek",
    "github-copilot",
    "google",
    "groq",
    "mistral",
    "ollama-cloud",
    "openai",
    "opencode",
    "opencode-go",
    "openrouter",
    "synthetic",
    "xai",
}


def main():
    extra_json = "--extra-json" in sys.argv[1:]
    args = [a for a in sys.argv[1:] if a != "--extra-json"]
    if not args:
        raise SystemExit("usage: tools/provider-icons.py [--extra-json] <opencode>/packages/ui/src")

    sprite = ET.parse(Path(args[0]) / "components" / "provider-icons" / "sprite.svg").getroot()
    symbols = sorted(sprite.iter(SVG + "symbol"), key=lambda s: s.get("id"))

    entries = []
    for symbol in symbols:
        name = symbol.get("id")
        view, body = flatten(symbol)
        ident = re.sub(r"[^A-Z0-9]", "_", name.upper())
        if ident[0].isdigit():
            ident = "P" + ident
        entries.append({"name": name, "ident": ident, "view": view, "body": body, "core": name in CORE_PROVIDERS})

    canonicalize_scaled_duplicates(entries)

    # Group identical (view, body) pairs so duplicates share one `static` `BODY_*`.
    groups = {}
    for entry in entries:
        key = (fmt_view(entry["view"]), entry["body"])
        groups.setdefault(key, []).append(entry)

    core_shared = []
    extra_shared = []
    shared_for = {}
    for group in groups.values():
        if len(group) > 1:
            ranked = sorted(group, key=lambda e: (not e["core"], len(e["name"]), e["name"]))
            canonical = ranked[0]
            const_ident = "BODY_" + canonical["ident"]
            used_by_core = any(e["core"] for e in group)
            used_by_extra = any(not e["core"] for e in group)
            if used_by_core:
                core_shared.append((const_ident, canonical["body"], used_by_extra))
            else:
                extra_shared.append((const_ident, canonical["body"]))
            for entry in group:
                alias = None if entry["name"] == canonical["name"] else canonical["name"]
                shared_for[entry["name"]] = (const_ident, alias)

    core_shared.sort()
    extra_shared.sort()

    if extra_json:
        pack = {}
        for entry in entries:
            if entry["core"]:
                continue
            shared = shared_for.get(entry["name"])
            if shared and shared[1] is not None:
                pack[entry["name"]] = shared[1]
            else:
                pack[entry["name"]] = {"view": entry["view"], "body": entry["body"]}
        print(json.dumps(pack, separators=(",", ":")))
        return

    core_entries = [e for e in entries if e["core"]]
    extra_entries = [e for e in entries if not e["core"]]

    def fmt_static(entry, vis=""):
        shared = shared_for.get(entry["name"])
        body_expr = shared[0] if shared else f'r##"{entry["body"]}"##'
        prefix = f"{vis} " if vis else ""
        return f'{prefix}static {entry["ident"]}: Icon = Icon {{ name: "{entry["name"]}", view: {fmt_view(entry["view"])}, body: {body_expr} }};'

    print("//! Generated by tools/provider-icons.py from @opencode/ui's provider marks. Do not edit.")
    print("use rune::Icon;")
    print()
    if core_shared or extra_shared:
        print("/// Pins shared icon body bytes in a single `static` so `Icon` statics placed in different")
        print("/// codegen units (`codegen-units > 1`) resolve to the exact same byte address.")
        if not core_shared:
            print('#[cfg(not(feature = "slim-web-icons"))]')
        print("macro_rules! static_body {")
        print("    ($name:ident, $lit:literal) => {")
        print("        static $name: &str = {")
        print("            static BYTES: [u8; $lit.len()] = *$lit;")
        print("            match core::str::from_utf8(&BYTES) {")
        print("                Ok(s) => s,")
        print('                Err(_) => panic!("invalid UTF-8 in static provider icon body"),')
        print("            }")
        print("        };")
        print("    };")
        print("}")
    for const_ident, body, _ in core_shared:
        print(f'static_body!({const_ident}, br##"{body}"##);')
    if core_shared or extra_shared:
        print()
    for entry in core_entries:
        vis = "pub(super)" if entry["name"] == "synthetic" else ""
        print(fmt_static(entry, vis))
    print()
    print('#[cfg(feature = "slim-web-icons")]')
    print("pub(super) fn inline_named(id: &str) -> Option<&'static Icon> {")
    print("    Some(match id {")
    for entry in core_entries:
        print(f'        "{entry["name"]}" => &{entry["ident"]},')
    print("        _ => return None,")
    print("    })")
    print("}")
    print()
    print('#[cfg(feature = "slim-web-icons")]')
    print("pub(super) const NAMES: &[&str] = &[")
    for entry in core_entries:
        print(f'    "{entry["name"]}",')
    print("];")
    print()
    print('#[cfg(not(feature = "slim-web-icons"))]')
    print("mod full {")
    super_imports = sorted(
        [c for c, _, used_by_extra in core_shared if used_by_extra] + [e["ident"] for e in core_entries]
    )
    print(f"    use super::{{{', '.join(super_imports)}}};")
    print("    use rune::Icon;")
    print()
    for const_ident, body in extra_shared:
        print(f'    static_body!({const_ident}, br##"{body}"##);')
    if extra_shared:
        print()
    for entry in extra_entries:
        print("    " + fmt_static(entry))
    print()
    print("    pub(in crate::provider_icons) fn inline_named(id: &str) -> Option<&'static Icon> {")
    print("        Some(match id {")
    for entry in entries:
        print(f'            "{entry["name"]}" => &{entry["ident"]},')
    print("            _ => return None,")
    print("        })")
    print("    }")
    print()
    print("    pub(in crate::provider_icons) const NAMES: &[&str] = &[")
    for entry in entries:
        print(f'        "{entry["name"]}",')
    print("    ];")
    print()
    print("    #[cfg(test)]")
    print("    pub(in crate::provider_icons) static EXTRA_ICONS: &[(&Icon, Option<&str>)] = &[")
    extra_rows = []
    for entry in extra_entries:
        shared = shared_for.get(entry["name"])
        alias_val = shared[1] if (shared and shared[1] is not None) else None
        extra_rows.append((entry["name"], alias_val))
        alias = f'Some("{alias_val}")' if alias_val is not None else "None"
        print(f'        (&{entry["ident"]}, {alias}),')
    print("    ];")
    print()
    for line in emit_packed_extra_tables(extra_rows):
        print(line)
    print("}")
    print()
    print('#[cfg(all(test, not(feature = "slim-web-icons")))]')
    print("pub(super) use full::EXTRA_ICONS;")
    print('#[cfg(not(feature = "slim-web-icons"))]')
    print("pub(super) use full::{EXTRA_ALIAS_KEYS, EXTRA_ALIAS_OFFS, EXTRA_KEYS, EXTRA_OFFS, NAMES, inline_named};")


def canonicalize_scaled_duplicates(entries):
    """If two single-path filled marks differ only by uniform viewBox scaling (e.g. kimi-for-coding
    at viewBox 24 vs moonshotai at viewBox 40), reuse the larger viewBox's canonical path."""
    by_skel = {}
    for entry in entries:
        if "stroke=" in entry["body"] or entry["body"].count("<path ") != 1:
            continue
        skel = re.sub(r"-?(?:\d*\.\d+|\d+)", "#", entry["body"])
        by_skel.setdefault(skel, []).append(entry)

    for group in by_skel.values():
        if len(group) < 2:
            continue
        # Prefer the largest viewBox as reference.
        group.sort(key=lambda e: (-e["view"], e["name"]))
        ref = group[0]
        ref_nums = [float(x) / ref["view"] for x in NUMBER.findall(ref["body"])]
        for other in group[1:]:
            if other["view"] == ref["view"]:
                continue
            nums = [float(x) / other["view"] for x in NUMBER.findall(other["body"])]
            if len(nums) == len(ref_nums) and all(abs(a - b) <= 2e-3 for a, b in zip(ref_nums, nums)):
                other["view"] = ref["view"]
                other["body"] = ref["body"]


def flatten(symbol):
    x, y, w, h = [float(v) for v in symbol.get("viewBox").replace(",", " ").split()]
    side = max(w, h)
    start = (1.0, 0.0, 0.0, 1.0, (side - w) / 2 - x, (side - h) / 2 - y)
    out = []
    walk(symbol, start, {k: v for k in PAINT if (v := symbol.get(k)) not in (None, "inherit")}, out, side)
    return side, "".join(out)


def walk(node, m, inherited, out, view):
    for child in node:
        tag = child.tag.replace(SVG, "")
        if tag in ("defs", "clipPath", "mask", "title", "desc"):
            continue
        here = mul(m, parse_transform(child.get("transform", "")))
        paint = dict(inherited)
        for k in PAINT:
            v = child.get(k)
            if v is not None and v != "inherit":
                paint[k] = v
        if tag == "g":
            walk(child, here, paint, out, view)
        elif tag in SHAPES:
            out.append(shape(tag, child, here, paint, view))
        else:
            raise SystemExit(f"unhandled <{tag}>")


def shape(tag, el, m, paint, view):
    d = shape_path(tag, el)
    if m != IDENTITY:
        d = transform_path(d, m)
    d = optimize_path(d, view)
    attrs = [("d", d)]
    fill = paint.get("fill", "currentColor")
    stroke = paint.get("stroke", "none")
    attrs.append(("fill", colour(fill)))
    if paint.get("fill-rule") and fill != "none":
        attrs.append(("fill-rule", paint["fill-rule"]))
    if stroke != "none":
        attrs.append(("stroke", colour(stroke)))
        width = float(paint.get("stroke-width", "1").replace("px", "")) * scale_of(m)
        attrs.append(("stroke-width", num(width)))
        for k in ("stroke-linecap", "stroke-linejoin"):
            if paint.get(k):
                attrs.append((k, paint[k]))
    for k in OWN:
        if el.get(k) is not None:
            attrs.append((k, el.get(k)))
    return "<path " + " ".join(f'{k}="{v}"' for k, v in attrs) + "/>"


def decimals_for_view(view):
    return 2 if view <= 25.0 else (1 if view <= 250.0 else 0)


def optimize_path(d, view):
    ops = to_abs_ops(d)
    tol = view * 0.001
    ops = simplify_ops(ops, tol, tol)
    return serialize_compact(ops, decimals_for_view(view), view)


def to_abs_ops(d):
    ops = []
    cx = cy = sx = sy = 0.0
    last_type = None
    last_ctrl = None
    for cmd, args in commands(d):
        rel, up = cmd.islower(), cmd.upper()
        if up == "Z":
            ops.append(("Z",))
            cx, cy = sx, sy
            last_type = last_ctrl = None
            continue
        size = {"M": 2, "L": 2, "H": 1, "V": 1, "C": 6, "S": 4, "Q": 4, "T": 2, "A": 7}[up]
        for i in range(0, len(args), size):
            a = args[i:i + size]
            ox, oy = (cx, cy) if rel else (0.0, 0.0)
            if up == "M":
                nx, ny = a[0] + ox, a[1] + oy
                if i == 0:
                    ops.append(("M", nx, ny))
                    sx, sy = nx, ny
                else:
                    ops.append(("L", nx, ny))
                cx, cy = nx, ny
                last_type = last_ctrl = None
            elif up == "L":
                nx, ny = a[0] + ox, a[1] + oy
                ops.append(("L", nx, ny))
                cx, cy = nx, ny
                last_type = last_ctrl = None
            elif up == "H":
                nx = a[0] + ox
                ops.append(("L", nx, cy))
                cx = nx
                last_type = last_ctrl = None
            elif up == "V":
                ny = a[0] + oy
                ops.append(("L", cx, ny))
                cy = ny
                last_type = last_ctrl = None
            elif up == "C":
                x1, y1 = a[0] + ox, a[1] + oy
                x2, y2 = a[2] + ox, a[3] + oy
                nx, ny = a[4] + ox, a[5] + oy
                ops.append(("C", x1, y1, x2, y2, nx, ny))
                last_type, last_ctrl = "C", (x2, y2)
                cx, cy = nx, ny
            elif up == "S":
                x1, y1 = (2 * cx - last_ctrl[0], 2 * cy - last_ctrl[1]) if last_type == "C" else (cx, cy)
                x2, y2 = a[0] + ox, a[1] + oy
                nx, ny = a[2] + ox, a[3] + oy
                ops.append(("C", x1, y1, x2, y2, nx, ny))
                last_type, last_ctrl = "C", (x2, y2)
                cx, cy = nx, ny
            elif up == "Q":
                x1, y1 = a[0] + ox, a[1] + oy
                nx, ny = a[2] + ox, a[3] + oy
                ops.append(("Q", x1, y1, nx, ny))
                last_type, last_ctrl = "Q", (x1, y1)
                cx, cy = nx, ny
            elif up == "T":
                x1, y1 = (2 * cx - last_ctrl[0], 2 * cy - last_ctrl[1]) if last_type == "Q" else (cx, cy)
                nx, ny = a[0] + ox, a[1] + oy
                ops.append(("Q", x1, y1, nx, ny))
                last_type, last_ctrl = "Q", (x1, y1)
                cx, cy = nx, ny
            elif up == "A":
                nx, ny = a[5] + ox, a[6] + oy
                ops.append(("A", a[0], a[1], a[2], int(a[3]), int(a[4]), nx, ny))
                cx, cy = nx, ny
                last_type = last_ctrl = None
    return ops


def pt_seg_dist(px, py, ax, ay, bx, by):
    dx, dy = bx - ax, by - ay
    len2 = dx * dx + dy * dy
    if len2 < 1e-18:
        return math.hypot(px - ax, py - ay)
    t = max(0.0, min(1.0, ((px - ax) * dx + (py - ay) * dy) / len2))
    return math.hypot(px - (ax + t * dx), py - (ay + t * dy))


def cubic_chord_error(x0, y0, x1, y1, x2, y2, x3, y3):
    worst = 0.0
    for k in range(1, 8):
        t = k / 8.0
        u = 1.0 - t
        bx = u * u * u * x0 + 3 * u * u * t * x1 + 3 * u * t * t * x2 + t * t * t * x3
        by = u * u * u * y0 + 3 * u * u * t * y1 + 3 * u * t * t * y2 + t * t * t * y3
        worst = max(worst, pt_seg_dist(bx, by, x0, y0, x3, y3))
    return worst


def dp_simplify(pts, tol):
    if len(pts) <= 2:
        return pts
    ax, ay = pts[0]
    bx, by = pts[-1]
    best_d, best_i = -1.0, 0
    for i in range(1, len(pts) - 1):
        d = pt_seg_dist(pts[i][0], pts[i][1], ax, ay, bx, by)
        if d > best_d:
            best_d, best_i = d, i
    if best_d > tol:
        return dp_simplify(pts[:best_i + 1], tol)[:-1] + dp_simplify(pts[best_i:], tol)
    return [pts[0], pts[-1]]


def simplify_ops(ops, flat_tol, dp_tol):
    step1 = []
    cx = cy = sx = sy = 0.0
    for op in ops:
        kind = op[0]
        if kind == "M":
            step1.append(op)
            cx = sx = op[1]
            cy = sy = op[2]
        elif kind == "Z":
            step1.append(op)
            cx, cy = sx, sy
        elif kind == "C":
            _, x1, y1, x2, y2, nx, ny = op
            if cubic_chord_error(cx, cy, x1, y1, x2, y2, nx, ny) <= flat_tol:
                if math.hypot(nx - cx, ny - cy) > 1e-9:
                    step1.append(("L", nx, ny))
            else:
                step1.append(op)
            cx, cy = nx, ny
        elif kind == "L":
            if math.hypot(op[1] - cx, op[2] - cy) > 1e-9:
                step1.append(op)
            cx, cy = op[1], op[2]
        else:
            step1.append(op)
            cx, cy = op[-2], op[-1]

    step2 = []
    cx = cy = sx = sy = 0.0
    i = 0
    while i < len(step1):
        op = step1[i]
        if op[0] == "L":
            pts = [(cx, cy)]
            while i < len(step1) and step1[i][0] == "L":
                pts.append((step1[i][1], step1[i][2]))
                cx, cy = step1[i][1], step1[i][2]
                i += 1
            for px, py in dp_simplify(pts, dp_tol)[1:]:
                step2.append(("L", px, py))
        else:
            step2.append(op)
            if op[0] == "M":
                cx = sx = op[1]
                cy = sy = op[2]
            elif op[0] == "Z":
                cx, cy = sx, sy
            else:
                cx, cy = op[-2], op[-1]
            i += 1
    return step2


def fmt_compact(v, decimals):
    r = round(v, decimals)
    if r == 0.0:
        return "0"
    if decimals == 0:
        return str(int(r))
    s = f"{r:.{decimals}f}".rstrip("0").rstrip(".")
    if s in ("-0", ""):
        return "0"
    if s.startswith("0."):
        return s[1:]
    if s.startswith("-0."):
        return "-" + s[2:]
    return s


def join_tokens(tokens):
    out = []
    prev_dot = False
    for idx, tok in enumerate(tokens):
        if idx > 0 and not (tok.startswith("-") or (tok.startswith(".") and prev_dot)):
            out.append(" ")
        out.append(tok)
        prev_dot = "." in tok
    return "".join(out)


def serialize_compact(ops, decimals, view):
    q = lambda v: 0.0 if round(v, decimals) == 0.0 else round(v, decimals)
    arc_dec = max(decimals, 2 if view <= 40.0 else 1)
    smooth_tol = 0.5 / (10 ** decimals) + 1e-6

    cx = cy = sx = sy = 0.0
    last_curve = None
    last_ctrl = None
    prev_cmd = ""
    out = []

    def last_token_has_dot():
        joined = "".join(out[-2:])
        k = len(joined) - 1
        while k >= 0 and joined[k] in "0123456789.":
            k -= 1
        return "." in joined[k + 1:]

    def can_omit(cmd):
        return cmd == prev_cmd and cmd not in ("M", "m", "Z")

    def cand_len(cmd, arg_strs):
        body = join_tokens(arg_strs)
        if can_omit(cmd):
            sep = 0 if (body.startswith("-") or (body.startswith(".") and last_token_has_dot())) else 1
            return sep + len(body)
        return 1 + len(body)

    def emit(cmd, arg_strs):
        nonlocal prev_cmd
        body = join_tokens(arg_strs)
        if can_omit(cmd):
            if not (body.startswith("-") or (body.startswith(".") and last_token_has_dot())):
                out.append(" ")
            out.append(body)
        else:
            out.append(cmd + body)
            prev_cmd = "L" if cmd == "M" else ("l" if cmd == "m" else cmd)

    def emit_best(cands):
        best = min(cands, key=lambda c: cand_len(c[0], c[1]))
        emit(best[0], best[1])

    for idx, op in enumerate(ops):
        kind = op[0]
        if kind == "M":
            nx, ny = q(op[1]), q(op[2])
            cands = [("M", [fmt_compact(nx, decimals), fmt_compact(ny, decimals)])]
            if idx > 0:
                cands.append(("m", [fmt_compact(q(nx - cx), decimals), fmt_compact(q(ny - cy), decimals)]))
            emit_best(cands)
            cx = sx = nx
            cy = sy = ny
            last_curve = last_ctrl = None
        elif kind == "Z":
            emit("Z", [])
            cx, cy = sx, sy
            last_curve = last_ctrl = None
        elif kind == "L":
            nx, ny = q(op[1]), q(op[2])
            if nx == cx and ny == cy:
                continue
            if idx + 1 < len(ops) and ops[idx + 1][0] == "Z" and nx == sx and ny == sy:
                continue
            if ny == cy:
                cands = [("H", [fmt_compact(nx, decimals)]), ("h", [fmt_compact(q(nx - cx), decimals)])]
            elif nx == cx:
                cands = [("V", [fmt_compact(ny, decimals)]), ("v", [fmt_compact(q(ny - cy), decimals)])]
            else:
                cands = [
                    ("L", [fmt_compact(nx, decimals), fmt_compact(ny, decimals)]),
                    ("l", [fmt_compact(q(nx - cx), decimals), fmt_compact(q(ny - cy), decimals)]),
                ]
            emit_best(cands)
            cx, cy = nx, ny
            last_curve = last_ctrl = None
        elif kind == "C":
            x1, y1, x2, y2, nx, ny = (q(v) for v in op[1:])
            if nx == cx and ny == cy and x1 == cx and y1 == cy and x2 == cx and y2 == cy:
                continue
            rx1, ry1 = (q(2 * cx - last_ctrl[0]), q(2 * cy - last_ctrl[1])) if last_curve == "C" else (cx, cy)
            cands = []
            if abs(x1 - rx1) <= smooth_tol and abs(y1 - ry1) <= smooth_tol:
                cands.append(("S", [fmt_compact(v, decimals) for v in (x2, y2, nx, ny)]))
                cands.append(("s", [fmt_compact(q(v), decimals) for v in (x2 - cx, y2 - cy, nx - cx, ny - cy)]))
            cands.append(("C", [fmt_compact(v, decimals) for v in (x1, y1, x2, y2, nx, ny)]))
            cands.append(
                ("c", [fmt_compact(q(v), decimals) for v in (x1 - cx, y1 - cy, x2 - cx, y2 - cy, nx - cx, ny - cy)])
            )
            emit_best(cands)
            last_curve, last_ctrl = "C", (x2, y2)
            cx, cy = nx, ny
        elif kind == "Q":
            x1, y1, nx, ny = (q(v) for v in op[1:])
            cands = [
                ("Q", [fmt_compact(v, decimals) for v in (x1, y1, nx, ny)]),
                ("q", [fmt_compact(q(v), decimals) for v in (x1 - cx, y1 - cy, nx - cx, ny - cy)]),
            ]
            emit_best(cands)
            last_curve, last_ctrl = "Q", (x1, y1)
            cx, cy = nx, ny
        elif kind == "A":
            _, rx, ry, rot, large, sweep, ax, ay = op
            nx, ny = q(ax), q(ay)
            emit(
                "A",
                [
                    fmt_compact(rx, arc_dec),
                    fmt_compact(ry, arc_dec),
                    fmt_compact(rot, arc_dec),
                    str(int(bool(large))),
                    str(int(bool(sweep))),
                    fmt_compact(nx, decimals),
                    fmt_compact(ny, decimals),
                ],
            )
            cx, cy = nx, ny
            last_curve = last_ctrl = None
    return "".join(out)


def colour(v):
    v = v.strip()
    if v in NAMED:
        return NAMED[v]
    rgb = re.fullmatch(r"rgb\((\d+),\s*(\d+),\s*(\d+)\)", v)
    if rgb:
        return "#" + "".join(f"{int(c):02x}" for c in rgb.groups())
    if v.startswith("#") and len(v) == 4:
        return "#" + "".join(c * 2 for c in v[1:]).lower()
    return v.lower() if v.startswith("#") else v


def shape_path(tag, el):
    n = lambda k: float((el.get(k) or "0").replace("px", ""))
    if tag == "path":
        return el.get("d")
    if tag == "rect":
        x, y, w, h = n("x"), n("y"), n("width"), n("height")
        rx = el.get("rx") or el.get("ry")
        r = min(float(rx), w / 2, h / 2) if rx else 0.0
        if r <= 0:
            return f"M{num(x)} {num(y)}H{num(x + w)}V{num(y + h)}H{num(x)}Z"
        return (
            f"M{num(x + r)} {num(y)}H{num(x + w - r)}A{num(r)} {num(r)} 0 0 1 {num(x + w)} {num(y + r)}"
            f"V{num(y + h - r)}A{num(r)} {num(r)} 0 0 1 {num(x + w - r)} {num(y + h)}H{num(x + r)}"
            f"A{num(r)} {num(r)} 0 0 1 {num(x)} {num(y + h - r)}V{num(y + r)}A{num(r)} {num(r)} 0 0 1 {num(x + r)} {num(y)}Z"
        )
    if tag in ("circle", "ellipse"):
        cx, cy = n("cx"), n("cy")
        rx, ry = (n("r"), n("r")) if tag == "circle" else (n("rx"), n("ry"))
        return f"M{num(cx - rx)} {num(cy)}A{num(rx)} {num(ry)} 0 1 0 {num(cx + rx)} {num(cy)}A{num(rx)} {num(ry)} 0 1 0 {num(cx - rx)} {num(cy)}Z"
    if tag == "line":
        return f"M{num(n('x1'))} {num(n('y1'))}L{num(n('x2'))} {num(n('y2'))}"
    pts = [float(v) for v in re.split(r"[\s,]+", el.get("points").strip())]
    d = "M" + " ".join(num(v) for v in pts[:2]) + "L" + " ".join(num(v) for v in pts[2:])
    return d + ("Z" if tag == "polygon" else "")


IDENTITY = (1.0, 0.0, 0.0, 1.0, 0.0, 0.0)


def mul(a, b):
    return (
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    )


def parse_transform(t):
    m = IDENTITY
    for op, args in re.findall(r"(\w+)\s*\(([^)]*)\)", t):
        v = [float(a) for a in re.split(r"[\s,]+", args.strip()) if a]
        if op == "translate":
            step = (1, 0, 0, 1, v[0], v[1] if len(v) > 1 else 0)
        elif op == "scale":
            step = (v[0], 0, 0, v[1] if len(v) > 1 else v[0], 0, 0)
        elif op == "rotate":
            a = math.radians(v[0])
            step = (math.cos(a), math.sin(a), -math.sin(a), math.cos(a), 0, 0)
            if len(v) == 3:
                step = mul(mul((1, 0, 0, 1, v[1], v[2]), step), (1, 0, 0, 1, -v[1], -v[2]))
        elif op == "matrix":
            step = tuple(v)
        else:
            raise SystemExit(f"unhandled transform {op}")
        m = mul(m, step)
    return tuple(float(c) for c in m)


def scale_of(m):
    return math.sqrt(abs(m[0] * m[3] - m[1] * m[2]))


def transform_path(d, m):
    """`d` with every point through `m`, a similarity (uniform scale, turn, shift), in absolute
    commands; arcs keep their shape as such a transform keeps circles circles."""
    if abs(m[0] - m[3]) > 1e-6 or abs(m[1] + m[2]) > 1e-6:
        raise SystemExit(f"transform {m} is not a similarity")
    s, turn = scale_of(m), math.degrees(math.atan2(m[1], m[0]))
    pt = lambda x, y: (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
    out, cur, start = [], (0.0, 0.0), (0.0, 0.0)
    for cmd, args in commands(d):
        rel, up = cmd.islower(), cmd.upper()
        if up == "Z":
            out.append("Z")
            cur = start
            continue
        size = {"M": 2, "L": 2, "H": 1, "V": 1, "C": 6, "S": 4, "Q": 4, "T": 2, "A": 7}[up]
        for i in range(0, len(args), size):
            a = args[i:i + size]
            ox, oy = cur if rel else (0.0, 0.0)
            if up == "H":
                up_, pts = "L", [(a[0] + (cur[0] if rel else 0), cur[1])]
            elif up == "V":
                up_, pts = "L", [(cur[0], a[0] + (cur[1] if rel else 0))]
            elif up == "A":
                end = (a[5] + ox, a[6] + oy)
                p = pt(*end)
                out.append(f"A{num(a[0] * s)} {num(a[1] * s)} {num(a[2] + turn)} {int(a[3])} {int(a[4])} {num(p[0])} {num(p[1])}")
                cur = end
                continue
            else:
                up_, pts = up, [(a[j] + ox, a[j + 1] + oy) for j in range(0, size, 2)]
            if up == "M" and i > 0:
                up_ = "L"
            out.append(up_ + " ".join(f"{num(px)} {num(py)}" for px, py in map(lambda q: pt(*q), pts)))
            cur = pts[-1]
            if up == "M" and i == 0:
                start = cur
    return "".join(out)


NUMBER = re.compile(r"[-+]?(?:\d*\.\d+|\d+\.?)(?:[eE][-+]?\d+)?")


def commands(d):
    """`d`'s commands and their numbers. An arc's two flags are one character each, as they may
    run into what follows them ("a1 1 0 01.5.5")."""
    out, i = [], 0
    while i < len(d):
        c = d[i]
        if c.isalpha():
            out.append((c, []))
            i += 1
        elif c in " ,\t\r\n":
            i += 1
        else:
            cmd, args = out[-1]
            if cmd in "Aa" and len(args) % 7 in (3, 4):
                args.append(float(c))
                i += 1
                continue
            m = NUMBER.match(d, i)
            args.append(float(m.group()))
            i = m.end()
    return out


def num(v):
    s = f"{v:.4f}".rstrip("0").rstrip(".")
    return "0" if s in ("-0", "") else s


def fmt_view(v):
    return f"{v:.6f}".rstrip("0") if v != int(v) else f"{v:.1f}"


def escape_rust_byte_chunk(chunk):
    out = []
    for i, b in enumerate(chunk):
        if b == 0x5C:
            out.append("\\\\")
        elif b == 0x22:
            out.append('\\"')
        elif b == 0x0A:
            out.append("\\n")
        elif b == 0x0D:
            out.append("\\r")
        elif b == 0x09:
            out.append("\\t")
        elif b == 0x00:
            out.append("\\0")
        elif b == 0x20 and i == 0:
            out.append("\\x20")
        elif 0x20 <= b <= 0x7E:
            out.append(chr(b))
        else:
            out.append(f"\\x{b:02x}")
    return "".join(out)


def pack_strings(strings):
    buf = bytearray()
    offs = [0]
    for s in strings:
        if s is not None:
            buf.extend(s.encode("utf-8"))
        assert len(buf) <= 0xFFFE, f"packed string pool exceeds u16 range: {len(buf)}"
        offs.append(len(buf))
    return bytes(buf), offs


def wrap_items(items, per_line, indent):
    return [f"{indent}{', '.join(items[i : i + per_line])}," for i in range(0, len(items), per_line)]


def format_packed_bytes(vis, name, blob, indent="    ", chunk_size=64):
    if not blob:
        return [f'{indent}{vis} static {name}: [u8; 0] = *b"";']
    lines = [f'{indent}{vis} static {name}: [u8; {len(blob)}] = *b"\\']
    for off in range(0, len(blob), chunk_size):
        lines.append(f"{indent}    {escape_rust_byte_chunk(blob[off : off + chunk_size])}\\")
    lines.append(f'{indent}";')
    return lines


def format_packed_u16(vis, name, values, indent="    ", per_line=16):
    for v in values:
        assert 0 <= v <= 0xFFFE, f"{name} value out of u16 range: {v}"
    lines = [f"{indent}{vis} static {name}: [u16; {len(values)}] = ["]
    lines.extend(wrap_items([str(v) for v in values], per_line, indent + "    "))
    lines.append(f"{indent}];")
    return lines


def emit_packed_extra_tables(extra_rows):
    vis = "pub(in crate::provider_icons)"
    names = []
    aliases = []
    for name, alias in extra_rows:
        assert name, "provider icon id must be non-empty"
        if alias is not None:
            assert alias != "", f"provider icon {name!r} has empty alias (collides with None sentinel)"
        names.append(name)
        aliases.append(alias)
    key_blob, key_offs = pack_strings(names)
    alias_blob, alias_offs = pack_strings(aliases)
    lines = []
    lines.append("    /// Concatenated UTF-8 provider IDs for `EXTRA_ICONS`, indexed by `EXTRA_OFFS`.")
    lines.extend(format_packed_bytes(vis, "EXTRA_KEYS", key_blob))
    lines.append("")
    lines.append("    /// Byte offsets into `EXTRA_KEYS` (`EXTRA_KEYS[offs[i]..offs[i + 1]]`).")
    lines.extend(format_packed_u16(vis, "EXTRA_OFFS", key_offs))
    lines.append("")
    lines.append("    /// Concatenated UTF-8 alias targets for `EXTRA_ICONS`, indexed by `EXTRA_ALIAS_OFFS`.")
    lines.extend(format_packed_bytes(vis, "EXTRA_ALIAS_KEYS", alias_blob))
    lines.append("")
    lines.append("    /// Byte offsets into `EXTRA_ALIAS_KEYS`; `offs[i] == offs[i + 1]` encodes `None`.")
    lines.extend(format_packed_u16(vis, "EXTRA_ALIAS_OFFS", alias_offs))
    return lines


if __name__ == "__main__":
    main()
