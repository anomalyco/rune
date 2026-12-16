#!/usr/bin/env python3
"""Unit tests for the Python fallback analyzer scripts/wasm-size-report.py."""

import contextlib
import importlib.machinery
import importlib.util
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
_SCRIPT = Path(__file__).with_name("wasm-size-report.py")
_LOADER = importlib.machinery.SourceFileLoader("wasm_size_report", str(_SCRIPT))
_SPEC = importlib.util.spec_from_loader(_LOADER.name, _LOADER)
assert _SPEC is not None
mod = importlib.util.module_from_spec(_SPEC)
_LOADER.exec_module(mod)

HEADER = b"\x00asm\x01\x00\x00\x00"


def encode_u32(n: int) -> bytes:
    out = bytearray()
    v = n & 0xFFFFFFFF
    while True:
        b = v & 0x7F
        v >>= 7
        if v:
            b |= 0x80
        out.append(b)
        if not v:
            break
    return bytes(out)


def encode_str(s: str) -> bytes:
    raw = s.encode("utf-8")
    return encode_u32(len(raw)) + raw


def encode_section(sid: int, payload: bytes) -> bytes:
    return bytes([sid]) + encode_u32(len(payload)) + payload


def encode_custom_section(name: str, body: bytes) -> bytes:
    return encode_section(0, encode_str(name) + body)


def encode_name_section(entries: list[tuple[int, str]]) -> bytes:
    sub = bytearray(encode_u32(len(entries)))
    for idx, name in entries:
        sub += encode_u32(idx) + encode_str(name)
    return encode_custom_section("name", bytes([1]) + encode_u32(len(sub)) + bytes(sub))


def build_synthetic_wasm(*, include_name: bool = True) -> bytes:
    # Import section with all 5 WebAssembly import kinds (2 imported functions total).
    imports = bytearray(encode_u32(6))
    imports += encode_str("env") + encode_str("log") + b"\x00" + encode_u32(0)
    imports += encode_str("env") + encode_str("now") + b"\x00" + encode_u32(1)
    # Table import with typed reference (0x63, heap type 0) and min/max limits.
    imports += encode_str("env") + encode_str("tbl") + b"\x01\x63\x00\x01" + encode_u32(1) + encode_u32(8)
    # Memory64 import (flags 0x05 = memory64 + has max).
    imports += encode_str("env") + encode_str("mem") + b"\x02\x05" + encode_u32(1) + encode_u32(16)
    # Global import with typed reference (0x64, heap type 0) + mutability 0x00.
    imports += encode_str("env") + encode_str("g") + b"\x03\x64\x00\x00"
    # Tag import (attribute 0x00 + type index 2).
    imports += encode_str("env") + encode_str("tag") + b"\x04\x00" + encode_u32(2)

    bodies = [
        bytes([0x01]) * 200,  # idx 2 -> rune
        bytes([0x01]) * 120,  # idx 3 -> rune
        bytes([0x01]) * 150,  # idx 4 -> rune_text (legacy trait impl)
        bytes([0x01]) * 90,   # idx 5 -> rune_text (v0 mangled)
        bytes([0x01]) * 60,   # idx 6 -> wasm_bindgen
        bytes([0x01]) * 40,   # idx 7 -> <unnamed>
    ]
    code = bytearray(encode_u32(len(bodies)))
    for body in bodies:
        code += encode_u32(len(body)) + body

    data = bytes([0x41]) * 128
    producers = encode_custom_section("producers", b"\x00")
    name_sec = (
        encode_name_section([
            (0, "env::log"),
            (2, "_ZN4rune7runtime5paint4draw17h0123456789abcdefE"),
            (3, "_ZN4rune6layout4flex17hfedcba9876543210E"),
            (4, "_ZN54_$LT$rune_text..Layout$u20$as$u20$core..fmt..Debug$GT$3fmt17h0011223344556677E"),
            (5, "_RNvCs1234_9rune_text5shape6layout"),
            (6, "__wbindgen_malloc"),
        ])
        if include_name
        else b""
    )
    return (
        HEADER
        + encode_section(2, bytes(imports))
        + encode_section(10, bytes(code))
        + encode_section(11, data)
        + producers
        + name_sec
    )


