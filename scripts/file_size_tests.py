#!/usr/bin/env python3
"""Unit tests for scripts/file-size.sh non-test line counting."""

from __future__ import annotations

import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest

REPO_ROOT = Path(__file__).resolve().parent.parent
FILE_SIZE_SCRIPT = REPO_ROOT / "scripts" / "file-size.sh"
FOLDER_SHAPE_SCRIPT = REPO_ROOT / "scripts" / "folder-shape.sh"


def _run_file_size(files: dict[str, str], *extra_args: str) -> subprocess.CompletedProcess[str]:
    with tempfile.TemporaryDirectory(prefix="rune-file-size-test-") as tmp:
        root = Path(tmp)
        scripts_dir = root / "scripts"
        scripts_dir.mkdir()
        shutil.copy2(FILE_SIZE_SCRIPT, scripts_dir / "file-size.sh")
        shutil.copy2(FOLDER_SHAPE_SCRIPT, scripts_dir / "folder-shape.sh")

        for rel, content in files.items():
            target = root / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(content, encoding="utf-8", newline="")

        env = {**os.environ, "GITHUB_ACTIONS": ""}
        subprocess.run(["git", "init", "-q"], cwd=root, check=True, env=env)
        subprocess.run(["git", "add", "."], cwd=root, check=True, env=env)
        return subprocess.run(
            ["bash", "scripts/file-size.sh", *extra_args],
            cwd=root,
            capture_output=True,
            text=True,
            env=env,
        )


def _reported_count(stdout: str, path: str) -> tuple[int, str] | None:
    pattern = re.compile(r"^\s*(\d+)\s+(warn|ERROR|tests)\s+" + re.escape(path) + r"(?:\s|$)")
    for line in stdout.splitlines():
        m = pattern.match(line)
        if m:
            return int(m.group(1)), m.group(2)
    return None


def _pad_prod(lines: int) -> str:
    return "".join(f"const _P{i}: usize = {i};\n" for i in range(lines))


