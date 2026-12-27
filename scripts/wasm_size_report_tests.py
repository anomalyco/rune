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
            self.assertEqual(report["text_full"]["bytes"], 243)
            self.assertEqual(report["text_full"]["functions"], 2)
            self.assertEqual([c["crate"] for c in report["text_full"]["crates"]], ["rune_text"])

            text_out = io.StringIO()
            with contextlib.redirect_stdout(text_out):
                rc = mod.main(["--wasm", str(stripped_path), "--named", str(named_path), "--no-twiggy"])
            self.assertEqual(rc, 0)
            self.assertIn(
                "  text-full subtotal: 243 bytes (36.4% of code, 2 functions; rune_text 243)",
                text_out.getvalue(),
            )

            # Stripped wasm without a name section reports text_full as null and omits the line.
            stripped_json = io.StringIO()
            with contextlib.redirect_stdout(stripped_json):
                rc = mod.main(["--wasm", str(stripped_path), "--json", "--no-twiggy"])
            self.assertEqual(rc, 0)
            self.assertIsNone(json.loads(stripped_json.getvalue())["text_full"])

            stripped_text = io.StringIO()
            with contextlib.redirect_stdout(stripped_text):
                rc = mod.main(["--wasm", str(stripped_path), "--no-twiggy"])
            self.assertEqual(rc, 0)
            self.assertNotIn("text-full subtotal:", stripped_text.getvalue())

    def test_text_full_subtotal_includes_crates_outside_top_20(self) -> None:
        # 21 filler crates larger than rune_font and rune_justify so both fall outside crates[:20].
        bodies = [bytes([0x01]) * 50 for _ in range(21)] + [bytes([0x01]) * 20, bytes([0x01]) * 10]
        code = bytearray(encode_u32(len(bodies)))
        for body in bodies:
            code += encode_u32(len(body)) + body
        names = [(i, f"filler_{i:02d}::run") for i in range(21)] + [
            (21, "rune_font::shape::run"),
            (22, "rune_justify::break_lines"),
        ]
        wasm = HEADER + encode_section(10, bytes(code)) + encode_name_section(names)
        with tempfile.TemporaryDirectory() as tmp:
            wpath = Path(tmp) / "many.wasm"
            wpath.write_bytes(wasm)
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                rc = mod.main(["--wasm", str(wpath), "--json", "--no-twiggy"])
            self.assertEqual(rc, 0)
            rep = json.loads(out.getvalue())
            self.assertEqual(len(rep["crates"]), 20)
            self.assertEqual(rep["text_full"]["bytes"], 21 + 11)
            self.assertEqual(rep["text_full"]["functions"], 2)
            self.assertEqual(
                [c["crate"] for c in rep["text_full"]["crates"]],
                ["rune_font", "rune_justify"],
            )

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

    def test_v0_disambiguators_and_full_symbol_matrix(self) -> None:
        cases = [
            # 16-hex, 15-hex, and 1-hex v0 crate disambiguators
            (
                "rune[a1b2c3d4e5f60718]::runtime::paint::draw",
                "rune::runtime::paint::draw",
                "rune",
            ),
            (
                "rune_render[a1b2c3d4e5f6071]::gpu::submit",
                "rune_render::gpu::submit",
                "rune_render",
            ),
            (
                "rune_kit[f]::button::render",
                "rune_kit::button::render",
                "rune_kit",
            ),
            # <Type<OtherCrate::G>>::method and <Type as OtherCrate::Trait>::method
            (
                "<rune[1234abcd]::Cache<other_crate[9a0b]::Entry>>::get",
                "<rune::Cache<other_crate::Entry>>::get",
                "rune",
            ),
            (
                "<Type<other_crate[9a0b]::G>>::method",
                "<Type<other_crate::G>>::method",
                "<extern>",
            ),
            (
                "<Type as other_crate[5678ef01]::Trait>::method",
                "<Type as other_crate::Trait>::method",
                "other_crate",
            ),
            # <[f32] as rune_math::SimdSlice>::sum preserving [f32] / [f64]
            (
                "<[f32] as rune_math[abc123def456]::SimdSlice>::sum",
                "<[f32] as rune_math::SimdSlice>::sum",
                "rune_math",
            ),
            (
                "<[f64] as rune_math[abc123def456]::SimdSlice>::dot",
                "<[f64] as rune_math::SimdSlice>::dot",
                "rune_math",
            ),
            # Function pointer arrow `->` inside angle-bracketed impl
            (
                "<fn(core[1234567890abcdef]::Fmt) -> core[1234567890abcdef]::Res as rune[fedcba9876543210]::FmtFn>::call",
                "<fn(core::Fmt) -> core::Res as rune::FmtFn>::call",
                "rune",
            ),
            # Higher-ranked trait bound for<'a> and reference/dyn qualifiers
            (
                "<&mut dyn for<'a> rune[abcdef0123456789]::Widget<'a>>::paint",
                "<&mut dyn for<'a> rune::Widget<'a>>::paint",
                "rune",
            ),
            (
                "<&'a mut dyn for<'b, 'c> rune[f]::Widget<'b>>::paint",
                "<&'a mut dyn for<'b, 'c> rune::Widget<'b>>::paint",
                "rune",
            ),
            # Char-literal and quoted-string const generics without eating lifetimes
            (
                "<Scanner<'<'> as rune_svg[12345678]::Parse>::parse",
                "<Scanner<'<'> as rune_svg::Parse>::parse",
                "rune_svg",
            ),
            (
                "<Scanner<'>'> as rune_svg[12345678]::Parse>::parse",
                "<Scanner<'>'> as rune_svg::Parse>::parse",
                "rune_svg",
            ),
            (
                r"<Scanner<'\''> as rune_svg[12345678]::Parse>::parse",
                r"<Scanner<'\''> as rune_svg::Parse>::parse",
                "rune_svg",
            ),
            (
                r"<Scanner<'\\'> as rune_svg[12345678]::Parse>::parse",
                r"<Scanner<'\\'> as rune_svg::Parse>::parse",
                "rune_svg",
            ),
            (
                r'<ConstStr<"a\" > as evil::X"> as rune_svg[12345678]::Parse>::parse',
                r'<ConstStr<"a\" > as evil::X"> as rune_svg::Parse>::parse',
                "rune_svg",
            ),
            # Free closure
            (
                "rune[a1b2c3d4e5f60718]::runtime::spawn::{closure#0}",
                "rune::runtime::spawn::{closure#0}",
                "rune",
            ),
            # Nested <<...>> closures/futures
            (
                "<<rune[a1b2c3d4e5f60718]::RuntimeCore>::build::{closure#0} as core[0123456789abcdef]::future::Future>::poll",
                "<<rune::RuntimeCore>::build::{closure#0} as core::future::Future>::poll",
                "rune",
            ),
            (
                "<<str as rune_text[1234567890abcdef]::Measure>::measure::{closure#0} as core[fedcba9876543210]::ops::FnMut<()>>::call_mut",
                "<<str as rune_text::Measure>::measure::{closure#0} as core::ops::FnMut<()>>::call_mut",
                "rune_text",
            ),
            # std / core / alloc
            (
                "std[1122334455667788]::panicking::begin_panic",
                "std::panicking::begin_panic",
                "std",
            ),
            (
                "core[2233445566778899]::fmt::write",
                "core::fmt::write",
                "core",
            ),
            (
                "alloc[33445566778899aa]::raw_vec::finish_grow",
                "alloc::raw_vec::finish_grow",
                "alloc",
            ),
            # dlmalloc[hash]::... vs raw C dlmalloc
            (
                "dlmalloc[0123456789abcdef]::dlmalloc::Dlmalloc::malloc",
                "dlmalloc::dlmalloc::Dlmalloc::malloc",
                "dlmalloc",
            ),
            (
                "dlmalloc",
                "dlmalloc",
                "<extern>",
            ),
            # Runtime, wasm_bindgen, and non-Rust bracketed C symbols
            (
                "__wasm_call_ctors",
                "__wasm_call_ctors",
                "<runtime>",
            ),
            (
                "__wbindgen_malloc",
                "__wbindgen_malloc",
                "wasm_bindgen",
            ),
            (
                "c_sym[deadbeef]",
                "c_sym[deadbeef]",
                "<extern>",
            ),
            # Quoted const-generic literals preserve crate[hex]:: contents verbatim
            (
                'rune[a1b2]::Tag<"crate[abc]::x">::run',
                'rune::Tag<"crate[abc]::x">::run',
                "rune",
            ),
            (
                '<ConstStr<"crate[abc]::x"> as rune_svg[1234]::Parse>::parse',
                '<ConstStr<"crate[abc]::x"> as rune_svg::Parse>::parse',
                "rune_svg",
            ),
            (
                """<Scanner<'"'> as rune_svg[1234]::Parse>::parse""",
                """<Scanner<'"'> as rune_svg::Parse>::parse""",
                "rune_svg",
            ),
            # Explicit type-prefix parity: #[splat], *const, *mut, impl, '_
            (
                "<#[splat] rune_math[abc123]::Vec4>::splat",
                "<#[splat] rune_math::Vec4>::splat",
                "rune_math",
            ),
            (
                "<*const rune_gpu[deadbeef]::RawBuf>::addr",
                "<*const rune_gpu::RawBuf>::addr",
                "rune_gpu",
            ),
            (
                "<*mut rune_gpu[deadbeef]::RawBuf>::write",
                "<*mut rune_gpu::RawBuf>::write",
                "rune_gpu",
            ),
            (
                "<impl rune_kit[f]::Theme as core[1234]::clone::Clone>::clone",
                "<impl rune_kit::Theme as core::clone::Clone>::clone",
                "rune_kit",
            ),
            (
                "<&'_ mut rune_text[1234]::Span<'_>>::len",
                "<&'_ mut rune_text::Span<'_>>::len",
                "rune_text",
            ),
            # Legacy mangled (including generic $u...$ and $SP$ escapes) and already-demangled legacy
            (
                "_ZN4rune7runtime14foo$u7b$0$u7d$17h0123456789abcdefE",
                "rune::runtime::foo{0}",
                "rune",
            ),
            (
                "_ZN4rune7runtime7at$SP$017h0123456789abcdefE",
                "rune::runtime::at@0",
                "rune",
            ),
            (
                "rune::runtime::paint::draw::h0123456789abcdef",
                "rune::runtime::paint::draw",
                "rune",
            ),
            # Raw v0 mangled paths including closure namespace NC0... fallback
            (
                "_RNvC4rune3foo",
                "rune::foo",
                "rune",
            ),
            (
                "_RNvCs1234_10read_fonts5table4head",
                "read_fonts::table",
                "read_fonts",
            ),
            (
                "_RNC0_Cs1234_9rune_text",
                "rune_text::_RNC0_Cs1234_9rune_text",
                "rune_text",
            ),
        ]
        for raw, expected_demangled, expected_crate in cases:
            with self.subTest(symbol=raw):
                self.assertEqual(mod.demangle(raw), expected_demangled)
                self.assertEqual(mod.crate_of(raw), expected_crate)

        self.assertEqual(mod.crate_of(""), "<unnamed>")

        # Deeply nested angle brackets respect depth bound
        deep = "<<<<<<<<<<rune[a]::X>::a>::b>::c>::d>::e>::f>::g>::h>::i>::j"
        self.assertIsInstance(mod.crate_of(deep), str)

    def test_v0_demangled_wasm_end_to_end_round_trip(self) -> None:
        funcs = [
            (300, "rune[a1b2c3d4e5f60718]::runtime::paint::draw"),
            (220, "<<rune[a1b2c3d4e5f60718]::RuntimeCore>::build::{closure#0} as core[0123456789abcdef]::future::Future>::poll"),
            (180, "<<str as rune_text[1234567890abcdef]::Measure>::measure::{closure#0} as core[fedcba9876543210]::ops::FnMut<()>>::call_mut"),
            (150, "<[f32] as rune_math[abc123def456789]::SimdSlice>::sum"),
            (120, "<fn(core[1234567890abcdef]::Fmt) -> core[1234567890abcdef]::Res as rune[fedcba9876543210]::FmtFn>::call"),
            (100, "<&mut dyn for<'a> rune_kit[f]::Widget<'a>>::paint"),
            (90, "dlmalloc[0123456789abcdef]::dlmalloc::Dlmalloc::malloc"),
            (60, "__wbindgen_malloc"),
            (50, "__wasm_call_ctors"),
            (40, "dlmalloc"),
        ]
        code = bytearray(encode_u32(len(funcs)))
        names: list[tuple[int, str]] = []
        for idx, (size, name) in enumerate(funcs):
            code += encode_u32(size) + bytes([0x01]) * size
            names.append((idx, name))
        wasm_blob = HEADER + encode_section(10, bytes(code)) + encode_name_section(names)

        with tempfile.TemporaryDirectory() as tmp:
            wasm_path = Path(tmp) / "v0_app_bg.wasm"
            wasm_path.write_bytes(wasm_blob)
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                rc = mod.main(["--wasm", str(wasm_path), "--json", "--no-twiggy"])
            self.assertEqual(rc, 0)
            report = json.loads(out.getvalue())

        crates = {c["crate"]: c for c in report["crates"]}
        self.assertEqual(
            [c["crate"] for c in report["crates"]],
            ["rune", "rune_text", "rune_math", "rune_kit", "dlmalloc", "wasm_bindgen", "<runtime>", "<extern>"],
        )
        self.assertEqual(crates["rune"]["functions"], 3)
        self.assertEqual(crates["rune_text"]["functions"], 1)
        self.assertEqual(crates["rune_math"]["functions"], 1)
        self.assertEqual(crates["rune_kit"]["functions"], 1)
        self.assertEqual(crates["dlmalloc"]["functions"], 1)
        self.assertEqual(crates["<extern>"]["functions"], 1)
        self.assertEqual(crates["<extern>"]["bytes"], 41)

        for fn in report["top_functions"]:
            self.assertNotRegex(fn["name"], r"\[[0-9a-f]{1,16}\]::")
        self.assertTrue(
            any(fn["name"] == "<[f32] as rune_math::SimdSlice>::sum" for fn in report["top_functions"])
        )


    def test_max_fn_bytes_gate_passes_fails_and_validates_args(self) -> None:
        def build_wasm(entries: list[tuple[int, str]]) -> bytes:
            code = bytearray(encode_u32(len(entries)))
            names: list[tuple[int, str]] = []
            for idx, (size, name) in enumerate(entries):
                code += encode_u32(size) + bytes([0x01]) * size
                names.append((idx, name))
            return HEADER + encode_section(10, bytes(code)) + encode_name_section(names)

        main_wasm = build_wasm([
            (120, "rune[a1b2c3d4]::runtime::paint::build"),
            (40, "rune[a1b2c3d4]::runtime::frame::step_motion"),
        ])
        webgl_wasm = build_wasm([
            (200, "rune[a1b2c3d4]::runtime::paint::build_webgl_huge"),
        ])

        with tempfile.TemporaryDirectory() as tmp:
            main_path = Path(tmp) / "app.wasm"
            webgl_path = Path(tmp) / "app_webgl.wasm"
            main_path.write_bytes(main_wasm)
            webgl_path.write_bytes(webgl_wasm)

            # Pass when largest function body (size + 1-byte LEB prefix = 121 B) fits limit.
            out, err = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                rc = mod.main([
                    "--wasm", str(main_path), "--max-fn-bytes", "150", "--json", "--no-twiggy",
                ])
            self.assertEqual(rc, 0, err.getvalue())
            rep = json.loads(out.getvalue())
            self.assertEqual(rep["max_fn_bytes_limit"], 150)
            self.assertEqual(rep["oversized_functions"], [])
            self.assertGreater(rep["max_function_bytes"], 100)

            # Fail when main wasm exceeds limit (both JSON and text output).
            out, err = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                rc = mod.main([
                    "--wasm", str(main_path), "--max-fn-bytes", "100", "--json", "--no-twiggy",
                ])
            self.assertEqual(rc, 1)
            rep = json.loads(out.getvalue())
            self.assertEqual(len(rep["oversized_functions"]), 1)
            self.assertEqual(rep["oversized_functions"][0]["name"], "rune::runtime::paint::build")
            self.assertIn("rune::runtime::paint::build", err.getvalue())

            # Fail when only --webgl-wasm exceeds limit.
            out, err = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                rc = mod.main([
                    "--wasm", str(main_path),
                    "--webgl-wasm", str(webgl_path),
                    "--max-fn-bytes", "150",
                    "--no-twiggy",
                ])
            self.assertEqual(rc, 1)
            self.assertIn("rune::runtime::paint::build_webgl_huge", err.getvalue())

            # --max-fn-bytes must enforce shipped WASM body sizes even when --named has smaller bodies.
            shipped_big_stripped = mod.strip_name_section(build_wasm([
                (240, "rune[a1b2c3d4]::runtime::paint::build"),
                (40, "rune[a1b2c3d4]::runtime::frame::step_motion"),
            ]))
            named_small = build_wasm([
                (60, "rune[a1b2c3d4]::runtime::paint::build"),
                (40, "rune[a1b2c3d4]::runtime::frame::step_motion"),
            ])
            shipped_big_path = Path(tmp) / "shipped_big.wasm"
            named_small_path = Path(tmp) / "named_small.wasm"
            shipped_big_path.write_bytes(shipped_big_stripped)
            named_small_path.write_bytes(named_small)
            out, err = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                rc = mod.main([
                    "--wasm", str(shipped_big_path),
                    "--named", str(named_small_path),
                    "--max-fn-bytes", "150",
                    "--json",
                    "--no-twiggy",
                ])
            self.assertEqual(rc, 1)
            rep = json.loads(out.getvalue())
            self.assertGreater(rep["max_function_bytes"], 200)
            self.assertEqual(len(rep["oversized_functions"]), 1)
            self.assertEqual(rep["oversized_functions"][0]["name"], "rune::runtime::paint::build")
            self.assertGreater(rep["oversized_functions"][0]["bytes"], 200)
            self.assertIn("rune::runtime::paint::build", err.getvalue())

            # --named function-count mismatch fails cleanly under --max-fn-bytes.
            named_mismatch_path = Path(tmp) / "named_mismatch.wasm"
            named_mismatch_path.write_bytes(build_wasm([
                (60, "rune[a1b2c3d4]::runtime::paint::build"),
            ]))
            out, err = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                rc = mod.main([
                    "--wasm", str(shipped_big_path),
                    "--named", str(named_mismatch_path),
                    "--max-fn-bytes", "500",
                    "--no-twiggy",
                ])
            self.assertEqual(rc, 1)
            self.assertIn("mismatch", err.getvalue())

            # Invalid --max-fn-bytes values return exit code 2.
            for bad in ("0", "-10", "abc"):
                err = io.StringIO()
                with contextlib.redirect_stderr(err):
                    rc = mod.main(["--wasm", str(main_path), "--max-fn-bytes", bad])
                self.assertEqual(rc, 2, f"expected rc=2 for {bad}")

    def test_transfer_size_raw_size_and_brotli_fallback(self) -> None:
        import gzip
        from unittest import mock

        named = build_synthetic_wasm(include_name=True)
        stripped = mod.strip_name_section(named)
        self.assertLess(len(stripped), len(named))
        expected_gz_named = len(gzip.compress(named, compresslevel=9, mtime=0))
        expected_gz_stripped = len(gzip.compress(stripped, compresslevel=9, mtime=0))

        with tempfile.TemporaryDirectory() as tmp:
            named_path = Path(tmp) / "named.wasm"
            stripped_path = Path(tmp) / "stripped.wasm"
            bad_path = Path(tmp) / "bad.wasm"
            named_path.write_bytes(named)
            stripped_path.write_bytes(stripped)
            bad_path.write_bytes(b"\x00asm\x01\x00\x00\x00\x00\x10\x04name")

            def run_cli(args: list[str]) -> tuple[int, str, str]:
                out, err = io.StringIO(), io.StringIO()
                with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                    rc = mod.main(args)
                return rc, out.getvalue().strip(), err.getvalue()

            # --raw-size (with and without --strip)
            rc, out, err = run_cli(["--raw-size", str(named_path)])
            self.assertEqual((rc, out), (0, str(len(named))), err)
            rc, out, err = run_cli(["--raw-size", "--strip", str(named_path)])
            self.assertEqual((rc, out), (0, str(len(stripped))), err)
            rc, out, err = run_cli(["--raw-size", str(stripped_path)])
            self.assertEqual((rc, out), (0, str(len(stripped))), err)

            # --transfer-size --metric gzip (with and without --strip, --metric=gzip)
            rc, out, err = run_cli(["--transfer-size", "--metric", "gzip", str(named_path)])
            self.assertEqual((rc, out), (0, f"gzip {expected_gz_named} {len(named)}"), err)
            rc, out, err = run_cli(["--transfer-size", "--strip", "--metric=gzip", str(named_path)])
            self.assertEqual((rc, out), (0, f"gzip {expected_gz_stripped} {len(stripped)}"), err)

            # When brotli is available, default metric is brotli and explicit --metric works.
            with mock.patch.object(mod, "brotli_size", return_value=123):
                rc, out, err = run_cli(["--transfer-size", str(named_path)])
                self.assertEqual((rc, out), (0, f"brotli 123 {len(named)}"), err)
                rc, out, err = run_cli(["--transfer-size", "--strip", str(named_path)])
                self.assertEqual((rc, out), (0, f"brotli 123 {len(stripped)}"), err)
                rc, out, err = run_cli(["--transfer-size", "--metric", "brotli", str(named_path)])
                self.assertEqual((rc, out), (0, f"brotli 123 {len(named)}"), err)
                rc, out, err = run_cli(["--transfer-size", "--metric", "gzip", str(named_path)])
                self.assertEqual((rc, out), (0, f"gzip {expected_gz_named} {len(named)}"), err)

            # When brotli is unavailable, omitted --metric falls back to gzip-9; explicit brotli exits 1.
            with mock.patch.object(mod, "brotli_size", return_value=None):
                rc, out, err = run_cli(["--transfer-size", str(named_path)])
                self.assertEqual((rc, out), (0, f"gzip {expected_gz_named} {len(named)}"), err)
                rc, out, err = run_cli(["--transfer-size", "--strip", str(named_path)])
                self.assertEqual((rc, out), (0, f"gzip {expected_gz_stripped} {len(stripped)}"), err)
                rc, out, err = run_cli(["--transfer-size", "--metric", "brotli", str(named_path)])
                self.assertEqual(rc, 1)
                self.assertIn("brotli", err)
                # --brotli-size still fails closed with exit 1.
                rc, out, err = run_cli(["--brotli-size", str(named_path)])
                self.assertEqual(rc, 1)
                self.assertIn("brotli", err)

            # Missing brotli package and CLI causes brotli_size() to return None.
            with mock.patch.dict(sys.modules, {"brotli": None}), mock.patch.object(mod.shutil, "which", return_value=None):
                self.assertIsNone(mod.brotli_size(stripped))

            # Argument validation and malformed wasm handling.
            for bad_args in (
                ["--transfer-size"],
                ["--transfer-size", "--metric"],
                ["--transfer-size", "--metric", "zstd", str(named_path)],
                ["--transfer-size", "--metric=zstd", str(named_path)],
                ["--transfer-size", "--unknown", str(named_path)],
                ["--raw-size"],
                ["--raw-size", "--unknown", str(named_path)],
                ["--raw-size", str(named_path), "--metric", "invalid"],
            ):
                rc, _, err = run_cli(bad_args)
                self.assertEqual(rc, 2, f"expected rc=2 for {bad_args}, got {rc} ({err})")

            for malformed_args in (
                ["--transfer-size", "--strip", str(bad_path)],
                ["--raw-size", "--strip", str(bad_path)],
            ):
                rc, _, err = run_cli(malformed_args)
                self.assertEqual(rc, 1, f"expected rc=1 for {malformed_args}, got {rc} ({err})")

    def test_all_crates_panic_fmt_and_source_paths(self) -> None:
        self.assertEqual(mod.classify_panic_fmt_symbol("core::panicking::panic_fmt"), "panic")
        self.assertEqual(mod.classify_panic_fmt_symbol("rune::platform::web::panic_hook::install"), "panic")
        self.assertEqual(mod.classify_panic_fmt_symbol("<rune_text::Layout as core::fmt::Debug>::fmt"), "debug_fmt")
        self.assertEqual(mod.classify_panic_fmt_symbol("core::fmt::write"), "fmt")
        self.assertIsNone(mod.classify_panic_fmt_symbol("rune::runtime::paint::draw"))

        p1 = "crates/rune/src/lib.rs"
        p2 = "crates/rune-runtime/src/paint.rs"
        p3 = "/rustc/abc/library/core/src/panicking.rs"
        p4 = "my_app/src/main.rs"
        packed = f"value{p1}{p2}\x00{p3}\x00{p4}\x00bare.rs\x00{p1}".encode("ascii")

        names = [
            "core::panicking::panic_fmt",
            "rune::platform::web::panic_hook::install",
            "<rune_text::Layout as core::fmt::Debug>::fmt",
            "core::fmt::write",
        ] + [f"extra_{i:02d}::run" for i in range(22)]
        sizes = [50, 30, 40, 60] + [10] * 22
        code = bytearray(encode_u32(len(sizes)))
        for sz in sizes:
            code += encode_u32(sz) + bytes([0x01]) * sz
        wasm = (
            HEADER
            + encode_section(10, bytes(code))
            + encode_section(11, packed)
            + encode_name_section(list(enumerate(names)))
        )
        with tempfile.TemporaryDirectory() as tmp:
            wpath = Path(tmp) / "app_bg.wasm"
            wpath.write_bytes(wasm)
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                rc = mod.main(["--wasm", str(wpath), "--no-manifest", "--no-twiggy", "--json"])
            self.assertEqual(rc, 0)
            rep = json.loads(out.getvalue())
            self.assertEqual(len(rep["crates"]), 20)
            self.assertEqual(len(rep["all_crates"]), 25)
            self.assertEqual(rep["panic_fmt"]["panic"]["bytes"], 82)
            self.assertEqual(rep["panic_fmt"]["debug_fmt"]["bytes"], 41)
            self.assertEqual(rep["panic_fmt"]["fmt"]["bytes"], 102)
            self.assertEqual(rep["panic_fmt"]["total"]["bytes"], 184)
            self.assertEqual(rep["source_paths"]["count"], 5)
            self.assertEqual(rep["source_paths"]["unique_count"], 4)
            self.assertEqual(rep["source_paths"]["rune_count"], 3)
            self.assertEqual(rep["source_paths"]["rune_bytes"], len(p1) * 2 + len(p2))

            tout = io.StringIO()
            with contextlib.redirect_stdout(tout):
                rc = mod.main(["--wasm", str(wpath), "--no-manifest", "--no-twiggy"])
            self.assertEqual(rc, 0)
            self.assertIn("Panic/fmt: 184 bytes", tout.getvalue())
            self.assertIn("in 5 .rs paths", tout.getvalue())


if __name__ == "__main__":
    unittest.main()