class WasmSizeReportPyTests(unittest.TestCase):
    def test_parses_all_import_kinds_and_aggregates_crates(self) -> None:
        named_wasm = build_synthetic_wasm(include_name=True)
        parsed = mod.parse_wasm(named_wasm)
        self.assertEqual(parsed["imported"], 2)
        self.assertTrue(parsed["has_name"])
        self.assertEqual(len(parsed["bodies"]), 6)

        stripped_wasm = mod.strip_name_section(named_wasm)
        self.assertLess(len(stripped_wasm), len(named_wasm))
        parsed_stripped = mod.parse_wasm(stripped_wasm)
        self.assertFalse(parsed_stripped["has_name"])
        self.assertTrue(any(name == "custom:producers" for _, name, _ in parsed_stripped["sections"]))
        self.assertEqual(mod.strip_name_section(stripped_wasm), stripped_wasm)

        with tempfile.TemporaryDirectory() as tmp:
            named_path = Path(tmp) / "named.wasm"
            stripped_path = Path(tmp) / "stripped.wasm"
            named_path.write_bytes(named_wasm)

            rc = mod.main(["--strip-name", str(named_path), str(stripped_path)])
            self.assertEqual(rc, 0)
            self.assertEqual(stripped_path.read_bytes(), stripped_wasm)

            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                rc = mod.main(["--wasm", str(stripped_path), "--named", str(named_path), "--json", "--no-twiggy"])
            self.assertEqual(rc, 0)
            report = json.loads(out.getvalue())
            self.assertEqual(report["sizes"]["raw"], len(stripped_wasm))
            self.assertEqual(report["imported_function_count"], 2)
            self.assertEqual(report["function_count"], 6)
            self.assertTrue(report["has_name_section"])
            self.assertEqual(
                [c["crate"] for c in report["crates"]],
                ["rune", "rune_text", "wasm_bindgen", "<unnamed>"],
            )
            self.assertEqual(report["crates"][0]["functions"], 2)
            self.assertEqual(report["crates"][1]["functions"], 2)
            self.assertGreater(report["crates"][0]["bytes"], report["crates"][1]["bytes"])

    def test_rejects_truncated_and_malformed_imports_without_overread(self) -> None:
        # Append a trailing custom section to every malformed import test so any missing
        # `q < pe` check would silently read past `pe` instead of raising ValueError.
        trailing = encode_custom_section("pad", b"\x00\x01\x02\x03\x04\x05\x06\x07")
        cases = [
            ("truncated module name", b"\x01\x05ab", "import module name"),
            ("truncated field name", b"\x01" + encode_str("e") + b"\x05x", "import field"),
            ("missing import kind byte", b"\x01" + encode_str("e") + encode_str("f"), "import field"),
            ("truncated func type index", b"\x01" + encode_str("e") + encode_str("f") + b"\x00", "LEB128"),
            ("truncated table valtype", b"\x01" + encode_str("e") + encode_str("f") + b"\x01", "value type"),
            ("truncated table ref heaptype", b"\x01" + encode_str("e") + encode_str("f") + b"\x01\x63", "LEB128"),
            ("truncated table limits flags", b"\x01" + encode_str("e") + encode_str("f") + b"\x01\x70", "limits"),
            ("truncated table limits min", b"\x01" + encode_str("e") + encode_str("f") + b"\x01\x70\x00", "LEB128"),
            ("truncated table limits max", b"\x01" + encode_str("e") + encode_str("f") + b"\x01\x70\x01\x01", "LEB128"),
            ("truncated memory limits flags", b"\x01" + encode_str("e") + encode_str("f") + b"\x02", "limits"),
            ("truncated memory limits min", b"\x01" + encode_str("e") + encode_str("f") + b"\x02\x00", "LEB128"),
            ("truncated memory limits max", b"\x01" + encode_str("e") + encode_str("f") + b"\x02\x01\x01", "LEB128"),
            ("truncated global valtype", b"\x01" + encode_str("e") + encode_str("f") + b"\x03", "value type"),
            ("truncated global ref heaptype", b"\x01" + encode_str("e") + encode_str("f") + b"\x03\x64", "LEB128"),
            ("truncated global mutability", b"\x01" + encode_str("e") + encode_str("f") + b"\x03\x7f", "mutability"),
            ("truncated tag attribute", b"\x01" + encode_str("e") + encode_str("f") + b"\x04", "tag attribute"),
            ("truncated tag type index", b"\x01" + encode_str("e") + encode_str("f") + b"\x04\x00", "LEB128"),
            ("unknown import kind 0x7f", b"\x01" + encode_str("e") + encode_str("f") + b"\x7f", "Unknown WebAssembly import kind 0x7f"),
            ("unknown import kind 0x05", b"\x01" + encode_str("e") + encode_str("f") + b"\x05\x00", "Unknown WebAssembly import kind 0x5"),
        ]
        for label, payload, expected in cases:
            for suffix in (b"", trailing):
                blob = HEADER + encode_section(2, payload) + suffix
                with self.subTest(case=label, trailing=bool(suffix)):
                    with self.assertRaises(ValueError) as ctx:
                        mod.parse_wasm(blob)
                    self.assertIn(expected, str(ctx.exception))

    def test_cli_returns_clean_error_on_malformed_imports(self) -> None:
        bad = HEADER + encode_section(2, b"\x01" + encode_str("e") + encode_str("f") + b"\x7f")
        with tempfile.TemporaryDirectory() as tmp:
            bad_path = Path(tmp) / "bad.wasm"
            bad_path.write_bytes(bad)
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                rc = mod.main(["--wasm", str(bad_path), "--json", "--no-twiggy"])
            self.assertEqual(rc, 1)
            self.assertIn("Unknown WebAssembly import kind 0x7f", err.getvalue())


    def test_split_manifest_json_and_text_reports_and_unsafe_path_rejection(self) -> None:
        main_wasm = mod.strip_name_section(build_synthetic_wasm(include_name=True))
        shared_wasm = HEADER + encode_section(11, bytes([0x42]) * 96)
        chunk_wasm = HEADER + encode_section(11, bytes([0x55]) * 240)
        with tempfile.TemporaryDirectory() as tmp:
            tdir = Path(tmp)
            main_path = tdir / "app_bg.wasm"
            shared_file = "shared.112233445566.wasm"
            chunk_file = "settings.aabbccddeeff.wasm"
            main_path.write_bytes(main_wasm)
            (tdir / shared_file).write_bytes(shared_wasm)
            (tdir / chunk_file).write_bytes(chunk_wasm)
            manifest = {
                "build_id": "0123456789abcdef",
                "main": {"file": "app_bg.wasm", "hash": "0" * 64, "raw_bytes": len(main_wasm), "brotli_bytes": 111},
                "shared": {
                    "name": "shared",
                    "file": shared_file,
                    "hash": "1" * 64,
                    "raw_bytes": len(shared_wasm),
                    "brotli_bytes": 44,
                    "imports": ["main"],
                    "split_points": [],
                },
                "chunks": [
                    {
                        "name": "settings",
                        "file": chunk_file,
                        "hash": "2" * 64,
                        "raw_bytes": len(chunk_wasm),
                        "brotli_bytes": 77,
                        "imports": ["main", "shared"],
                        "split_points": ["rune_split_settings"],
                    }
                ],
            }
            (tdir / "split-manifest.json").write_text(json.dumps(manifest), encoding="utf-8")

            out_json = io.StringIO()
            with contextlib.redirect_stdout(out_json):
                rc = mod.main(["--wasm", str(main_path), "--json", "--no-twiggy"])
            self.assertEqual(rc, 0)
            rep = json.loads(out_json.getvalue())
            self.assertEqual(rep["split"]["build_id"], "0123456789abcdef")
            self.assertEqual(rep["split"]["main"]["sizes"]["raw"], len(main_wasm))
            self.assertEqual(rep["split"]["shared"]["file"], shared_file)
            self.assertEqual(rep["split"]["shared"]["sizes"]["raw"], len(shared_wasm))
            self.assertEqual(rep["split"]["chunks"][0]["name"], "settings")
            self.assertEqual(rep["split"]["chunks"][0]["sizes"]["raw"], len(chunk_wasm))
            self.assertEqual(rep["split"]["totals"]["module_count"], 3)
            self.assertEqual(rep["split"]["totals"]["raw"], len(main_wasm) + len(shared_wasm) + len(chunk_wasm))
            self.assertIsNotNone(rep["split"]["totals"]["brotli"])

            out_text = io.StringIO()
            with contextlib.redirect_stdout(out_text):
                rc = mod.main(["--wasm", str(main_path), "--no-twiggy"])
            self.assertEqual(rc, 0)
            txt = out_text.getvalue()
            self.assertIn("Split chunks (build 0123456789abcdef):", txt)
            self.assertIn(shared_file, txt)
            self.assertIn(chunk_file, txt)
            self.assertIn("total (3 modules)", txt)

            out_no_manifest = io.StringIO()
            with contextlib.redirect_stdout(out_no_manifest):
                rc = mod.main(["--wasm", str(main_path), "--no-manifest", "--json", "--no-twiggy"])
            self.assertEqual(rc, 0)
            self.assertNotIn("split", json.loads(out_no_manifest.getvalue()))

            bad_manifest = tdir / "bad.json"
            bad_manifest.write_text(
                json.dumps({"build_id": "0123456789abcdef", "main": {"file": "app_bg.wasm"}, "chunks": [{"name": "x", "file": "../escape.wasm"}]}),
                encoding="utf-8",
            )
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                rc = mod.main(["--wasm", str(main_path), "--manifest", str(bad_manifest), "--json", "--no-twiggy"])
            self.assertEqual(rc, 1)
            self.assertIn("Unsafe filename", err.getvalue())


    def test_webgl_wasm_and_manifest_top_level_key(self):
        with tempfile.TemporaryDirectory() as tmp:
            tdir = Path(tmp)
            gpu_main = mod.strip_name_section(build_synthetic_wasm())
            gl_main = build_synthetic_wasm()
            chunk = mod.strip_name_section(build_synthetic_wasm())
            gpu_path = tdir / "app_bg.wasm"
            gl_path = tdir / "app-webgl_bg.wasm"
            gpu_path.write_bytes(gpu_main)
            gl_path.write_bytes(gl_main)
            (tdir / "settings.111111111111.wasm").write_bytes(chunk)
            (tdir / "settings.webgl.222222222222.wasm").write_bytes(chunk)
            gpu_man = tdir / "split-manifest.json"
            gl_man = tdir / "split-manifest-webgl.json"
            gpu_man.write_text(json.dumps({
                "build_id": "1111222233334444",
                "main": {"file": "app_bg.wasm", "raw_bytes": len(gpu_main)},
                "shared": None,
                "chunks": [{"name": "settings", "file": "settings.111111111111.wasm", "raw_bytes": len(chunk)}],
            }), encoding="utf-8")
            gl_man.write_text(json.dumps({
                "build_id": "5555666677778888",
                "chunk_tag": "webgl",
                "main": {"file": "app-webgl_bg.wasm", "raw_bytes": len(gl_main)},
                "shared": None,
                "chunks": [{"name": "settings", "file": "settings.webgl.222222222222.wasm", "raw_bytes": len(chunk)}],
            }), encoding="utf-8")
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = mod.main([
                    "--wasm", str(gpu_path), "--manifest", str(gpu_man),
                    "--webgl-wasm", str(gl_path), "--webgl-manifest", str(gl_man),
                    "--json", "--no-twiggy",
                ])
            self.assertEqual(rc, 0)
            data = json.loads(buf.getvalue())
            self.assertEqual(data["sizes"]["raw"], len(gpu_main))
            self.assertEqual(data["split"]["build_id"], "1111222233334444")
            self.assertEqual(data["webgl"]["sizes"]["raw"], len(gl_main))
            self.assertEqual(data["webgl"]["split"]["build_id"], "5555666677778888")
            self.assertEqual(data["webgl"]["split"]["chunks"][0]["file"], "settings.webgl.222222222222.wasm")

if __name__ == "__main__":
    unittest.main()
