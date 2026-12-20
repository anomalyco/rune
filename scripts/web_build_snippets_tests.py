#!/usr/bin/env python3
"""Unit and end-to-end tests for content_address_snippets in scripts/web-build.sh."""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import types
import unittest

sys.dont_write_bytecode = True

REPO_ROOT = Path(__file__).resolve().parent.parent
WEB_BUILD_SH = REPO_ROOT / "scripts" / "web-build.sh"
HEADER = b"\x00asm\x01\x00\x00\x00"


def load_content_address_snippets_module() -> types.ModuleType:
    """Extract and execute the exact Python heredoc from content_address_snippets()."""
    script = WEB_BUILD_SH.read_text(encoding="utf-8")
    match = re.search(
        r"content_address_snippets\(\)\s*\{.*?<<'PY'\r?\n(.*?)\r?\nPY\r?\n\}",
        script,
        re.DOTALL,
    )
    if match is None:
        raise AssertionError(f"could not locate content_address_snippets Python heredoc in {WEB_BUILD_SH}")
    source = match.group(1)
    mod = types.ModuleType("web_build_snippets")
    mod.__file__ = str(WEB_BUILD_SH)
    exec(compile(source, f"{WEB_BUILD_SH}:content_address_snippets", "exec"), mod.__dict__)
    return mod


mod = load_content_address_snippets_module()


def enc_u32(n: int) -> bytes:
    return mod.encode_u32_leb128(n)


def enc_u32_padded5(n: int) -> bytes:
    """Encode a u32 using a valid non-minimal 5-byte LEB128 representation."""
    out = bytearray()
    for i in range(4):
        out.append(((n >> (7 * i)) & 0x7F) | 0x80)
    out.append((n >> 28) & 0x0F)
    return bytes(out)


def enc_u64(n: int) -> bytes:
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def enc_s33(n: int) -> bytes:
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        done = (n == 0 and (b & 0x40) == 0) or (n == -1 and (b & 0x40) != 0)
        if not done:
            b |= 0x80
        out.append(b)
        if done:
            return bytes(out)


def enc_str(s: str) -> bytes:
    raw = s.encode("utf-8")
    return enc_u32(len(raw)) + raw


def enc_section(sid: int, payload: bytes, *, padded5: bool = False) -> bytes:
    size_enc = enc_u32_padded5(len(payload)) if padded5 else enc_u32(len(payload))
    return bytes([sid]) + size_enc + payload


def enc_custom_section(name: str, body: bytes) -> bytes:
    return enc_section(0, enc_str(name) + body)


def enc_import(module: str, field: str, desc: bytes) -> bytes:
    return enc_str(module) + enc_str(field) + desc


def enc_import_section(entries: list[bytes], *, padded5: bool = False) -> bytes:
    payload = enc_u32(len(entries)) + b"".join(entries)
    return enc_section(2, payload, padded5=padded5)


def parse_sections(wasm: bytes) -> list[tuple[int, bytes, bytes]]:
    """Return list of (sid, raw_section_bytes, payload_bytes) for every top-level section."""
    assert wasm[:8] == HEADER
    pos = 8
    sections: list[tuple[int, bytes, bytes]] = []
    while pos < len(wasm):
        start = pos
        sid = wasm[pos]
        pos += 1
        size, payload_start = mod.read_u32_leb128(wasm, pos, len(wasm))
        payload_end = payload_start + size
        assert payload_end <= len(wasm)
        sections.append((sid, wasm[start:payload_end], wasm[payload_start:payload_end]))
        pos = payload_end
    return sections


def parse_import_modules(wasm: bytes) -> list[tuple[str, str]]:
    """Extract (module, field) pairs from section id == 2."""
    for sid, _raw, payload in parse_sections(wasm):
        if sid != 2:
            continue
        count, q = mod.read_u32_leb128(payload, 0, len(payload))
        out: list[tuple[str, str]] = []
        for _ in range(count):
            mlen, q = mod.read_u32_leb128(payload, q, len(payload))
            mname = payload[q : q + mlen].decode("utf-8")
            q += mlen
            flen, q = mod.read_u32_leb128(payload, q, len(payload))
            fname = payload[q : q + flen].decode("utf-8")
            q += flen
            q = mod.skip_import_desc(payload, q, len(payload))
            out.append((mname, fname))
        assert q == len(payload)
        return out
    return []


def find_bash() -> str | None:
    if os.name == "nt":
        for candidate in (
            r"C:\Program Files\Git\bin\bash.exe",
            r"C:\Program Files\Git\usr\bin\bash.exe",
        ):
            if os.path.isfile(candidate):
                return candidate
    return shutil.which("bash")


