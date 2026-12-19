#!/usr/bin/env python3
"""Unit tests for scripts/check_android_so.py."""

from contextlib import redirect_stdout
import io
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check_android_so as mod


class CheckAndroidSoTests(unittest.TestCase):
    def test_parse_dt_needed_deduplicates_entries(self):
        readelf = """
Dynamic section at offset 0x1000 contains 5 entries:
  Tag                Type       Name/Value
 0x0000000000000001 (NEEDED)   Shared library: [libandroid.so]
 0x0000000000000001 (NEEDED)   Shared library: [liblog.so]
 0x0000000000000001 (NEEDED)   Shared library: [libc.so]
 0x0000000000000001 (NEEDED)   Shared library: [libc.so]
 0x000000000000000e (SONAME)   Library soname: [libandroid_hello.so]
"""
        self.assertEqual(mod.parse_dt_needed(readelf), ["libandroid.so", "liblog.so", "libc.so"])

    def test_parse_nm_distinguishes_strong_and_weak_undefined(self):
        nm_undef = """
                 U ANativeWindow_fromSurface
                 U android_main
                 U memcpy@LIBC
                 w __cxa_atexit@LIBC
                 w android_set_abort_message
"""
        self.assertEqual(
            mod.parse_nm_undefined(nm_undef),
            {"ANativeWindow_fromSurface", "android_main", "memcpy"},
        )

    def test_fails_when_android_main_is_undefined(self):
        so = Path("libandroid_hello.so")
        fake_outputs = {
            ("llvm-nm", "-D", "--defined-only", str(so)): """
0000000000010000 T JNI_OnLoad
0000000000010100 T ANativeActivity_onCreate
""",
            ("llvm-nm", "-D", "--undefined-only", str(so)): """
                 U ANativeWindow_fromSurface
                 U android_main
                 U memcpy@LIBC
                 w __cxa_atexit@LIBC
""",
            ("llvm-readelf", "-d", str(so)): """
 0x0000000000000001 (NEEDED) Shared library: [libandroid.so]
 0x0000000000000001 (NEEDED) Shared library: [libc.so]
""",
            ("llvm-nm", "-D", "--defined-only", str(Path("ndk/libandroid.so"))): """
0000000000000500 T ANativeWindow_fromSurface
""",
            ("llvm-readelf", "-d", str(Path("ndk/libandroid.so"))): "",
            ("llvm-nm", "-D", "--defined-only", str(Path("ndk/libc.so"))): """
0000000000000800 T memcpy@@LIBC
""",
            ("llvm-readelf", "-d", str(Path("ndk/libc.so"))): "",
        }
        errors, _, _ = mod.verify_android_so(
            so_path=so,
            clang="x86_64-linux-android35-clang",
            nm="llvm-nm",
            readelf="llvm-readelf",
            require_symbols=["JNI_OnLoad"],
            runner=lambda cmd: fake_outputs[tuple(cmd)],
            resolve_lib=lambda lib: Path(f"ndk/{lib}"),
        )
        self.assertEqual(
            errors,
            ["unresolved strong undefined symbol in libandroid_hello.so: android_main"],
        )

    def test_passes_when_android_main_is_defined_and_transitive_libs_resolve(self):
        so = Path("libandroid_hello.so")
        fake_outputs = {
            ("llvm-nm", "-D", "--defined-only", str(so)): """
0000000000010000 T JNI_OnLoad
0000000000010100 T ANativeActivity_onCreate
0000000000010200 T android_main
""",
            ("llvm-nm", "-D", "--undefined-only", str(so)): """
                 U ANativeWindow_fromSurface
                 U __android_log_write
                 U memcpy@LIBC
                 w __cxa_atexit@LIBC
""",
            ("llvm-readelf", "-d", str(so)): """
 0x0000000000000001 (NEEDED) Shared library: [libandroid.so]
 0x0000000000000001 (NEEDED) Shared library: [libc.so]
""",
            ("llvm-nm", "-D", "--defined-only", str(Path("ndk/libandroid.so"))): """
0000000000000500 T ANativeWindow_fromSurface
""",
            ("llvm-readelf", "-d", str(Path("ndk/libandroid.so"))): """
 0x0000000000000001 (NEEDED) Shared library: [liblog.so]
""",
            ("llvm-nm", "-D", "--defined-only", str(Path("ndk/liblog.so"))): """
0000000000000600 T __android_log_write
""",
            ("llvm-readelf", "-d", str(Path("ndk/liblog.so"))): "",
            ("llvm-nm", "-D", "--defined-only", str(Path("ndk/libc.so"))): """
0000000000000800 T memcpy@@LIBC
""",
            ("llvm-readelf", "-d", str(Path("ndk/libc.so"))): "",
        }
        errors, undef_count, lib_count = mod.verify_android_so(
            so_path=so,
            clang="x86_64-linux-android35-clang",
            nm="llvm-nm",
            readelf="llvm-readelf",
            require_symbols=["JNI_OnLoad"],
            runner=lambda cmd: fake_outputs[tuple(cmd)],
            resolve_lib=lambda lib: Path(f"ndk/{lib}"),
        )
        self.assertEqual(errors, [])
        self.assertEqual(undef_count, 3)
        self.assertEqual(lib_count, 3)

    def test_fails_when_required_export_or_dt_needed_missing(self):
        so = Path("libandroid_hello.so")
        fake_outputs = {
            ("llvm-nm", "-D", "--defined-only", str(so)): "",
            ("llvm-nm", "-D", "--undefined-only", str(so)): "",
            ("llvm-readelf", "-d", str(so)): """
 0x0000000000000001 (NEEDED) Shared library: [libmissing.so]
""",
        }
        errors, _, _ = mod.verify_android_so(
            so_path=so,
            clang="x86_64-linux-android35-clang",
            nm="llvm-nm",
            readelf="llvm-readelf",
            require_symbols=["JNI_OnLoad"],
            runner=lambda cmd: fake_outputs[tuple(cmd)],
            resolve_lib=lambda _lib: None,
        )
        self.assertEqual(
            errors,
            [
                "required exported symbol missing from libandroid_hello.so: JNI_OnLoad",
                "DT_NEEDED library not found in NDK sysroot: libmissing.so",
            ],
        )

    def test_parse_nm_tls_keys_counts_unique_data_symbols_only(self):
        nm_symtab = """
0000000000010000 T JNI_OnLoad
0000000000010100 t std::sys::thread_local::os::Storage<core::cell::Cell<u64>>::get
0000000000010200 t std::sys::thread_local::key::racy::LazyKey::lazy_init
0000000000010300 t rune_perf::ALLOCATED_AT::__getit
0000000000010400 T rune_perf::ALLOCATED_AT::__getit::RUST_STD_INTERNAL_VAL
0000000000020000 b _ZN9rune_perf12ALLOCATED_AT7__getit21RUST_STD_INTERNAL_VAL17h0123456789abcdefE
0000000000020000 b _ZN9rune_perf12ALLOCATED_AT7__getit21RUST_STD_INTERNAL_VAL17h0123456789abcdefE
0000000000020008 b _ZN9procwatch5alloc8COUNTERS7__getit21RUST_STD_INTERNAL_VAL17hfedcba9876543210E.llvm.42
0000000000020010 d _RNvNtCs1234_9rune_wgsl5check7__getit21RUST_STD_INTERNAL_VAL
0000000000020018 b <rune_core::Foo>::bar::{{closure}}::X::__getit::RUST_STD_INTERNAL_VAL
0000000000020020 b _ZN3foo24MY_RUST_STD_INTERNAL_VAL17h0123456789abcdefE
"""
        keys, has_symtab = mod.parse_nm_tls_keys(nm_symtab)
        self.assertTrue(has_symtab)
        self.assertEqual(
            keys,
            [
                "<rune_core::Foo>::bar::{{closure}}::X::__getit::RUST_STD_INTERNAL_VAL",
                "_RNvNtCs1234_9rune_wgsl5check7__getit21RUST_STD_INTERNAL_VAL",
                "_ZN9procwatch5alloc8COUNTERS7__getit21RUST_STD_INTERNAL_VAL17hfedcba9876543210E.llvm.42",
                "_ZN9rune_perf12ALLOCATED_AT7__getit21RUST_STD_INTERNAL_VAL17h0123456789abcdefE",
            ],
        )

    def test_inspect_tls_keys_handles_stripped_and_errors(self):
        so = Path("libstripped.so")
        self.assertIsNone(mod.inspect_tls_keys(so, "llvm-nm", runner=lambda _cmd: ""))

        def no_symbols(_cmd):
            raise RuntimeError("command failed (llvm-nm --defined-only libstripped.so): no symbols")

        self.assertIsNone(mod.inspect_tls_keys(so, "llvm-nm", runner=no_symbols))

        def corrupt(_cmd):
            raise RuntimeError("command failed: truncated ELF file")

        with self.assertRaises(RuntimeError):
            mod.inspect_tls_keys(so, "llvm-nm", runner=corrupt)

    def test_verify_android_so_max_tls_keys_enforced_and_optional(self):
        so = Path("libandroid_hello.so")
        base_outputs = {
            ("llvm-nm", "-D", "--defined-only", str(so)): "00001000 T JNI_OnLoad\n",
            ("llvm-nm", "-D", "--undefined-only", str(so)): "",
            ("llvm-readelf", "-d", str(so)): "",
        }
        # Default max_tls_keys=None does not invoke --defined-only without -D.
        errors, _, _ = mod.verify_android_so(
            so_path=so,
            clang="clang",
            nm="llvm-nm",
            readelf="llvm-readelf",
            require_symbols=["JNI_OnLoad"],
            runner=lambda cmd: base_outputs[tuple(cmd)],
        )
        self.assertEqual(errors, [])

        symtab_outputs = dict(base_outputs)
        symtab_outputs[("llvm-nm", "--defined-only", str(so))] = """
00001000 T JNI_OnLoad
00002000 b _ZN1a1X7__getit21RUST_STD_INTERNAL_VAL17h0000000000000001E
00002008 b _ZN1a1Y7__getit21RUST_STD_INTERNAL_VAL17h0000000000000002E
"""
        errors, _, _ = mod.verify_android_so(
            so_path=so,
            clang="clang",
            nm="llvm-nm",
            readelf="llvm-readelf",
            max_tls_keys=2,
            runner=lambda cmd: symtab_outputs[tuple(cmd)],
        )
        self.assertEqual(errors, [])

        errors, _, _ = mod.verify_android_so(
            so_path=so,
            clang="clang",
            nm="llvm-nm",
            readelf="llvm-readelf",
            max_tls_keys=1,
            runner=lambda cmd: symtab_outputs[tuple(cmd)],
        )
        self.assertEqual(len(errors), 1)
        self.assertIn("defines 2 std::thread_local! TLS key symbol(s), exceeding --max-tls-keys 1", errors[0])

    def test_main_reports_tls_keys_and_skips_stripped(self):
        with tempfile.TemporaryDirectory() as tmp:
            so = Path(tmp) / "libapp.so"
            so.write_bytes(b"\x7fELF")

            def fake_run_unstripped(cmd):
                if cmd[:3] == ["llvm-nm", "-D", "--defined-only"]:
                    return "00001000 T JNI_OnLoad\n"
                if cmd[:3] == ["llvm-nm", "-D", "--undefined-only"]:
                    return ""
                if cmd[:2] == ["llvm-readelf", "-d"]:
                    return ""
                if cmd[:2] == ["llvm-nm", "--defined-only"]:
                    return "00001000 T JNI_OnLoad\n00002000 b std::foo::__getit::RUST_STD_INTERNAL_VAL\n"
                raise AssertionError(f"unexpected cmd: {cmd}")

            buf = io.StringIO()
            with mock.patch.object(mod, "run_tool", side_effect=fake_run_unstripped), redirect_stdout(buf):
                rc = mod.main(["--so", str(so), "--clang", "clang", "--nm", "llvm-nm", "--readelf", "llvm-readelf", "--max-tls-keys", "24"])
            self.assertEqual(rc, 0)
            self.assertIn("TLS keys: 1/24", buf.getvalue())

            def fake_run_stripped(cmd):
                if cmd[:2] == ["llvm-nm", "--defined-only"]:
                    return ""
                return fake_run_unstripped(cmd)

            buf = io.StringIO()
            with mock.patch.object(mod, "run_tool", side_effect=fake_run_stripped), redirect_stdout(buf):
                rc = mod.main(["--so", str(so), "--clang", "clang", "--nm", "llvm-nm", "--readelf", "llvm-readelf", "--max-tls-keys", "24"])
            self.assertEqual(rc, 0)
            self.assertIn("skipped (stripped .so has no .symtab)", buf.getvalue())


if __name__ == "__main__":
    unittest.main()
