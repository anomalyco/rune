#!/usr/bin/env python3
"""Regenerates src/file_icons/catalog.rs: @opencode/ui's FileIcon badges (assets/icons/file-types)
for every icon its `chooseIconName` can pick, with that function's name, extension and folder maps.

usage:
  tools/file-icons.py <opencode>/packages/ui/src > src/file_icons/catalog.rs
  tools/file-icons.py --extra-json <opencode>/packages/ui/src > file-icons.json

Each SVG keeps its own colours, gradients, groups and transforms (Rune draws an icon that names its
colours as full SVG). Presentation attributes on the root move to a group, and a viewBox that doesn't
start at 0 0 becomes a translate.

Under the `slim-web-icons` Cargo feature, only `DOCUMENT`, `FOLDER`, and `FOLDER_OPEN` stay inline;
the full catalog can be loaded lazily at runtime via `register_file_icons_json`.
"""
import json
import re
import sys
from pathlib import Path

extra_json = "--extra-json" in sys.argv[1:]
args = [a for a in sys.argv[1:] if a != "--extra-json"]
if not args:
    raise SystemExit("usage: tools/file-icons.py [--extra-json] <opencode>/packages/ui/src")

root = Path(args[0])
chooser = (root / "components" / "file-icons" / "choose-icon-name.ts").read_text()
assets = root / "assets" / "icons" / "file-types"

CORE_ICONS = {"Document", "Folder", "FolderOpen"}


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


def format_packed_u16_pairs(vis, name, pairs, indent="    ", per_line=8):
    for a, b in pairs:
        assert 0 <= a <= 0xFFFE and 0 <= b <= 0xFFFE, f"{name} pair out of u16 range: {(a, b)}"
    lines = [f"{indent}{vis} static {name}: [(u16, u16); {len(pairs)}] = ["]
    lines.extend(wrap_items([f"({a}, {b})" for a, b in pairs], per_line, indent + "    "))
    lines.append(f"{indent}];")
    return lines


def emit_packed_file_tables(file_rows, ext_rows, folder_rows, all_idents):
    vis = "pub(in crate::file_icons)"
    all_idx = {ident: i for i, ident in enumerate(all_idents)}
    assert len(all_idx) == len(all_idents), "duplicate icon ident in ALL"
    assert len(all_idents) <= 0xFFFF, f"ALL length exceeds u16: {len(all_idents)}"
    lines = []

    fn_keys = [k for k, _ in file_rows]
    fn_blob, fn_offs = pack_strings(fn_keys)
    fn_icons = [all_idx[ic] for _, ic in file_rows]
    lines.append("    /// Concatenated UTF-8 file name keys (`fileNames`), indexed by `FILE_NAME_OFFS`.")
    lines.extend(format_packed_bytes(vis, "FILE_NAME_KEYS", fn_blob))
    lines.append("")
    lines.append("    /// Byte offsets into `FILE_NAME_KEYS` (`FILE_NAME_KEYS[offs[i]..offs[i + 1]]`).")
    lines.extend(format_packed_u16(vis, "FILE_NAME_OFFS", fn_offs))
    lines.append("")
    lines.append("    /// Indices into `ALL` corresponding to `FILE_NAME_OFFS`.")
    lines.extend(format_packed_u16(vis, "FILE_NAME_ICONS", fn_icons))
    lines.append("")

    ext_keys = [k for k, _ in ext_rows]
    ext_blob, ext_offs = pack_strings(ext_keys)
    ext_icons = [all_idx[ic] for _, ic in ext_rows]
    lines.append("    /// Concatenated UTF-8 dotted suffix keys (`fileExtensions`), indexed by `EXTENSION_OFFS`.")
    lines.extend(format_packed_bytes(vis, "EXTENSION_KEYS", ext_blob))
    lines.append("")
    lines.append("    /// Byte offsets into `EXTENSION_KEYS` (`EXTENSION_KEYS[offs[i]..offs[i + 1]]`).")
    lines.extend(format_packed_u16(vis, "EXTENSION_OFFS", ext_offs))
    lines.append("")
    lines.append("    /// Indices into `ALL` corresponding to `EXTENSION_OFFS`.")
    lines.extend(format_packed_u16(vis, "EXTENSION_ICONS", ext_icons))
    lines.append("")

    dir_keys = [k for k, _, _ in folder_rows]
    dir_blob, dir_offs = pack_strings(dir_keys)
    dir_icons = [(all_idx[closed], all_idx[opened]) for _, closed, opened in folder_rows]
    lines.append("    /// Concatenated UTF-8 folder name keys (`folderNames`), indexed by `FOLDER_NAME_OFFS`.")
    lines.extend(format_packed_bytes(vis, "FOLDER_NAME_KEYS", dir_blob))
    lines.append("")
    lines.append("    /// Byte offsets into `FOLDER_NAME_KEYS` (`FOLDER_NAME_KEYS[offs[i]..offs[i + 1]]`).")
    lines.extend(format_packed_u16(vis, "FOLDER_NAME_OFFS", dir_offs))
    lines.append("")
    lines.append("    /// `(closed, open)` indices into `ALL` corresponding to `FOLDER_NAME_OFFS`.")
    lines.extend(format_packed_u16_pairs(vis, "FOLDER_NAME_ICONS", dir_icons))
    lines.extend(
        [
            "",
            "    fn packed_index(keys: &[u8], offs: &[u16], needle: &[u8]) -> Option<usize> {",
            "        let mut lo = 0usize;",
            "        let mut hi = offs.len().saturating_sub(1);",
            "        while lo < hi {",
            "            let mid = lo.midpoint(hi);",
            "            let start = usize::from(*offs.get(mid)?);",
            "            let end = usize::from(*offs.get(mid + 1)?);",
            "            match keys.get(start..end)?.cmp(needle) {",
            "                core::cmp::Ordering::Less => lo = mid + 1,",
            "                core::cmp::Ordering::Greater => hi = mid,",
            "                core::cmp::Ordering::Equal => return Some(mid),",
            "            }",
            "        }",
            "        None",
            "    }",
            "",
            "    /// A whole lower-case file name's badge (`fileNames`).",
            "    pub(in crate::file_icons) fn by_file_name(key: &str) -> Option<&'static Icon> {",
            "        let idx = packed_index(&FILE_NAME_KEYS, &FILE_NAME_OFFS, key.as_bytes())?;",
            "        ALL.get(usize::from(*FILE_NAME_ICONS.get(idx)?)).copied()",
            "    }",
            "",
            "    /// A lower-case dotted suffix's badge (`fileExtensions`), `d.ts` as well as `ts`.",
            "    pub(in crate::file_icons) fn by_extension(key: &str) -> Option<&'static Icon> {",
            "        let idx = packed_index(&EXTENSION_KEYS, &EXTENSION_OFFS, key.as_bytes())?;",
            "        ALL.get(usize::from(*EXTENSION_ICONS.get(idx)?)).copied()",
            "    }",
            "",
            "    /// A lower-case folder name's closed and open icons (`folderNames`).",
            "    pub(in crate::file_icons) fn by_folder_name(key: &str) -> Option<(&'static Icon, &'static Icon)> {",
            "        let idx = packed_index(&FOLDER_NAME_KEYS, &FOLDER_NAME_OFFS, key.as_bytes())?;",
            "        let &(closed, open) = FOLDER_NAME_ICONS.get(idx)?;",
            "        Some((*ALL.get(usize::from(closed))?, *ALL.get(usize::from(open))?))",
            "    }",
        ]
    )
    return lines


