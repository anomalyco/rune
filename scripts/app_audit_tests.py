#!/usr/bin/env python3
"""Regressions for scripts/app-audit file discovery and path handling."""
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().with_name("app-audit")
SLOW_SOURCE = "fn view() {\n    cx.window_layout();\n}\n"


def run_audit(root: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["bash", str(SCRIPT), *args, str(root)],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=15,
    )


class AppAuditTests(unittest.TestCase):
    def test_filenames_and_directories_with_spaces_match_plain_filenames(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            plain = root / "slow.rs"
            plain.write_text(SLOW_SOURCE, encoding="utf-8")

            first = run_audit(root, "--strict")
            self.assertEqual(first.returncode, 1, first.stdout + first.stderr)
            self.assertIn("slow.rs:2", first.stdout)
            self.assertNotIn("./slow.rs", first.stdout)
            self.assertIn("app-audit: 1 finding(s)", first.stdout)

            spaced = root / "slow example.rs"
            plain.rename(spaced)
            nested = root / "dir with spaces" / "nested slow.rs"
            nested.parent.mkdir()
            nested.write_text(SLOW_SOURCE, encoding="utf-8")

            second = run_audit(root, "--strict")
            self.assertEqual(second.returncode, 1, second.stdout + second.stderr)
            self.assertIn("dir with spaces/nested slow.rs:2", second.stdout)
            self.assertIn("slow example.rs:2", second.stdout)
            self.assertNotIn("./dir with spaces", second.stdout)
            self.assertNotIn("./slow example.rs", second.stdout)
            self.assertIn("app-audit: 2 finding(s)", second.stdout)

            lines = [line for line in second.stdout.splitlines() if "window_layout read" in line]
            self.assertEqual(len(lines), 2)
            self.assertLess(
                second.stdout.index("dir with spaces/nested slow.rs:2"),
                second.stdout.index("slow example.rs:2"),
            )

    def test_special_characters_and_awk_assignment_like_filenames(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            names = [
                "-dash.rs",
                "a=b.rs",
                "it's \"quoted\" \\.rs",
            ]
            for name in names:
                (root / name).write_text(SLOW_SOURCE, encoding="utf-8")

            result = run_audit(root, "--strict")
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            for name in names:
                self.assertIn(f"{name}:2", result.stdout)
                self.assertNotIn(f"./{name}", result.stdout)
            self.assertIn(f"app-audit: {len(names)} finding(s)", result.stdout)

            # Non-strict mode reports findings and exits 0.
            non_strict = run_audit(root)
            self.assertEqual(non_strict.returncode, 0, non_strict.stdout + non_strict.stderr)
            self.assertIn(f"app-audit: {len(names)} finding(s)", non_strict.stdout)

    def test_root_path_with_spaces_and_leading_dash(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "-my app"
            root.mkdir()
            (root / "slow example.rs").write_text(SLOW_SOURCE, encoding="utf-8")

            result = run_audit(root, "--strict")
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertIn("slow example.rs:2", result.stdout)
            self.assertIn("app-audit: 1 finding(s)", result.stdout)

    def test_defaults_empty_clean_excluded_and_cfg_test(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            empty = run_audit(root, "--strict")
            self.assertEqual(empty.returncode, 0, empty.stdout + empty.stderr)
            self.assertEqual(empty.stdout.strip(), "app-audit: no findings")

            excluded = [
                "target/debug/gen.rs",
                "tests/int.rs",
                "src/tests/mod.rs",
                "tests.rs",
                "foo_tests.rs",
                "benches/b.rs",
                "crates/a/benches/b.rs",
            ]
            for rel in excluded:
                path = root / rel
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(SLOW_SOURCE, encoding="utf-8")

            (root / "clean example.rs").write_text(
                "fn view() {}\n#[cfg(test)]\nmod t {\n    fn f() { cx.window_layout(); }\n}\n",
                encoding="utf-8",
            )

            clean = run_audit(root, "--strict")
            self.assertEqual(clean.returncode, 0, clean.stdout + clean.stderr)
            self.assertEqual(clean.stdout.strip(), "app-audit: no findings")


if __name__ == "__main__":
    unittest.main()
