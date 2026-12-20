#!/usr/bin/env python3
"""Regressions for scripts/app-audit path handling and exit codes."""

import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True

REPO_ROOT = Path(__file__).resolve().parent.parent
APP_AUDIT = REPO_ROOT / "scripts" / "app-audit"
BASH = shutil.which("bash")
RG = shutil.which("rg")
SLOW_RS = "fn view() {\n    cx.window_layout();\n}\n"
CLEAN_RS = "fn view() {}\n"


def write_file(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8", newline="\n") as fh:
        fh.write(content)


def run_audit(*args: str, cwd: Path | None = None) -> subprocess.CompletedProcess[str]:
    assert BASH is not None
    return subprocess.run(
        [BASH, str(APP_AUDIT), *args],
        cwd=str(cwd) if cwd is not None else None,
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=False,
        timeout=15,
    )


def rel_str(*parts: str) -> str:
    return os.sep.join(parts)


@unittest.skipUnless(BASH and RG, "bash and rg are required to run scripts/app-audit")
class AppAuditTests(unittest.TestCase):
    def test_normal_filename_and_strict_exit_code(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_file(root / "slow.rs", SLOW_RS)

            normal = run_audit(str(root))
            self.assertEqual(normal.returncode, 0, normal.stderr)
            self.assertIn("slow.rs:2", normal.stdout)
            self.assertIn("app-audit: 1 finding(s)", normal.stdout)

            strict = run_audit("--strict", str(root))
            self.assertEqual(strict.returncode, 1, strict.stderr)
            self.assertEqual(strict.stdout, normal.stdout)

    def test_filename_with_spaces(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            write_file(root / "slow example.rs", SLOW_RS)
            write_file(root / "two  spaces.rs", SLOW_RS)

            res = run_audit("--strict", str(root))
            self.assertEqual(res.returncode, 1, res.stderr)
            self.assertIn("slow example.rs:2", res.stdout)
            self.assertIn("two  spaces.rs:2", res.stdout)
            self.assertIn("app-audit: 2 finding(s)", res.stdout)

    def test_directory_with_spaces(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "my app"
            write_file(root / "my views" / "slow view.rs", SLOW_RS)

            res = run_audit("--strict", str(root))
            self.assertEqual(res.returncode, 1, res.stderr)
            self.assertIn(f"{rel_str('my views', 'slow view.rs')}:2", res.stdout)
            self.assertIn("app-audit: 1 finding(s)", res.stdout)

    def test_special_characters_in_paths(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            names = [
                ("it's slow.rs",),
                ("-dash.rs",),
                ("--opt.rs",),
                ("RS=x.rs",),
                ("sub dir", "key=val.rs"),
            ]
            if os.name != "nt":
                names.append(('quoted "file".rs',))
            for parts in names:
                write_file(root.joinpath(*parts), SLOW_RS)

            res = run_audit("--strict", str(root))
            self.assertEqual(res.returncode, 1, res.stderr)
            for parts in names:
                self.assertIn(f"{rel_str(*parts)}:2", res.stdout)
            self.assertNotIn("./RS=x.rs", res.stdout)
            self.assertNotIn(f"./{rel_str('sub dir', 'key=val.rs')}", res.stdout)
            self.assertIn(f"app-audit: {len(names)} finding(s)", res.stdout)

    def test_root_directory_starting_with_dash(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            parent = Path(tmp)
            write_file(parent / "-dash-repo" / "slow example.rs", SLOW_RS)

            res = run_audit("--strict", "-dash-repo", cwd=parent)
            self.assertEqual(res.returncode, 1, res.stderr)
            self.assertIn("slow example.rs:2", res.stdout)
            self.assertIn("app-audit: 1 finding(s)", res.stdout)

    def test_empty_and_excluded_directories(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            empty = Path(tmp)
            for args in ((str(empty),), ("--strict", str(empty))):
                res = run_audit(*args)
                self.assertEqual(res.returncode, 0, res.stderr)
                self.assertEqual(res.stdout.strip(), "app-audit: no findings")

            write_file(empty / "clean example.rs", CLEAN_RS)
            write_file(empty / "tests.rs", SLOW_RS)
            write_file(empty / "slow_tests.rs", SLOW_RS)
            write_file(empty / "tests" / "ignored.rs", SLOW_RS)
            write_file(empty / "benches" / "ignored.rs", SLOW_RS)
            write_file(empty / "target" / "ignored.rs", SLOW_RS)

            res = run_audit("--strict", str(empty))
            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertEqual(res.stdout.strip(), "app-audit: no findings")

    def test_sorted_output_order(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ordered = [
                ("-dash.rs",),
                ("a b", "file.rs"),
                ("b", "file.rs"),
                ("slow example.rs",),
                ("slow.rs",),
            ]
            for parts in reversed(ordered):
                write_file(root.joinpath(*parts), SLOW_RS)

            res = run_audit("--strict", str(root))
            self.assertEqual(res.returncode, 1, res.stderr)
            lines = res.stdout.splitlines()
            expected_tokens = [f"{rel_str(*parts)}:2" for parts in ordered]
            self.assertEqual(len(lines), len(expected_tokens) + 1, res.stdout)
            for line, token in zip(lines, expected_tokens):
                self.assertIn(token, line)

    def test_usage_error_on_missing_or_invalid_root(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            missing = Path(tmp) / "does not exist"
            for args in ((), ("--strict",), (str(missing),)):
                res = run_audit(*args)
                self.assertEqual(res.returncode, 2)
                self.assertIn("usage:", res.stderr)


if __name__ == "__main__":
    unittest.main()
