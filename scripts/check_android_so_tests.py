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
0000000000010010 T rust_begin_unwind
0000000000010100 t std::sys::thread_local::os::Storage<core::cell::Cell<u64>>::get
0000000000010200 t std::sys::thread_local::key::racy::LazyKey::lazy_init
0000000000010300 t rune_perf::ALLOCATED_AT::__getit
0000000000010400 T rune_perf::ALLOCATED_AT::__getit::__RUST_STD_INTERNAL_VAL
0000000000010410 t _RNvXs0_NtCs1234_3std9panicking11panic_count7__getit023___RUST_STD_INTERNAL_VAL
0000000000020000 d _RNvXs0_NtCs1234_3std9panicking11panic_count17LOCAL_PANIC_COUNT023___RUST_STD_INTERNAL_VAL
0000000000020000 d _RNvXs0_NtCs1234_3std9panicking11panic_count17LOCAL_PANIC_COUNT023___RUST_STD_INTERNAL_VAL
0000000000020008 D _RNvNtCs1234_9rune_wgsl5check12TEX_BUILTINS7__getit23___RUST_STD_INTERNAL_VAL.llvm.7
0000000000020010 b _ZN9rune_perf12ALLOCATED_AT7__getit23__RUST_STD_INTERNAL_VAL17h0123456789abcdefE
0000000000020018 b _ZN9procwatch5alloc8COUNTERS7__getit23__RUST_STD_INTERNAL_VAL17hfedcba9876543210E.llvm.42
0000000000020020 b _ZN9rune_perf4FOO17__getit23__RUST_STD_INTERNAL_VAL17h1111111111111111E
0000000000020028 b <rune_core::Foo>::bar::{{closure}}::X::__getit::__RUST_STD_INTERNAL_VAL
0000000000020030 d _ZN9rune_perf6LEGACY7__getit21RUST_STD_INTERNAL_VAL17h2222222222222222E
0000000000020038 b _ZN3foo24MY_RUST_STD_INTERNAL_VAL17h0123456789abcdefE
0000000000020040 b _ZN3foo26MY___RUST_STD_INTERNAL_VAL17h0123456789abcdefE
0000000000020048 b foo::MY___RUST_STD_INTERNAL_VAL
"""
        keys, has_symtab, has_rust_std = mod.parse_nm_tls_keys(nm_symtab)
        self.assertTrue(has_symtab)
        self.assertTrue(has_rust_std)
        self.assertEqual(
            keys,
            [
                "<rune_core::Foo>::bar::{{closure}}::X::__getit::__RUST_STD_INTERNAL_VAL",
                "_RNvNtCs1234_9rune_wgsl5check12TEX_BUILTINS7__getit23___RUST_STD_INTERNAL_VAL.llvm.7",
                "_RNvXs0_NtCs1234_3std9panicking11panic_count17LOCAL_PANIC_COUNT023___RUST_STD_INTERNAL_VAL",
                "_ZN9procwatch5alloc8COUNTERS7__getit23__RUST_STD_INTERNAL_VAL17hfedcba9876543210E.llvm.42",
                "_ZN9rune_perf12ALLOCATED_AT7__getit23__RUST_STD_INTERNAL_VAL17h0123456789abcdefE",
                "_ZN9rune_perf4FOO17__getit23__RUST_STD_INTERNAL_VAL17h1111111111111111E",
                "_ZN9rune_perf6LEGACY7__getit21RUST_STD_INTERNAL_VAL17h2222222222222222E",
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

    def test_verify_android_so_max_tls_keys_enforced_and_fail_closed(self):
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
00001010 T rust_begin_unwind
00002000 d _RNvXs0_NtCs1_3std2io023___RUST_STD_INTERNAL_VAL
00002008 b _ZN1a1Y7__getit23__RUST_STD_INTERNAL_VAL17h0000000000000002E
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

        # Fail closed when unstripped .so has Rust std marker but matches 0 TLS keys.
        renamed_outputs = dict(base_outputs)
        renamed_outputs[("llvm-nm", "--defined-only", str(so))] = """
