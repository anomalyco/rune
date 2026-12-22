#!/usr/bin/env python3
"""Regenerates src/tree_icons/catalog.rs: the "complete" file icon set of @pierre/trees, which
Desktop's file trees and file lists draw (gui-plugins `pierre-tree.tsx`, `list.tsx`), with its file
name and extension tokens and each token's light and dark colour.

usage: tools/tree-icons.py <opencode>/node_modules/@pierre/trees/dist > src/tree_icons/catalog.rs

Run `bun install` in the opencode checkout first. The icons are monochrome (`currentColor` with
`opacity` layers). Next.js's fading stroke is a gradient, which a monochrome icon draws solid.
"""
import re
import sys
from pathlib import Path

_ARITY = {
    "M": 2, "m": 2, "L": 2, "l": 2, "H": 1, "h": 1, "V": 1, "v": 1,
    "C": 6, "c": 6, "S": 4, "s": 4, "Q": 4, "q": 4, "T": 2, "t": 2,
    "A": 7, "a": 7, "Z": 0, "z": 0,
}
_PATH_TAG_RE = re.compile(r"<path\b[^>]*>")
_D_ATTR_RE = re.compile(r'\bd="([^"]*)"')


def _pack_arc_flags_d(d):
    """Removes redundant separators after 1-bit arc flags (`A`/`a`), leaving every numeric token
    verbatim. Supported by `rune_shape::parse_svg_path`, `rune_svg::parse_path_d`, and SVG 2."""
    out = []
    i, n = 0, len(d)
    cmd = ""

    def read_ws():
        nonlocal i
        start = i
        while i < n and d[i] in " \t\n\r\x0c":
            i += 1
        return d[start:i]

    def read_cws():
        nonlocal i
        start = i
        read_ws()
        if i < n and d[i] == ",":
            i += 1
            read_ws()
        return d[start:i]

    def read_num():
        nonlocal i
        start = i
        if i < n and d[i] in "+-":
            i += 1
        digits = 0
        while i < n and "0" <= d[i] <= "9":
            i += 1
            digits += 1
        if i < n and d[i] == ".":
            i += 1
            while i < n and "0" <= d[i] <= "9":
                i += 1
                digits += 1
        if digits == 0:
            raise ValueError(f"expected number at offset {i}")
        if i < n and d[i] in "eE":
            mark = i
            i += 1
            if i < n and d[i] in "+-":
                i += 1
            ed = 0
            while i < n and "0" <= d[i] <= "9":
                i += 1
                ed += 1
            if ed == 0:
                i = mark
        return d[start:i]

    out.append(read_ws())
    while i < n:
        c = d[i]
        if c.isalpha():
            cmd = c
            out.append(c)
            i += 1
            out.append(read_ws())
        elif cmd in ("", "Z", "z"):
            raise ValueError(f"unexpected {c!r} at offset {i}")
        if cmd in "Aa":
            for j in range(7):
                if j in (3, 4):
                    if i >= n or d[i] not in "01":
                        raise ValueError(f"expected arc flag at offset {i}")
                    out.append(d[i])
                    i += 1
                    read_cws()  # drop separator immediately after 1-bit arc flag
                else:
                    out.append(read_num())
                    out.append(read_cws())
        else:
            for _ in range(_ARITY[cmd]):
                out.append(read_num())
                out.append(read_cws())
        if cmd == "M":
            cmd = "L"
        elif cmd == "m":
            cmd = "l"
        out.append(read_cws())
    return "".join(out)


def pack_arc_flags(body):
    return _PATH_TAG_RE.sub(
        lambda m: _D_ATTR_RE.sub(lambda dm: f'd="{_pack_arc_flags_d(dm.group(1))}"', m.group(0), count=1),
        body,
    )