def icon_name(stem):
    # file-icon.tsx's `toIconName`: `folder-src-open` is `FolderSrcOpen`.
    return "".join(w[:1].upper() + w[1:] for w in stem.split("-"))


files = {icon_name(p.stem): p for p in sorted(assets.glob("*.svg"))}


def block(name):
    body = re.search(name + r": \{(.*?)\n  \}", chooser, re.S).group(1)
    pairs = re.findall(r'^\s*(?:"([^"]+)"|([\w@.$-]+)):\s*"(\w+)",', body, re.M)
    # A later duplicate key wins, as in the object literal.
    dedup = {(q or b): v for q, b, v in pairs}
    return sorted(dedup.items(), key=lambda kv: kv[0].encode("utf-8"))


file_names, extensions, folders = block("fileNames"), block("fileExtensions"), block("folderNames")


def open_variant(name):
    # `toOpenVariant`; a missing variant falls back as FileIcon's failed load does.
    name = name.replace("_light", "Open_light") if name.endswith("_light") else name if name.endswith("Open") else name + "Open"
    return name if name in files else "FolderOpen"


def resolve(name, fallback):
    return name if name in files else fallback


wanted = set(CORE_ICONS)
wanted |= {resolve(v, "Document") for _, v in file_names + extensions}
for _, v in folders:
    wanted |= {resolve(v, "Folder"), open_variant(resolve(v, "Folder"))}

DROP = re.compile(r"^(xmlns(:\w+)?|viewBox|width|height|version|class|id|xml:space|data-[\w-]+|aria-[\w-]+|preserveAspectRatio|x|y|enable-background)$")


def body_of(path):
    svg = path.read_text()
    svg = re.sub(r"<!--.*?-->", "", svg, flags=re.S)
    head, inner = re.search(r"<svg\b([^>]*)>(.*)</svg>", svg, re.S).groups()
    attrs = re.findall(r'([\w:-]+)="([^"]*)"', head)
    x, y, w, h = (float(v) for v in dict(attrs)["viewBox"].replace(",", " ").split())
    assert w == h, f"{path.name}: viewBox is not square"
    inner = re.sub(r"\s+", " ", inner).strip()
    inner = re.sub(r">\s+<", "><", inner)
    kept = " ".join(f'{k}="{v}"' for k, v in attrs if not DROP.match(k))
    if kept:
        inner = f"<g {kept}>{inner}</g>"
    if x or y:
        inner = f'<g transform="translate({-x:g} {-y:g})">{inner}</g>'
    assert '"##' not in inner, f"{path.name}: body would end the raw string"
    return w, inner