class WebBuildSnippetsTests(unittest.TestCase):
    def test_same_length_rewrite_all_five_import_kinds_preserves_other_sections(self) -> None:
        old_dir = "rune-0123456789abcdef"
        new_dir = "rune-fedcba9876543210"
        old_literal = f"./snippets/{old_dir}/src/bridge.js".encode("utf-8")

        # Type section: 1 func type () -> ()
        type_sec = enc_section(1, enc_u32(1) + b"\x60\x00\x00")

        # Import section covering ALL 5 import kinds, typed refs 0x63/0x64, Memory64, shared, custom page size.
        imports = [
            # 0x00 func
            enc_import(f"./snippets/{old_dir}/src/bridge.js", "bridgeFn", b"\x00" + enc_u32(0)),
            # 0x01 table: funcref (0x70), min=1
            enc_import(f"./snippets/{old_dir}/src/tbl_fn.js", "tblFn", b"\x01\x70\x00" + enc_u32(1)),
            # 0x01 table: typed ref null (0x63 + s33 typeidx 0), min=1 max=4
            enc_import(
                f"./snippets/{old_dir}/src/tbl_null.js",
                "tblNull",
                b"\x01\x63" + enc_s33(0) + b"\x01" + enc_u32(1) + enc_u32(4),
            ),
            # 0x01 table: typed non-null ref (0x64 + s33 typeidx 0), min=2
            enc_import(
                f"./snippets/{old_dir}/src/tbl_ref.js",
                "tblRef",
                b"\x01\x64" + enc_s33(0) + b"\x00" + enc_u32(2),
            ),
            # 0x02 memory: Memory64 with max (flags=0x05), u64 min/max
            enc_import(
                f"./snippets/{old_dir}/src/mem64.js",
                "mem64",
                b"\x02\x05" + enc_u64(1) + enc_u64(1 << 33),
            ),
            # 0x02 memory: shared with max (flags=0x03)
            enc_import(
                f"./snippets/{old_dir}/src/shared.js",
                "memShared",
                b"\x02\x03" + enc_u32(1) + enc_u32(16),
            ),
            # 0x02 memory: custom page size (flags=0x09: has_max + has_page_size, page_size_log2=0)
            enc_import(
                f"./snippets/{old_dir}/src/page.js",
                "memPage",
                b"\x02\x09" + enc_u32(1) + enc_u32(8) + enc_u32(0),
            ),
            # 0x03 global: snippets/ without ./ prefix, i32 immutable
            enc_import(f"snippets/{old_dir}/src/glob.js", "g0", b"\x03\x7f\x00"),
            # 0x03 global: v128 mutable
            enc_import(f"./snippets/{old_dir}/src/glob_v128.js", "g1", b"\x03\x7b\x01"),
            # 0x03 global: ref null 0 immutable
            enc_import(f"./snippets/{old_dir}/src/glob_ref.js", "g2", b"\x03\x63" + enc_s33(0) + b"\x00"),
            # 0x04 tag: attr=0x00, typeidx=0
            enc_import(f"./snippets/{old_dir}/src/tag.js", "t0", b"\x04\x00" + enc_u32(0)),
            # Non-snippet import must remain untouched.
            enc_import("wbg", "__wbindgen_throw", b"\x00" + enc_u32(0)),
        ]
        import_sec = enc_import_section(imports)
        func_sec = enc_section(3, enc_u32(1) + enc_u32(0))
        code_body = b"\x00\x01\x0b"  # 0 locals, nop, end
        code_sec = enc_section(10, enc_u32(1) + enc_u32(len(code_body)) + code_body)
        # Data section containing the EXACT old snippet path literal!
        data_seg = b"\x00\x41\x00\x0b" + enc_u32(len(old_literal)) + old_literal
        data_sec = enc_section(11, enc_u32(1) + data_seg)
        # Custom sections (name + custom metadata) containing the EXACT old snippet path literal!
        name_custom = enc_custom_section("name", b"\x00" + enc_u32(len(old_literal)) + old_literal)
        raw_custom = enc_custom_section("rune.literal", old_literal)

        wasm = HEADER + type_sec + import_sec + func_sec + code_sec + data_sec + name_custom + raw_custom
        rewritten, changed = mod.rewrite_wasm_snippet_imports(
            wasm,
            {old_dir: new_dir},
            valid_dirs={new_dir},
        )
        self.assertTrue(changed)
        self.assertEqual(len(rewritten), len(wasm))

        # Every snippet import rewritten; non-snippet untouched.
        parsed_imports = parse_import_modules(rewritten)
        self.assertEqual(
            parsed_imports,
            [
                (f"./snippets/{new_dir}/src/bridge.js", "bridgeFn"),
                (f"./snippets/{new_dir}/src/tbl_fn.js", "tblFn"),
                (f"./snippets/{new_dir}/src/tbl_null.js", "tblNull"),
                (f"./snippets/{new_dir}/src/tbl_ref.js", "tblRef"),
                (f"./snippets/{new_dir}/src/mem64.js", "mem64"),
                (f"./snippets/{new_dir}/src/shared.js", "memShared"),
                (f"./snippets/{new_dir}/src/page.js", "memPage"),
                (f"snippets/{new_dir}/src/glob.js", "g0"),
                (f"./snippets/{new_dir}/src/glob_v128.js", "g1"),
                (f"./snippets/{new_dir}/src/glob_ref.js", "g2"),
                (f"./snippets/{new_dir}/src/tag.js", "t0"),
                ("wbg", "__wbindgen_throw"),
            ],
        )

        # Every non-import section (Type, Function, Code, Data, and both Custom sections) stays byte-for-byte identical.
        orig_sections = parse_sections(wasm)
        new_sections = parse_sections(rewritten)
        self.assertEqual(len(orig_sections), len(new_sections))
        for (orig_sid, orig_raw, _), (new_sid, new_raw, _) in zip(orig_sections, new_sections):
            self.assertEqual(orig_sid, new_sid)
            if orig_sid != 2:
                self.assertEqual(new_raw, orig_raw, f"section {orig_sid} must remain byte-for-byte identical")
        # Confirm old literal is preserved intact in Data and Custom sections.
        self.assertIn(old_literal, new_sections[4][1])
        self.assertIn(old_literal, new_sections[5][1])
        self.assertIn(old_literal, new_sections[6][1])

    def test_variable_length_rewrites_and_padded_leb128(self) -> None:
        type_sec = enc_section(1, enc_u32(1) + b"\x60\x00\x00", padded5=True)

        # 1. Unsuffixed growth (+17 bytes)
        wasm_grow = HEADER + type_sec + enc_import_section(
            [enc_import("./snippets/unique/inline0.js", "fn0", b"\x00" + enc_u32(0))]
        )
        out_grow, changed = mod.rewrite_wasm_snippet_imports(
            wasm_grow,
            {"unique": "unique-0123456789abcdef"},
            valid_dirs={"unique-0123456789abcdef"},
        )
        self.assertTrue(changed)
        self.assertEqual(len(out_grow), len(wasm_grow) + 17)
        self.assertEqual(
            parse_import_modules(out_grow),
            [("./snippets/unique-0123456789abcdef/inline0.js", "fn0")],
        )

        # 2. Long path crossing the 1-byte -> 2-byte ULEB128 boundary (120 -> 137 bytes, and 120 -> 140 bytes)
        # "./snippets/" (11) + "long" (4) + "/" (1) + ("a" * 101 + ".js") (104) = 120 bytes -> with 24-char new folder = 140 bytes.
        long_rel = "a" * 101 + ".js"
        old_long_mod = f"./snippets/long/{long_rel}"
        new_long_folder = "long-0123456789abcdef012"
        new_long_mod = f"./snippets/{new_long_folder}/{long_rel}"
        self.assertEqual(len(old_long_mod.encode("utf-8")), 120)
        self.assertEqual(len(new_long_mod.encode("utf-8")), 140)
        wasm_boundary = HEADER + type_sec + enc_import_section(
            [enc_import(old_long_mod, "f", b"\x00" + enc_u32(0))]
        )
        out_boundary, changed = mod.rewrite_wasm_snippet_imports(
            wasm_boundary,
            {"long": new_long_folder},
            valid_dirs={new_long_folder},
        )
        self.assertTrue(changed)
        self.assertEqual(parse_import_modules(out_boundary), [(new_long_mod, "f")])
        # Verify the section payload length and module length ULEB128 grew properly (+20 bytes string + 1 byte mod_len + 1 byte sec_len).
        self.assertEqual(len(out_boundary), len(wasm_boundary) + 22)

        # 3. Shrinking 32-char suffix -> 16-hex suffix
        old_wide = "crate-0123456789abcdef0123456789abcdef"
        new_short = "crate-fedcba9876543210"
        wasm_shrink = HEADER + type_sec + enc_import_section(
            [enc_import(f"./snippets/{old_wide}/mod.js", "s", b"\x00" + enc_u32(0))],
            padded5=True,
        )
        out_shrink, changed = mod.rewrite_wasm_snippet_imports(
            wasm_shrink,
            {old_wide: new_short},
            valid_dirs={new_short},
        )
        self.assertTrue(changed)
        self.assertEqual(parse_import_modules(out_shrink), [(f"./snippets/{new_short}/mod.js", "s")])
        # Non-import padded5 Type section must stay verbatim (still 5-byte padded!).
        self.assertEqual(parse_sections(out_shrink)[0][1], type_sec)

    def test_full_dir_sync_collision_safe_rename_cycle_and_dedup(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            # Compute hashes for two distinct snippet trees first.
            probe1 = root / "_probe1"
            probe2 = root / "_probe2"
            probe1.mkdir()
            probe2.mkdir()
            (probe1 / "a.js").write_text("export const v = 'alpha';\n", encoding="utf-8")
            (probe2 / "b.js").write_text("export const v = 'beta';\n", encoding="utf-8")
            h1 = mod.hash_tree(probe1)
            h2 = mod.hash_tree(probe2)
            self.assertNotEqual(h1, h2)

            # Construct a true 2-folder rename cycle:
            #   rune-{h2} holds content_1 (hashes to h1 -> wants rune-{h1})
            #   rune-{h1} holds content_2 (hashes to h2 -> wants rune-{h2})
            # Plus two duplicate folders with identical content_3 that deduplicate into one.
            bindgen_dir = root / "bindgen"
            dir_a = bindgen_dir / "snippets" / f"rune-{h2}"
            dir_b = bindgen_dir / "snippets" / f"rune-{h1}"
            dup_1 = bindgen_dir / "snippets" / "dup-1111111111111111"
            dup_2 = bindgen_dir / "snippets" / "dup-2222222222222222"
            for d in (dir_a, dir_b, dup_1, dup_2):
                d.mkdir(parents=True)
            (dir_a / "a.js").write_text("export const v = 'alpha';\n", encoding="utf-8")
            (dir_b / "b.js").write_text("export const v = 'beta';\n", encoding="utf-8")
            (dup_1 / "c.js").write_text("export const v = 'shared';\n", encoding="utf-8")
            (dup_2 / "c.js").write_text("export const v = 'shared';\n", encoding="utf-8")
            h3 = mod.hash_tree(dup_1)

            (bindgen_dir / "app.js").write_text(
                f"import * as i0 from './snippets/rune-{h2}/a.js';\n"
                f'import * as i1 from "./snippets/rune-{h1}/b.js";\n'
                f"import * as i2 from './snippets/dup-1111111111111111/c.js';\n"
                f"import * as i3 from './snippets/dup-2222222222222222/c.js';\n"
                "function __wbg_get_imports() {\n"
                "  const imports = {};\n"
                f"  imports['./snippets/rune-{h2}/a.js'] = i0;\n"
                f'  imports["./snippets/rune-{h1}/b.js"] = i1;\n'
                f"  imports['./snippets/dup-1111111111111111/c.js'] = i2;\n"
                f"  imports['./snippets/dup-2222222222222222/c.js'] = i3;\n"
                "  return imports;\n"
                "}\n",
                encoding="utf-8",
            )
            (bindgen_dir / "app.d.ts").write_text(
                f"import './snippets/rune-{h2}/a.js';\n"
                f'import "./snippets/rune-{h1}/b.js";\n',
                encoding="utf-8",
            )
            wasm = HEADER + enc_section(1, enc_u32(1) + b"\x60\x00\x00") + enc_import_section(
                [
                    enc_import(f"./snippets/rune-{h2}/a.js", "fa", b"\x00" + enc_u32(0)),
                    enc_import(f"./snippets/rune-{h1}/b.js", "fb", b"\x00" + enc_u32(0)),
                    enc_import("./snippets/dup-1111111111111111/c.js", "fc1", b"\x00" + enc_u32(0)),
                    enc_import("./snippets/dup-2222222222222222/c.js", "fc2", b"\x00" + enc_u32(0)),
                ]
            )
            (bindgen_dir / "app_bg.wasm").write_bytes(wasm)

            renames = mod.content_address_snippets_dir(bindgen_dir, "app")
            self.assertEqual(
                renames,
                {
                    f"rune-{h2}": f"rune-{h1}",
                    f"rune-{h1}": f"rune-{h2}",
                    "dup-1111111111111111": f"dup-{h3}",
                    "dup-2222222222222222": f"dup-{h3}",
                },
            )

            # Directories swapped cleanly and duplicates collapsed.
            dirs = sorted(d.name for d in (bindgen_dir / "snippets").iterdir() if d.is_dir())
            self.assertEqual(dirs, sorted([f"rune-{h1}", f"rune-{h2}", f"dup-{h3}"]))
            self.assertEqual((bindgen_dir / "snippets" / f"rune-{h1}" / "a.js").read_text(encoding="utf-8"), "export const v = 'alpha';\n")
            self.assertEqual((bindgen_dir / "snippets" / f"rune-{h2}" / "b.js").read_text(encoding="utf-8"), "export const v = 'beta';\n")
            self.assertEqual((bindgen_dir / "snippets" / f"dup-{h3}" / "c.js").read_text(encoding="utf-8"), "export const v = 'shared';\n")

            # JS, .d.ts, and _bg.wasm all synced to the swapped/deduplicated folders.
            js = (bindgen_dir / "app.js").read_text(encoding="utf-8")
            self.assertIn(f"from './snippets/rune-{h1}/a.js'", js)
            self.assertIn(f'from "./snippets/rune-{h2}/b.js"', js)
            self.assertIn(f"imports['./snippets/rune-{h1}/a.js'] = i0;", js)
            self.assertIn(f'imports["./snippets/rune-{h2}/b.js"] = i1;', js)
            self.assertIn(f"imports['./snippets/dup-{h3}/c.js'] = i2;", js)
            self.assertIn(f"imports['./snippets/dup-{h3}/c.js'] = i3;", js)

            dts = (bindgen_dir / "app.d.ts").read_text(encoding="utf-8")
            self.assertIn(f"'./snippets/rune-{h1}/a.js'", dts)
            self.assertIn(f'"./snippets/rune-{h2}/b.js"', dts)

            self.assertEqual(
                parse_import_modules((bindgen_dir / "app_bg.wasm").read_bytes()),
                [
                    (f"./snippets/rune-{h1}/a.js", "fa"),
                    (f"./snippets/rune-{h2}/b.js", "fb"),
                    (f"./snippets/dup-{h3}/c.js", "fc1"),
                    (f"./snippets/dup-{h3}/c.js", "fc2"),
                ],
            )

    def test_fail_closed_malformed_wasm_cases(self) -> None:
        valid_imp = enc_import("./snippets/rune-0123456789abcdef/a.js", "f", b"\x00\x00")
        cases: list[tuple[str, bytes, str]] = [
            ("empty", b"", "bad magic"),
            ("short", b"\x00asm\x01", "bad magic"),
            ("bad_magic", b"\x00bsm\x01\x00\x00\x00", "bad magic"),
            ("bad_version", b"\x00asm\x02\x00\x00\x00", "unsupported version"),
            ("truncated_section_size", HEADER + b"\x02\x80", "truncated"),
            ("truncated_section_payload", HEADER + b"\x02\x05\x01\x00", "truncated"),
            ("u32_overflow_5th_byte", HEADER + b"\x02\x80\x80\x80\x80\x10", "overflow"),
            ("u32_overflow_6_bytes", HEADER + b"\x02\x80\x80\x80\x80\x80\x00", "overflow"),
            (
                "duplicate_import_section",
                HEADER + enc_import_section([valid_imp]) + enc_import_section([valid_imp]),
                "duplicate",
            ),
            (
                "unknown_import_kind",
                HEADER + enc_import_section([enc_import("wbg", "x", b"\x05\x00")]),
                "unsupported wasm import kind",
            ),
            (
                "invalid_utf8_module",
                HEADER + enc_section(2, enc_u32(1) + enc_u32(2) + b"\xff\xfe" + enc_str("f") + b"\x00\x00"),
                "invalid UTF-8",
            ),
            (
                "invalid_utf8_field",
                HEADER + enc_section(2, enc_u32(1) + enc_str("wbg") + enc_u32(2) + b"\xff\xfe" + b"\x00\x00"),
                "invalid UTF-8",
            ),
            (
                "trailing_garbage_in_import_section",
                HEADER + enc_section(2, enc_u32(1) + valid_imp + b"\x00"),
                "trailing bytes",
            ),
            (
                "invalid_limits_flags",
                HEADER + enc_import_section([enc_import("env", "mem", b"\x02\x10\x01")]),
                "unsupported wasm memory limits flags",
            ),
            (
                "table_custom_page_size_flag",
                HEADER + enc_import_section([enc_import("env", "tbl", b"\x01\x70\x08\x01\x00")]),
                "unsupported wasm table limits flags",
            ),
            (
                "table_shared_flag",
                HEADER + enc_import_section([enc_import("env", "tbl", b"\x01\x70\x03\x01\x04")]),
                "unsupported wasm table limits flags",
            ),
            (
                "memory_invalid_page_size_exponent",
                HEADER + enc_import_section([enc_import("env", "mem", b"\x02\x09\x01\x08\x01")]),
                "unsupported wasm memory page size exponent",
            ),
            (
                "unknown_section_id_trailing_ff_00",
                HEADER + enc_import_section([valid_imp]) + b"\xff\x00",
                "unsupported wasm section id: 255",
            ),
            (
                "unknown_section_id_14",
                HEADER + enc_import_section([valid_imp]) + b"\x0e\x00",
                "unsupported wasm section id: 14",
            ),
            (
                "shared_memory_without_max",
                HEADER + enc_import_section([enc_import("env", "mem", b"\x02\x02\x01")]),
                "shared limits without maximum",
            ),
            (
                "u64_overflow_mem64",
                HEADER + enc_import_section([enc_import("env", "mem", b"\x02\x04" + b"\x80" * 9 + b"\x02")]),
                "u64 LEB128 overflow",
            ),
            (
                "s33_overflow_typed_ref",
                HEADER + enc_import_section([enc_import("env", "t", b"\x01\x63\x80\x80\x80\x80\x20\x00\x01")]),
                "s33 LEB128 overflow",
            ),
            (
                "invalid_global_mutability",
                HEADER + enc_import_section([enc_import("env", "g", b"\x03\x7f\x02")]),
                "invalid wasm global mutability",
            ),
            (
                "invalid_tag_attribute",
                HEADER + enc_import_section([enc_import("env", "tag", b"\x04\x01\x00")]),
                "unsupported wasm tag attribute",
            ),
        ]
        for label, payload, expected in cases:
            with self.subTest(label=label):
                with self.assertRaisesRegex(ValueError, expected):
                    mod.rewrite_wasm_snippet_imports(
                        payload,
                        {"rune-0123456789abcdef": "rune-fedcba9876543210"},
                        valid_dirs={"rune-fedcba9876543210"},
                    )

    def test_fail_closed_missing_wasm_and_unresolved_imports_empty_and_nonempty_renames(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            # 1. Missing _bg.wasm when snippets/ exists
            d1 = root / "missing-wasm"
            (d1 / "snippets" / "rune-0123456789abcdef").mkdir(parents=True)
            (d1 / "snippets" / "rune-0123456789abcdef" / "a.js").write_text("export const x = 1;\n", encoding="utf-8")
            (d1 / "app.js").write_text("import './snippets/rune-0123456789abcdef/a.js';\n", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "missing wasm binary"):
                mod.content_address_snippets_dir(d1, "app")

            # 2. Unresolved wasm snippet import when renames is NON-EMPTY
            d2 = root / "unresolved-nonempty"
            (d2 / "snippets" / "rune-0123456789abcdef").mkdir(parents=True)
            (d2 / "snippets" / "rune-0123456789abcdef" / "a.js").write_text("export const x = 1;\n", encoding="utf-8")
            (d2 / "app.js").write_text("import './snippets/rune-0123456789abcdef/a.js';\n", encoding="utf-8")
            (d2 / "app_bg.wasm").write_bytes(
                HEADER + enc_import_section([enc_import("./snippets/ghost-deadbeefdeadbeef/a.js", "f", b"\x00\x00")])
            )
            with self.assertRaisesRegex(ValueError, "unresolved wasm snippet import"):
                mod.content_address_snippets_dir(d2, "app")

            # 3. Unresolved wasm snippet import when renames is EMPTY (folder already content-addressed!)
            d3 = root / "unresolved-empty-wasm"
            probe = root / "probe-empty"
            probe.mkdir()
            (probe / "a.js").write_text("export const x = 1;\n", encoding="utf-8")
            exact_hash = mod.hash_tree(probe)
            exact_folder = f"rune-{exact_hash}"
            (d3 / "snippets" / exact_folder).mkdir(parents=True)
            (d3 / "snippets" / exact_folder / "a.js").write_text("export const x = 1;\n", encoding="utf-8")
            (d3 / "app.js").write_text(f"import './snippets/{exact_folder}/a.js';\n", encoding="utf-8")
            (d3 / "app_bg.wasm").write_bytes(
                HEADER + enc_import_section([enc_import("./snippets/missing-0000000000000000/a.js", "f", b"\x00\x00")])
            )
            with self.assertRaisesRegex(ValueError, "unresolved wasm snippet import"):
                mod.content_address_snippets_dir(d3, "app")

            # 4. Unresolved JS snippet import when renames is EMPTY
            d4 = root / "unresolved-empty-js"
            (d4 / "snippets" / exact_folder).mkdir(parents=True)
            (d4 / "snippets" / exact_folder / "a.js").write_text("export const x = 1;\n", encoding="utf-8")
            (d4 / "app.js").write_text("import './snippets/missing-0000000000000000/a.js';\n", encoding="utf-8")
            (d4 / "app_bg.wasm").write_bytes(HEADER)
            with self.assertRaisesRegex(ValueError, "unresolved snippet import"):
                mod.content_address_snippets_dir(d4, "app")

            # 5. Missing file inside valid snippet folder
            d5 = root / "missing-file"
            (d5 / "snippets" / exact_folder).mkdir(parents=True)
            (d5 / "snippets" / exact_folder / "a.js").write_text("export const x = 1;\n", encoding="utf-8")
            (d5 / "app.js").write_text(f"import './snippets/{exact_folder}/a.js';\n", encoding="utf-8")
            (d5 / "app_bg.wasm").write_bytes(
                HEADER + enc_import_section([enc_import(f"./snippets/{exact_folder}/nope.js", "f", b"\x00\x00")])
            )
            with self.assertRaisesRegex(ValueError, "missing snippet file"):
                mod.content_address_snippets_dir(d5, "app")

    def test_double_quoted_snippet_path_with_apostrophe(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            bindgen_dir = Path(tmp) / "bindgen"
            old_dir = "foo-1234567890abcdef"
            snip_dir = bindgen_dir / "snippets" / old_dir
            snip_dir.mkdir(parents=True)
            (snip_dir / "it's.js").write_text("export function ok() { return 7; }\n", encoding="utf-8")
            expected_dir = f"foo-{mod.hash_tree(snip_dir)}"

            (bindgen_dir / "app.js").write_text(
                f'import * as i0 from "./snippets/{old_dir}/it\'s.js";\n'
                "function __wbg_get_imports() {\n"
                f'  return {{ "./snippets/{old_dir}/it\'s.js": i0 }};\n'
                "}\n",
                encoding="utf-8",
            )
            (bindgen_dir / "app.d.ts").write_text(
                f'import "./snippets/{old_dir}/it\'s.js";\n',
                encoding="utf-8",
            )
            wasm = HEADER + enc_section(1, enc_u32(1) + b"\x60\x00\x00") + enc_import_section(
                [enc_import(f"./snippets/{old_dir}/it's.js", "ok", b"\x00\x00")]
            )
            (bindgen_dir / "app_bg.wasm").write_bytes(wasm)

            renames = mod.content_address_snippets_dir(bindgen_dir, "app")
            self.assertEqual(renames, {old_dir: expected_dir})
            self.assertTrue((bindgen_dir / "snippets" / expected_dir / "it's.js").is_file())

            js = (bindgen_dir / "app.js").read_text(encoding="utf-8")
            self.assertIn(f'"./snippets/{expected_dir}/it\'s.js"', js)
            self.assertNotIn(old_dir, js)

            dts = (bindgen_dir / "app.d.ts").read_text(encoding="utf-8")
            self.assertIn(f'"./snippets/{expected_dir}/it\'s.js"', dts)

            self.assertEqual(
                parse_import_modules((bindgen_dir / "app_bg.wasm").read_bytes()),
                [(f"./snippets/{expected_dir}/it's.js", "ok")],
            )

    def test_validates_wasm_and_js_when_snippets_dir_is_absent(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            # 1. Valid wasm & js with no snippets/ dir succeeds cleanly.
            d_ok = root / "ok-no-snippets"
            d_ok.mkdir()
            (d_ok / "app.js").write_text("export default async function init() {}\n", encoding="utf-8")
            (d_ok / "app_bg.wasm").write_bytes(HEADER)
            self.assertEqual(mod.content_address_snippets_dir(d_ok, "app"), {})

            # 2. Missing snippets/ with corrupt _bg.wasm fails loudly.
            d_corrupt = root / "corrupt-no-snippets"
            d_corrupt.mkdir()
            (d_corrupt / "app.js").write_text("export default async function init() {}\n", encoding="utf-8")
            (d_corrupt / "app_bg.wasm").write_bytes(HEADER + b"\xff\x00")
            with self.assertRaisesRegex(ValueError, "unsupported wasm section id: 255"):
                mod.content_address_snippets_dir(d_corrupt, "app")

            # 3. Missing snippets/ with dangling snippet import in _bg.wasm fails loudly.
            d_wasm_dangling = root / "dangling-wasm-no-snippets"
            d_wasm_dangling.mkdir()
            (d_wasm_dangling / "app.js").write_text("export default async function init() {}\n", encoding="utf-8")
            (d_wasm_dangling / "app_bg.wasm").write_bytes(
                HEADER + enc_import_section([enc_import("./snippets/ghost-0123456789abcdef/a.js", "f", b"\x00\x00")])
            )
            with self.assertRaisesRegex(ValueError, "unresolved wasm snippet import"):
                mod.content_address_snippets_dir(d_wasm_dangling, "app")

            # 4. Missing snippets/ with dangling snippet import in app.js fails loudly.
            d_js_dangling = root / "dangling-js-no-snippets"
            d_js_dangling.mkdir()
            (d_js_dangling / "app.js").write_text(
                "import './snippets/ghost-0123456789abcdef/a.js';\n",
                encoding="utf-8",
            )
            (d_js_dangling / "app_bg.wasm").write_bytes(HEADER)
            with self.assertRaisesRegex(ValueError, "unresolved snippet import"):
                mod.content_address_snippets_dir(d_js_dangling, "app")

    def test_e2e_web_build_sh_patches_before_wasm_opt_and_hashes_patched_wasm(self) -> None:
        bash = find_bash()
        if bash is None:
            self.skipTest("bash not available on this host")

        with tempfile.TemporaryDirectory() as tmp:
            ws = Path(tmp)
            bin_dir = ws / "bin"
            target_dir = ws / "target"
            out_dir = ws / "out"
            bin_dir.mkdir()
            target_dir.mkdir()

            (ws / "Cargo.lock").write_text('[[package]]\nname = "wasm-bindgen"\nversion = "0.2.129"\n', encoding="utf-8")
            (ws / "Cargo.toml").write_text('[package]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8")

            to_posix = lambda p: str(p).replace("\\", "/")
            meta = json.dumps(
                {
                    "workspace_root": to_posix(ws),
                    "target_directory": to_posix(target_dir),
                    "packages": [
                        {
                            "name": "demo",
                            "manifest_path": to_posix(ws / "Cargo.toml"),
                            "dependencies": [],
                            "targets": [{"name": "demo", "kind": ["cdylib"], "crate_types": ["cdylib"]}],
                        }
                    ],
                }
            )

            # Build unpatched wasm binary importing an old disambiguator folder.
            unpatched_wasm = HEADER + enc_section(1, enc_u32(1) + b"\x60\x00\x00") + enc_import_section(
                [enc_import("./snippets/rune-0123456789abcdef/bridge.js", "ping", b"\x00\x00")]
            )
            unpatched_wasm_path = ws / "unpatched.wasm"
            unpatched_wasm_path.write_bytes(unpatched_wasm)

            # Ensure python3 inside Git Bash resolves to this exact Python interpreter.
            py3_shim = bin_dir / "python3"
            py3_shim.write_text(f'#!/usr/bin/env bash\nexec "{to_posix(sys.executable)}" "$@"\n', encoding="utf-8")
            py3_shim.chmod(py3_shim.stat().st_mode | stat.S_IXUSR)

            cargo_stub = bin_dir / "cargo"
            cargo_stub.write_text(
                f"""#!/usr/bin/env bash
set -euo pipefail
if [[ "${{1:-}}" == "metadata" ]]; then
    cat <<'JSON'
{meta}
JSON
    exit 0
fi
if [[ "${{1:-}}" == "build" ]]; then
    mkdir -p "{to_posix(target_dir)}/wasm32-unknown-unknown/release"
    cp "{to_posix(unpatched_wasm_path)}" "{to_posix(target_dir)}/wasm32-unknown-unknown/release/demo.wasm"
    : > "{to_posix(target_dir)}/wasm32-unknown-unknown/release/demo.d"
    exit 0
fi
exit 1
""",
                encoding="utf-8",
            )
            cargo_stub.chmod(cargo_stub.stat().st_mode | stat.S_IXUSR)

            bindgen_stub = bin_dir / "wasm-bindgen"
            bindgen_stub.write_text(
                f"""#!/usr/bin/env bash
set -euo pipefail
if [[ "${{1:-}}" == "--version" ]]; then echo "wasm-bindgen 0.2.129"; exit 0; fi
out_dir=
out_name=
while (($#)); do
    case "$1" in
        --out-dir) out_dir=$2; shift 2 ;;
        --out-name) out_name=$2; shift 2 ;;
        *) shift ;;
    esac
done
mkdir -p "$out_dir/snippets/rune-0123456789abcdef"
printf 'export function ping() {{ return 42; }}\\n' > "$out_dir/snippets/rune-0123456789abcdef/bridge.js"
cat <<'JS' > "$out_dir/${{out_name}}.js"
import * as import0 from './snippets/rune-0123456789abcdef/bridge.js';
export function __wbg_get_imports() {{ return {{ './snippets/rune-0123456789abcdef/bridge.js': import0 }}; }}
export default async function init() {{}}
JS
cp "{to_posix(unpatched_wasm_path)}" "$out_dir/${{out_name}}_bg.wasm"
""",
                encoding="utf-8",
            )
            bindgen_stub.chmod(bindgen_stub.stat().st_mode | stat.S_IXUSR)

            opt_seen_wasm = ws / "wasm-opt-input.wasm"
            wasm_opt_stub = bin_dir / "wasm-opt"
            wasm_opt_stub.write_text(
                f"""#!/usr/bin/env bash
set -euo pipefail
in_file=
out_file=
while (($#)); do
    case "$1" in
        -o) out_file=$2; shift 2 ;;
        -*) shift ;;
        *) in_file=$1; shift ;;
    esac
done
cp "$in_file" "{to_posix(opt_seen_wasm)}"
cp "$in_file" "$out_file"
""",
                encoding="utf-8",
            )
            wasm_opt_stub.chmod(wasm_opt_stub.stat().st_mode | stat.S_IXUSR)

            env = os.environ.copy()
            env["CARGO"] = to_posix(cargo_stub)
            env["PATH"] = f"{bin_dir}{os.pathsep}{env.get('PATH', '')}"

            proc = subprocess.run(
                [bash, to_posix(WEB_BUILD_SH), "demo", "--opt", "--out", to_posix(out_dir)],
                cwd=str(ws),
                env=env,
                capture_output=True,
                text=True,
            )
            self.assertEqual(proc.returncode, 0, f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}")

            dirs = sorted(d.name for d in (out_dir / "snippets").iterdir() if d.is_dir())
            self.assertEqual(len(dirs), 1)
            new_folder = dirs[0]
            self.assertRegex(new_folder, r"^rune-[0-9a-f]{16}$")
            self.assertNotEqual(new_folder, "rune-0123456789abcdef")

            # Confirm patching ran BEFORE wasm-opt!
            self.assertTrue(opt_seen_wasm.is_file(), "stub wasm-opt must have run")
            self.assertEqual(
                parse_import_modules(opt_seen_wasm.read_bytes()),
                [(f"./snippets/{new_folder}/bridge.js", "ping")],
            )

            # Confirm index.html ?v= hashes the patched _bg.wasm (not unpatched).
            patched_hash = hashlib.sha256((out_dir / "app_bg.wasm").read_bytes()).hexdigest()[:16]
            unpatched_hash = hashlib.sha256(unpatched_wasm).hexdigest()[:16]
            self.assertNotEqual(patched_hash, unpatched_hash)
            html = (out_dir / "index.html").read_text(encoding="utf-8")
            self.assertIn(f"./app_bg.wasm?v={patched_hash}", html)
            self.assertNotIn(f"./app_bg.wasm?v={unpatched_hash}", html)


class WebBuildWatchTests(unittest.TestCase):
    @staticmethod
    def _load_scan(meta: dict[str, object], out: Path, cwd: Path):
        script = WEB_BUILD_SH.read_text(encoding="utf-8")
        match = re.search(
            r"wait_for_change\(\)\s*\{.*?<<'PY'\r?\n(.*?)\r?\nPY\r?\n\}",
            script,
            re.DOTALL,
        )
        if match is None:
            raise AssertionError(f"could not locate wait_for_change Python heredoc in {WEB_BUILD_SH}")
        header = match.group(1).split("\nfirst = scan()", 1)[0]
        ns: dict[str, object] = {}
        prev_argv = sys.argv
        prev_meta = os.environ.get("META")
        try:
            sys.argv = ["-", str(out), "0"]
            os.environ["META"] = json.dumps(meta)
            exec(compile(header, f"{WEB_BUILD_SH}:wait_for_change", "exec"), ns)
        finally:
            sys.argv = prev_argv
            if prev_meta is None:
                os.environ.pop("META", None)
            else:
                os.environ["META"] = prev_meta
        raw_scan = ns["scan"]

        def scan() -> set[str]:
            prev_cwd = os.getcwd()
            try:
                os.chdir(cwd)
                return {os.path.relpath(p, cwd).replace("\\", "/") for p in raw_scan()}
            finally:
                os.chdir(prev_cwd)

        return scan

    def test_wait_for_change_excludes_custom_target_dir_without_hiding_root(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            def make_ws(name: str, target_rel: str, out_rel: str = "dist", pkg_sub: str = ""):
                ws = root / name
                pkg = ws / pkg_sub if pkg_sub else ws
                (pkg / "src").mkdir(parents=True)
                (ws / "Cargo.toml").write_text('[package]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8")
                (ws / "Cargo.lock").write_text("", encoding="utf-8")
                (pkg / "src" / "main.rs").write_text("fn main() {}\n", encoding="utf-8")
                if pkg_sub:
                    (pkg / "Cargo.toml").write_text('[package]\nname = "demo"\nversion = "0.1.0"\n', encoding="utf-8")
                meta = {
                    "workspace_root": str(ws),
                    "target_directory": str(ws / target_rel),
                    "packages": [{"name": "demo", "manifest_path": str(pkg / "Cargo.toml")}],
                }
                return ws, pkg, meta, ws / out_rel

            def touch(path: Path) -> None:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text("x", encoding="utf-8")

            # Custom target dir + prefix collision sibling + default target/out/dot exclusions.
            ws, _, meta, out = make_ws("prefix", "build-cache")
            touch(ws / "build-cache" / "demo.wasm")
            touch(ws / "build-cache-2" / "keep.rs")
            touch(ws / "target" / "ignored.rlib")
            touch(ws / "dist" / "app.js")
            touch(ws / ".git" / "HEAD")
            self.assertEqual(
                self._load_scan(meta, out, ws)(),
                {"Cargo.toml", "Cargo.lock", "src/main.rs", "build-cache-2/keep.rs"},
            )

            # Custom target dir with spaces.
            ws, _, meta, out = make_ws("spaces", "my target")
            touch(ws / "my target" / "demo.wasm")
            touch(ws / "my target-2" / "keep.rs")
            self.assertEqual(
                self._load_scan(meta, out, ws)(),
                {"Cargo.toml", "Cargo.lock", "src/main.rs", "my target-2/keep.rs"},
            )

            # Late-created (initially non-existent) custom target dir.
            ws, _, meta, out = make_ws("late", "lazy target")
            scan = self._load_scan(meta, out, ws)
            before = scan()
            touch(ws / "lazy target" / "late.wasm")
            self.assertEqual(scan(), before)

            # target_directory == package root and --out == package root still watch src/main.rs,
            # while pruning excluded subdirectories.
            ws, pkg, meta, out = make_ws("eq-target", "pkg", out_rel="pkg/dist", pkg_sub="pkg")
            touch(pkg / "dist" / "app.js")
            seen = self._load_scan(meta, out, ws)()
            self.assertIn("pkg/src/main.rs", seen)
            self.assertNotIn("pkg/dist/app.js", seen)

            ws, pkg, meta, out = make_ws("eq-out", "pkg/build-cache", out_rel="pkg", pkg_sub="pkg")
            touch(pkg / "build-cache" / "demo.wasm")
            seen = self._load_scan(meta, out, ws)()
            self.assertIn("pkg/src/main.rs", seen)
            self.assertNotIn("pkg/build-cache/demo.wasm", seen)

            # target_directory as strict parent of package root still watches src/main.rs.
            ws, _, meta, out = make_ws("parent", ".", pkg_sub="pkg")
            touch(ws / "debug" / "outside.o")
            seen = self._load_scan(meta, out, ws)()
            self.assertIn("pkg/src/main.rs", seen)
            self.assertNotIn("debug/outside.o", seen)


if __name__ == "__main__":
    unittest.main()