def main():
    dist = Path(sys.argv[1])
    js = (dist / "builtInIcons.js").read_text()
    css = (dist / "style.js").read_text()

    symbols = {}
    for name, view, body in re.findall(r'<symbol id="([^"]+)" viewBox="0 0 (\d+) \d+">(.*?)</symbol>', js, re.S):
        body = re.sub(r'\s(class)="[^"]*"', "", body)
        body = re.sub(r"\s+", " ", body).strip()
        body = re.sub(r">\s+<", "><", body).replace('"currentcolor"', '"currentColor"')
        body = pack_arc_flags(body)
        symbols[name] = (int(view), body)


    def table(name):
        body = re.search(r"const " + name + r" = \{(.*?)\n\};", js, re.S).group(1)
        pairs = re.findall(r'^\s*(?:"([^"]+)"|([\w$-]+)):\s*"([\w-]+)"', body, re.M)
        # Pierre lower-cases names and suffixes before it looks them up, so upper-case keys never match.
        return [(q or b, v) for q, b, v in pairs if (q or b) == (q or b).lower()]


    names, extensions, overrides = table("BUILT_IN_FILE_NAME_TOKENS"), table("BUILT_IN_FILE_EXTENSION_TOKENS"), table("COMPLETE_EXTENSION_OVERRIDES")
    palette = {k: (light, dark) for k, light, dark in re.findall(r"--trees-icon-(\w+): light-dark\((#\w+), (#\w+)\)", css)}
    tints = {t: palette[c] for t, c in re.findall(r"--trees-file-icon-color-([\w-]+): var\(--trees-file-icon-[\w-]+, var\(--trees-icon-(\w+)\)\)", css)}

    tokens = sorted({t for _, t in names + extensions + overrides} | {"default"})
    for t in tokens:
        assert f"file-tree-builtin-{t}" in symbols, f"no icon for token {t}"


    def ident(name):
        return re.sub(r"[^A-Z0-9]", "_", name.upper())


    def hex_rgb(value):
        assert value.startswith("#"), f"unsupported tint {value!r}"
        digits = value[1:].lower()
        if len(digits) == 3:
            digits = "".join(c * 2 for c in digits)
        assert len(digits) == 6 and all(c in "0123456789abcdef" for c in digits), f"unsupported tint {value!r}"
        return f"0x{digits}"


    # Group identical SVG bodies so duplicate icons share one `static` `BODY_*`.
    body_groups = {}
    for t in tokens:
        body_groups.setdefault(symbols[f"file-tree-builtin-{t}"][1], []).append(t)

    shared_bodies = []
    shared_for = {}
    for body, group in body_groups.items():
        if len(group) > 1:
            canonical = sorted(group, key=lambda t: (len(t), t))[0]
            body_ident = "BODY_" + ident(canonical)
            assert '"##' not in body, f"shared body {body_ident} contains closing raw byte delimiter"
            shared_bodies.append((body_ident, body))
            for t in group:
                shared_for[t] = body_ident
    shared_bodies.sort()

    print("//! Generated by tools/tree-icons.py from @pierre/trees's complete icon set. Do not edit.")
    print("use rune::Icon;")
    print()
    if shared_bodies:
        print("/// Pins shared icon body bytes in a single `static` so `Icon` statics placed in different")
        print("/// codegen units (`codegen-units > 1`) resolve to the exact same byte address.")
        print("macro_rules! static_body {")
        print("    ($name:ident, $lit:literal) => {")
        print("        static $name: &str = {")
        print("            static BYTES: [u8; $lit.len()] = *$lit;")
        print("            match core::str::from_utf8(&BYTES) {")
        print("                Ok(s) => s,")
        print('                Err(_) => panic!("invalid UTF-8 in static tree icon body"),')
        print("            }")
        print("        };")
        print("    };")
        print("}")
        for body_ident, body in shared_bodies:
            print(f'static_body!({body_ident}, br##"{body}"##);')
        print()
    for t in tokens:
        view, body = symbols[f"file-tree-builtin-{t}"]
        body_expr = shared_for.get(t, f'r#"{body}"#')
        print(f'static {ident(t)}: Icon = Icon {{ name: "file-tree-{t}", view: {view:.1f}, body: {body_expr} }};')
    print()
    print("/// The icon for a token (`file-tree-builtin-<token>`).")
    print("pub(super) fn icon(token: &str) -> &'static Icon {")
    print("    match token {")
    for t in tokens:
        if t != "default":
            print(f'        "{t}" => &{ident(t)},')
    print("        _ => &DEFAULT,")
    print("    }")
    print("}")
    print()


    def lookup(fn, doc, pairs):
        print(f"/// {doc}")
        print(f"pub(super) fn {fn}(key: &str) -> Option<&'static str> {{")
        print("    Some(match key {")
        for k, v in dict(pairs).items():
            print(f'        "{k}" => "{v}",')
        print("        _ => return None,")
        print("    })")
        print("}")
        print()


    lookup("by_file_name", "A whole lower-case file name's token (`BUILT_IN_FILE_NAME_TOKENS`).", names)
    lookup("by_extension", "A lower-case suffix's token (`BUILT_IN_FILE_EXTENSION_TOKENS`).", extensions)
    lookup("complete_override", "The complete set's suffix overrides (`COMPLETE_EXTENSION_OVERRIDES`).", overrides)

    print("/// A token's colour as packed `0xRRGGBB` sRGB `(light, dark)`, from `--trees-file-icon-color-<token>`.")
    print("pub(super) fn tint(token: &str) -> (u32, u32) {")
    print("    match token {")
    for t in tokens:
        if t in tints and t != "default":
            light, dark = tints[t]
            print(f'        "{t}" => ({hex_rgb(light)}, {hex_rgb(dark)}),')
    light, dark = tints["default"]
    print(f"        _ => ({hex_rgb(light)}, {hex_rgb(dark)}),")
    print("    }")
    print("}")
    print()
    print("/// Every token, for a gallery.")
    print("pub(super) const TOKENS: &[&str] = &[" + ", ".join(f'"{t}"' for t in tokens) + "];")


if __name__ == "__main__":
    main()