def ident(name):
    return re.sub(r"[^A-Z0-9]", "_", files[name].stem.upper())


idents = {}
for name in sorted(wanted):
    assert ident(name) not in idents.values(), f"{name}: identifier collides"
    idents[name] = ident(name)

ordered = sorted(wanted, key=lambda n: idents[n])

if extra_json:
    icons = {}
    for name in ordered:
        if name in CORE_ICONS:
            continue
        view, body = body_of(files[name])
        icons[files[name].stem] = {"view": view, "body": body}
    pack = {
        "icons": icons,
        "fileNames": {k: files[resolve(v, "Document")].stem for k, v in file_names},
        "fileExtensions": {k: files[resolve(v, "Document")].stem for k, v in extensions},
        "folderNames": {
            k: [files[resolve(v, "Folder")].stem, files[open_variant(resolve(v, "Folder"))].stem]
            for k, v in folders
        },
    }
    print(json.dumps(pack, separators=(",", ":")))
    sys.exit(0)

print("//! Generated by tools/file-icons.py from @opencode/ui's file-type icons and `chooseIconName`. Do not edit.")
print("use rune::Icon;")
print()
for name in ordered:
    if name not in CORE_ICONS:
        continue
    view, body = body_of(files[name])
    print(f'pub(super) static {idents[name]}: Icon = Icon {{ name: "{files[name].stem}", view: {view:.1f}, body: r##"{body}"## }};')
print()
print('#[cfg(feature = "slim-web-icons")]')
print("pub(super) fn by_file_name(_key: &str) -> Option<&'static Icon> {")
print("    None")
print("}")
print()
print('#[cfg(feature = "slim-web-icons")]')
print("pub(super) fn by_extension(_key: &str) -> Option<&'static Icon> {")
print("    None")
print("}")
print()
print('#[cfg(feature = "slim-web-icons")]')
print("pub(super) fn by_folder_name(_key: &str) -> Option<(&'static Icon, &'static Icon)> {")
print("    None")
print("}")
print()
print('#[cfg(feature = "slim-web-icons")]')
print("pub(super) static ALL: &[&Icon] = &[&DOCUMENT, &FOLDER, &FOLDER_OPEN];")
print()
print('#[cfg(not(feature = "slim-web-icons"))]')
print("mod full {")
print("    use super::{DOCUMENT, FOLDER, FOLDER_OPEN};")
print("    use rune::Icon;")
print()
for name in ordered:
    if name in CORE_ICONS:
        continue
    view, body = body_of(files[name])
    print(f'    static {idents[name]}: Icon = Icon {{ name: "{files[name].stem}", view: {view:.1f}, body: r##"{body}"## }};')
print()
print("    /// Sorted whole lower-case file name mappings (`fileNames`).")
print("    #[cfg(test)]")
print("    pub(in crate::file_icons) static FILE_NAMES: &[(&str, &Icon)] = &[")
file_rows = [(k, idents[resolve(v, "Document")]) for k, v in file_names]
for k, ic in file_rows:
    print(f'        ("{k}", &{ic}),')
print("    ];")
print()
print("    /// Sorted lower-case dotted suffix mappings (`fileExtensions`), `d.ts` as well as `ts`.")
print("    #[cfg(test)]")
print("    pub(in crate::file_icons) static EXTENSIONS: &[(&str, &Icon)] = &[")
ext_rows = [(k, idents[resolve(v, "Document")]) for k, v in extensions]
for k, ic in ext_rows:
    print(f'        ("{k}", &{ic}),')
print("    ];")
print()
print("    /// Sorted lower-case folder name mappings (`folderNames`).")
print("    #[cfg(test)]")
print("    pub(in crate::file_icons) static FOLDER_NAMES: &[(&str, &Icon, &Icon)] = &[")
folder_rows = []
for k, v in folders:
    closed = resolve(v, "Folder")
    folder_rows.append((k, idents[closed], idents[open_variant(closed)]))
    print(f'        ("{k}", &{idents[closed]}, &{idents[open_variant(closed)]}),')
print("    ];")
print()
for line in emit_packed_file_tables(file_rows, ext_rows, folder_rows, [idents[n] for n in ordered]):
    print(line)
print()
print("    /// Every badge, for a gallery.")
print("    pub(in crate::file_icons) static ALL: &[&Icon] = &[")
for name in ordered:
    print(f"        &{idents[name]},")
print("    ];")
print("}")
print()
print('#[cfg(all(test, not(feature = "slim-web-icons")))]')
print("pub(super) use full::{EXTENSIONS, FILE_NAMES, FOLDER_NAMES};")
print('#[cfg(not(feature = "slim-web-icons"))]')
print("pub(super) use full::{")
print("    ALL, EXTENSION_ICONS, EXTENSION_KEYS, EXTENSION_OFFS, FILE_NAME_ICONS, FILE_NAME_KEYS, FILE_NAME_OFFS,")
print("    FOLDER_NAME_ICONS, FOLDER_NAME_KEYS, FOLDER_NAME_OFFS, by_extension, by_file_name, by_folder_name,")
print("};")
