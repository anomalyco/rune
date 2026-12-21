"""Regressions for non-ASCII and space-containing paths in scripts/folder-shape.sh."""
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.dont_write_bytecode = True

REPO_ROOT = Path(__file__).resolve().parent.parent
FOLDER_SHAPE_SH = REPO_ROOT / "scripts" / "folder-shape.sh"
BREADTH_WARN = 40


def find_bash():
    if os.name == "nt":
        for candidate in (
            r"C:\Program Files\Git\bin\bash.exe",
            r"C:\Program Files\Git\usr\bin\bash.exe",
        ):
            if os.path.isfile(candidate):
                return candidate
    return shutil.which("bash")


def init_repo(root, files):
    scripts_dir = root / "scripts"
    scripts_dir.mkdir()
    shutil.copy2(FOLDER_SHAPE_SH, scripts_dir / "folder-shape.sh")
    for rel in files:
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"")
    subprocess.run(
        ["git", "init", "-q"],
        cwd=str(root),
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    subprocess.run(
        ["git", "-c", "core.autocrlf=false", "add", "--", *files],
        cwd=str(root),
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )


def run_folder_shape(root, *, quote_path, args=(), extra_env=None):
    bash = find_bash()
    if bash is None:
        raise unittest.SkipTest("bash not available on this host")
    subprocess.run(
        ["git", "config", "core.quotePath", "true" if quote_path else "false"],
        cwd=str(root),
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    env = os.environ.copy()
    env.pop("GITHUB_ACTIONS", None)
    if os.name == "nt":
        env["PATH"] = f"{Path(bash).parent}{os.pathsep}{env.get('PATH', '')}"
    if extra_env:
        env.update(extra_env)
    return subprocess.run(
        [bash, "scripts/folder-shape.sh", *args],
        cwd=str(root),
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=False,
    )


class FolderShapeTests(unittest.TestCase):
    def _run_both_quote_paths(self, files, *, extra_env=None):
        if find_bash() is None:
            self.skipTest("bash not available on this host")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            init_repo(root, files)
            quoted = run_folder_shape(root, quote_path=True, extra_env=extra_env)
            unquoted = run_folder_shape(root, quote_path=False, extra_env=extra_env)
        self.assertEqual(
            quoted.returncode,
            unquoted.returncode,
            f"quoted stderr:\n{quoted.stderr}\nunquoted stderr:\n{unquoted.stderr}",
        )
        self.assertEqual(quoted.stdout, unquoted.stdout)
        return quoted

    def test_non_ascii_siblings_form_prefix_family(self):
        proc = self._run_both_quote_paths([
            "crates/example/src/widget_\u00e9.rs",
            "crates/example/src/widget_\u00f1.rs",
            "crates/example/src/widget_\u00fc.rs",
        ])
        self.assertEqual(proc.returncode, 1, proc.stderr)
        self.assertIn(
            "     3  ERROR  crates/example/src/widget_* (move into widget/)",
            proc.stdout.splitlines(),
        )
        self.assertIn(
            "folder shape: families: 1, folders over 40: 0, errors: 1, warnings: 0",
            proc.stdout.splitlines(),
        )

    def test_non_ascii_siblings_with_base_stem(self):
        proc = self._run_both_quote_paths([
            "crates/example/src/widget.rs",
            "crates/example/src/widget_\u00e9.rs",
            "crates/example/src/widget_\u00f1.rs",
        ])
        self.assertEqual(proc.returncode, 1, proc.stderr)
        self.assertIn(
            "     2  ERROR  crates/example/src/widget_* (move into widget/)",
            proc.stdout.splitlines(),
        )
        self.assertIn(
            "folder shape: families: 1, folders over 40: 0, errors: 1, warnings: 0",
            proc.stdout.splitlines(),
        )

    def test_non_ascii_prefixes_directories_and_test_exclusion(self):
        proc = self._run_both_quote_paths([
            "crates/dir_\u00e9/src/caf\u00e9_a.rs",
            "crates/dir_\u00e9/src/caf\u00e9_b.rs",
            "crates/dir_\u00e9/src/caf\u00e9_c.rs",
            "crates/dir_\u00e9/src/caf\u00e9_tests.rs",
            "crates/dir_\u00e9/src/\u65e5\u672c\u8a9e_a.rs",
            "crates/dir_\u00e9/src/\u65e5\u672c\u8a9e_b.rs",
            "crates/dir_\u00e9/src/\u65e5\u672c\u8a9e_c.rs",
        ])
        self.assertEqual(proc.returncode, 1, proc.stderr)
        lines = proc.stdout.splitlines()
        self.assertIn(
            "     3  ERROR  crates/dir_\u00e9/src/caf\u00e9_* (move into caf\u00e9/)",
            lines,
        )
        self.assertIn(
            "     3  ERROR  crates/dir_\u00e9/src/\u65e5\u672c\u8a9e_* (move into \u65e5\u672c\u8a9e/)",
            lines,
        )
        self.assertIn(
            "folder shape: families: 2, folders over 40: 0, errors: 2, warnings: 0",
            lines,
        )

    def test_non_ascii_files_count_toward_folder_breadth(self):
        files = [f"crates/wide/src/a{i:02d}.rs" for i in range(BREADTH_WARN - 2)]
        files.extend([
            "crates/wide/src/\u00e90.rs",
            "crates/wide/src/\u00f11.rs",
            "crates/wide/src/\u00fc2.rs",
        ])
        proc = self._run_both_quote_paths(files)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        lines = proc.stdout.splitlines()
        self.assertIn(
            f"    {BREADTH_WARN + 1}  warn   crates/wide/src/ (group into capability subfolders, soft limit {BREADTH_WARN})",
            lines,
        )
        self.assertIn(
            f"folder shape: families: 0, folders over {BREADTH_WARN}: 1, errors: 0, warnings: 1",
            lines,
        )

    def test_spaces_in_filenames_and_directories(self):
        proc = self._run_both_quote_paths([
            "crates/my crate/src/my widget_a.rs",
            "crates/my crate/src/my widget_b.rs",
            "crates/my crate/src/my widget_c.rs",
        ])
        self.assertEqual(proc.returncode, 1, proc.stderr)
        lines = proc.stdout.splitlines()
        self.assertIn(
            "     3  ERROR  crates/my crate/src/my widget_* (move into my widget/)",
            lines,
        )
        self.assertIn(
            "folder shape: families: 1, folders over 40: 0, errors: 1, warnings: 0",
            lines,
        )

    def test_c_locale_matches_default_locale(self):
        files = [
            "crates/example/src/caf\u00e9_a.rs",
            "crates/example/src/caf\u00e9_b.rs",
            "crates/example/src/caf\u00e9_c.rs",
        ]
        default_proc = self._run_both_quote_paths(files)
        c_proc = self._run_both_quote_paths(files, extra_env={"LC_ALL": "C"})
        self.assertEqual(c_proc.returncode, default_proc.returncode)
        self.assertEqual(c_proc.stdout, default_proc.stdout)

    def test_exceptions_lookup_and_update_for_paths_with_spaces(self):
        if find_bash() is None:
            self.skipTest("bash not available on this host")
        files = [
            "crates/my crate/src/my widget_a.rs",
            "crates/my crate/src/my widget_b.rs",
            "crates/my crate/src/my widget_c.rs",
        ]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            init_repo(root, files)

            # Record exception via --update-exceptions --allow-raise.
            proc = run_folder_shape(root, quote_path=True, args=("--update-exceptions", "--allow-raise"))
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(proc.stderr, "")
            exc_path = root / "scripts" / "folder-shape-exceptions.txt"
            entries = [l for l in exc_path.read_text(encoding="utf-8").splitlines() if l and not l.startswith("#")]
            self.assertEqual(entries, ["crates/my crate/src/my widget_* 3"])

            # Subsequent check treats the violation as an exception warning.
            proc = run_folder_shape(root, quote_path=True)
            self.assertEqual(proc.returncode, 0, f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}")
            self.assertEqual(proc.stderr, "")
            self.assertIn(
                "     3  warn   crates/my crate/src/my widget_* (move into my widget/; exception, ceiling 3)",
                proc.stdout.splitlines(),
            )

            # Growing the family above the ceiling errors and refresh without --allow-raise holds ceiling at 3.
            extra = root / "crates/my crate/src/my widget_d.rs"
            extra.write_bytes(b"")
            subprocess.run(
                ["git", "-c", "core.autocrlf=false", "add", "--", "crates/my crate/src/my widget_d.rs"],
                cwd=str(root),
                check=True,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            proc = run_folder_shape(root, quote_path=True, args=("--update-exceptions",))
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(proc.stderr, "")
            entries = [l for l in exc_path.read_text(encoding="utf-8").splitlines() if l and not l.startswith("#")]
            self.assertEqual(entries, ["crates/my crate/src/my widget_* 3"])

            proc = run_folder_shape(root, quote_path=True)
            self.assertEqual(proc.returncode, 1, proc.stdout)
            self.assertEqual(proc.stderr, "")
            self.assertIn(
                "     4  ERROR  crates/my crate/src/my widget_* (move into my widget/; limit 3)",
                proc.stdout.splitlines(),
            )

            # Optional ceiling (no number) and tab-delimited ceiling both work for space-containing keys.
            exc_path.write_bytes("crates/my crate/src/my widget_*\n".encode("utf-8"))
            proc = run_folder_shape(root, quote_path=True)
            self.assertEqual(proc.returncode, 0, proc.stdout)
            self.assertEqual(proc.stderr, "")
            self.assertIn(
                "     4  warn   crates/my crate/src/my widget_* (move into my widget/; exception, ceiling 1000000000)",
                proc.stdout.splitlines(),
            )

            exc_path.write_bytes("crates/my crate/src/my widget_*\t4\r\n".encode("utf-8"))
            proc = run_folder_shape(root, quote_path=True)
            self.assertEqual(proc.returncode, 0, proc.stdout)
            self.assertEqual(proc.stderr, "")
            self.assertIn(
                "     4  warn   crates/my crate/src/my widget_* (move into my widget/; exception, ceiling 4)",
                proc.stdout.splitlines(),
            )


if __name__ == "__main__":
    unittest.main()