class FileSizeTests(unittest.TestCase):
    def test_inline_and_multiline_cfg_test_fn_match_exact_count(self) -> None:
        multiline = (
            "#[cfg(test)]\n"
            "fn test_helper() {}\n"
            "\n"
            "fn production() {}\n"
            + _pad_prod(799)
        )
        inline = (
            "#[cfg(test)] fn test_helper() {}\n"
            "\n"
            "fn production() {}\n"
            + _pad_prod(799)
        )

        res_multi = _run_file_size({"crates/demo/src/lib.rs": multiline})
        res_inline = _run_file_size({"crates/demo/src/lib.rs": inline})

        self.assertEqual(res_multi.returncode, 0, res_multi.stderr)
        self.assertEqual(res_inline.returncode, 0, res_inline.stderr)
        self.assertEqual(_reported_count(res_multi.stdout, "crates/demo/src/lib.rs"), (801, "warn"))
        self.assertEqual(_reported_count(res_inline.stdout, "crates/demo/src/lib.rs"), (801, "warn"))
        self.assertIn("over 800: 1, over 1500: 0, errors: 0, warnings: 1", res_inline.stdout)

    def test_soft_limit_boundary_800_does_not_warn(self) -> None:
        inline_800 = (
            "#[cfg(test)] fn test_helper() {}\n"
            "\n"
            "fn production() {}\n"
            + _pad_prod(798)
        )
        res = _run_file_size({"crates/demo/src/lib.rs": inline_800})
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIsNone(_reported_count(res.stdout, "crates/demo/src/lib.rs"))
        self.assertIn("over 800: 0, over 1500: 0, errors: 0, warnings: 0", res.stdout)

    def test_inline_multiline_cfg_test_fn_excludes_body_only(self) -> None:
        src = (
            "#[cfg(test)] pub(super) fn helper(&self) -> usize {\n"
            "    let a = 1;\n"
            "    let b = 2;\n"
            "    a + b\n"
            "}\n"
            "fn production() {\n"
            "    let x = 1;\n"
            "    let y = 2;\n"
            "    let _ = x + y;\n"
            "}\n"
            + _pad_prod(796)
        )
        # 5 production lines in fn production() + 796 padded = 801 non-test lines.
        res = _run_file_size({"crates/demo/src/lib.rs": src})
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(_reported_count(res.stdout, "crates/demo/src/lib.rs"), (801, "warn"))

    def test_inline_semicolon_items_blocks_comments_and_extra_attrs(self) -> None:
        src = (
            "#[cfg(test)] mod a_tests;\n"
            '#[cfg(test)] #[path = "b_tests.rs"] mod b_tests;\n'
            "#[cfg(test)] #[allow(unused_imports)] use crate::{A, B};\n"
            "#[cfg(test)] pub(super) const C: usize = 1;\n"
            "#[cfg(test)] #[inline] fn one_liner() -> usize { 1 }\n"
            "#[cfg(test)] #[inline]\n"
            "fn next_line_fn() -> usize {\n"
            "    2\n"
            "}\n"
            "#[cfg(test)] // comment after attribute\n"
            "fn after_comment() {}\n"
            "fn caller() {\n"
            "    #[cfg(test)] { let _ = 1; }\n"
            "    #[cfg(test)] stmt();\n"
            "    let _ = 2;\n"
            "}\n"
            + _pad_prod(798)
        )
        # Production lines: fn caller() { (1) + let _ = 2; (1) + } (1) + 798 = 801.
        res = _run_file_size({"crates/demo/src/lib.rs": src})
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(_reported_count(res.stdout, "crates/demo/src/lib.rs"), (801, "warn"))

    def test_comma_terminated_fields_params_variants_and_arms(self) -> None:
        src = (
            "struct State {\n"
            "    live: usize,\n"
            "    #[cfg(test)] pub(crate) inline_field: usize,\n"
            "    #[cfg(test)]\n"
            "    multiline_field: usize,\n"
            "    #[cfg(test)] union: usize, // weak keyword field\n"
            "}\n"
            "enum Kind {\n"
            "    Real,\n"
            "    #[cfg(test)]\n"
            "    Test(usize),\n"
            "}\n"
            "fn make(\n"
            "    live: usize,\n"
            "    #[cfg(test)] extra: usize,\n"
            ") -> State {\n"
            "    State {\n"
            "        live,\n"
            "        #[cfg(test)] inline_field: extra, #[cfg(test)] multiline_field: 0, #[cfg(test)] union: 0,\n"
            "    }\n"
            "}\n"
            "fn check(k: Kind) -> bool {\n"
            "    match k {\n"
            "        Kind::Real => true,\n"
            "        #[cfg(test)]\n"
            "        Kind::Test(_) => false,\n"
            "    }\n"
            "}\n"
            + _pad_prod(783)
        )
        # 18 production lines above + 783 padded = 801.
        res = _run_file_size({"crates/demo/src/lib.rs": src})
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(_reported_count(res.stdout, "crates/demo/src/lib.rs"), (801, "warn"))

    def test_multiline_cfg_test_headers_with_commas_stay_test(self) -> None:
        src = (
            "#[cfg(test)]\n"
            "#[cfg(all(\n"
            "    unix,\n"
            '    not(target_os = "macos"),\n'
            "))]\n"
            "fn platform_helper(\n"
            "    a: usize,\n"
            "    b: usize,\n"
            ") -> usize {\n"
            "    a + b\n"
            "}\n"
            "#[cfg(test)]\n"
            "fn generic_helper<T>()\n"
            "where\n"
            "    T: Clone,\n"
            "{\n"
            "    let _ = std::marker::PhantomData::<T>;\n"
            "}\n"
            "struct S {\n"
            "    #[cfg(test)]\n"
            "    items: [\n"
            "        usize;\n"
            "        2\n"
            "    ],\n"
            "    live: usize,\n"
            "}\n"
            + _pad_prod(798)
        )
        # Production lines: struct S { (1) + live: usize, (1) + } (1) + 798 = 801.
        res = _run_file_size({"crates/demo/src/lib.rs": src})
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(_reported_count(res.stdout, "crates/demo/src/lib.rs"), (801, "warn"))

    def test_braces_in_strings_chars_and_comments(self) -> None:
        src = (
            '#[cfg(test)] fn s() -> &\'static str { "{" }\n'
            "#[cfg(test)] fn c() -> char { '{' }\n"
            "#[cfg(test)] mod t; // comment with {\n"
            "#[cfg(test)]\n"
            "fn f() // {\n"
            "{\n"
            '    let _ = "}";\n'
            "}\n"
            "fn production() {}\n"
            + _pad_prod(800)
        )
        # Production lines: fn production() {} (1) + 800 = 801.
        res = _run_file_size({"crates/demo/src/lib.rs": src})
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(_reported_count(res.stdout, "crates/demo/src/lib.rs"), (801, "warn"))

    def test_hard_cap_and_test_only_file_defaults(self) -> None:
        res_ok = _run_file_size({"crates/demo/src/lib.rs": _pad_prod(1500)})
        self.assertEqual(res_ok.returncode, 0, res_ok.stderr)
        self.assertEqual(_reported_count(res_ok.stdout, "crates/demo/src/lib.rs"), (1500, "warn"))

        res_err = _run_file_size({"crates/demo/src/lib.rs": _pad_prod(1501)})
        self.assertNotEqual(res_err.returncode, 0)
        self.assertEqual(_reported_count(res_err.stdout, "crates/demo/src/lib.rs"), (1501, "ERROR"))

        res_tests = _run_file_size({"crates/demo/src/foo_tests.rs": _pad_prod(1001)})
        self.assertEqual(res_tests.returncode, 0, res_tests.stderr)
        self.assertEqual(_reported_count(res_tests.stdout, "crates/demo/src/foo_tests.rs"), (1001, "tests"))

    def test_crlf_inline_cfg_test_items(self) -> None:
        src = (
            "#[cfg(test)] mod t;\r\n"
            "#[cfg(test)] fn helper() {}\r\n"
            "fn production() {}\r\n"
            + _pad_prod(800).replace("\n", "\r\n")
        )
        res = _run_file_size({"crates/demo/src/lib.rs": src})
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(_reported_count(res.stdout, "crates/demo/src/lib.rs"), (801, "warn"))

    def test_trailing_comma_less_param_and_field_before_closing_delimiters(self) -> None:
        # Multiline last param before `) -> usize {`
        # Same-line last param before `) -> usize {`
        # Last struct field and struct-literal field before `}`
        # Last array element before `];`
        src = (
            "fn make_multi(\n"
            "    live: usize,\n"
            "    #[cfg(test)] extra: usize\n"
            ") -> usize {\n"
            "    live\n"
            "}\n"
            "fn make_same_line(\n"
            "    live: usize,\n"
            "    #[cfg(test)] extra: usize) -> usize {\n"
            "    live\n"
            "}\n"
            "struct S {\n"
            "    live: usize,\n"
            "    #[cfg(test)] extra: usize\n"
            "}\n"
            "fn build(live: usize) -> S {\n"
            "    S {\n"
            "        live,\n"
            "        #[cfg(test)] extra: 0\n"
            "    }\n"
            "}\n"
            "const ARR: &[usize] = &[\n"
            "    1,\n"
            "    #[cfg(test)] 2\n"
            "];\n"
            + _pad_prod(780)
        )
        # Production lines:
        #   make_multi: lines 1,2,4,5,6 (5)
        #   make_same_line: lines 7,8,9,10,11 (5; shared line 9 counts as prod)
        #   struct S: lines 12,13,15 (3)
        #   build: lines 16,17,18,20,21 (5)
        #   ARR: lines 22,23,25 (3)
        # Total: 21 + 780 = 801 production lines.
        res = _run_file_size({"crates/demo/src/lib.rs": src})
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(_reported_count(res.stdout, "crates/demo/src/lib.rs"), (801, "warn"))

    def test_const_array_and_call_with_struct_literals_stay_test(self) -> None:
        src = (
            "#[cfg(test)]\n"
            "const CASES: &[Case] = &[\n"
            "    Case { a: 1, b: 2 },\n"
            "    Case { a: 3, b: 4 },\n"
            "];\n"
            "#[cfg(test)]\n"
            "const MULTI_CASES: &[Case] = &[\n"
            "    Case {\n"
            "        a: 1,\n"
            "    },\n"
            "    Case {\n"
            "        a: 2,\n"
            "    },\n"
            "];\n"
            "#[cfg(test)]\n"
            "const fn test_const_fn() -> usize {\n"
            "    1\n"
            "}\n"
            "fn runner() {\n"
            "    #[cfg(test)]\n"
            "    check_cases(\n"
            "        Case { a: 1 },\n"
            "        Case {\n"
            "            a: 2,\n"
            "        },\n"
            "    );\n"
            "    #[cfg(test)]\n"
            "    if true {\n"
            "        step_a();\n"
            "    } else {\n"
            "        step_b();\n"
            "    }\n"
            "    real_work();\n"
            "}\n"
            + _pad_prod(798)
        )
        # Production lines: fn runner() { (1) + real_work(); (1) + } (1) + 798 = 801.
        res = _run_file_size({"crates/demo/src/lib.rs": src})
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(_reported_count(res.stdout, "crates/demo/src/lib.rs"), (801, "warn"))


if __name__ == "__main__":
    unittest.main()