00001000 T JNI_OnLoad
00001010 T rust_begin_unwind
00002000 d _RNvXs0_NtCs1_3std2io025___RUST_STD_RENAMED_TLS_VAL
"""
        errors, _, _ = mod.verify_android_so(
            so_path=so,
            clang="clang",
            nm="llvm-nm",
            readelf="llvm-readelf",
            max_tls_keys=24,
            runner=lambda cmd: renamed_outputs[tuple(cmd)],
        )
        self.assertEqual(len(errors), 1)
        self.assertIn("matched 0 std::thread_local! TLS key symbols", errors[0])

        # Fail closed when unstripped .so references pthread_key_create yet matches 0 TLS keys.
        pthread_outputs = {
            ("llvm-nm", "-D", "--defined-only", str(so)): "00001000 T JNI_OnLoad\n",
            ("llvm-nm", "-D", "--undefined-only", str(so)): "                 U pthread_key_create@LIBC\n",
            ("llvm-readelf", "-d", str(so)): " 0x0000000000000001 (NEEDED) Shared library: [libc.so]\n",
            ("llvm-nm", "-D", "--defined-only", str(Path("ndk/libc.so"))): "00000800 T pthread_key_create@@LIBC\n",
            ("llvm-readelf", "-d", str(Path("ndk/libc.so"))): "",
            ("llvm-nm", "--defined-only", str(so)): "00001000 T JNI_OnLoad\n",
        }
        errors, _, _ = mod.verify_android_so(
            so_path=so,
            clang="clang",
            nm="llvm-nm",
            readelf="llvm-readelf",
            max_tls_keys=24,
            runner=lambda cmd: pthread_outputs[tuple(cmd)],
            resolve_lib=lambda lib: Path(f"ndk/{lib}"),
        )
        self.assertEqual(len(errors), 1)
        self.assertIn("matched 0 std::thread_local! TLS key symbols", errors[0])

        # Stripped .so still skips cleanly even when pthread_key_create is referenced.
        stripped_outputs = dict(pthread_outputs)
        stripped_outputs[("llvm-nm", "--defined-only", str(so))] = ""
        errors, _, _ = mod.verify_android_so(
            so_path=so,
            clang="clang",
            nm="llvm-nm",
            readelf="llvm-readelf",
            max_tls_keys=24,
            runner=lambda cmd: stripped_outputs[tuple(cmd)],
            resolve_lib=lambda lib: Path(f"ndk/{lib}"),
        )
        self.assertEqual(errors, [])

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
                    return (
                        "00001000 T JNI_OnLoad\n"
                        "00002000 d _RNvXs0_NtCs1_3std2io023___RUST_STD_INTERNAL_VAL\n"
                    )
                raise AssertionError(f"unexpected cmd: {cmd}")

            buf = io.StringIO()
            with mock.patch.object(mod, "run_tool", side_effect=fake_run_unstripped), redirect_stdout(buf):
                rc = mod.main(["--so", str(so), "--clang", "clang", "--nm", "llvm-nm", "--readelf", "llvm-readelf", "--max-tls-keys", "24"])
            self.assertEqual(rc, 0)
            self.assertIn("tls keys: 1 (max 24)", buf.getvalue())

            def fake_run_stripped(cmd):
                if cmd[:2] == ["llvm-nm", "--defined-only"]:
                    return ""
                return fake_run_unstripped(cmd)

            buf = io.StringIO()
            with mock.patch.object(mod, "run_tool", side_effect=fake_run_stripped), redirect_stdout(buf):
                rc = mod.main(["--so", str(so), "--clang", "clang", "--nm", "llvm-nm", "--readelf", "llvm-readelf", "--max-tls-keys", "24"])
            self.assertEqual(rc, 0)
            self.assertIn("tls keys: skipped (stripped .so has no .symtab)", buf.getvalue())


if __name__ == "__main__":
    unittest.main()
