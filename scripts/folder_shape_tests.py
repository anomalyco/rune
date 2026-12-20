"""Regressions for non-ASCII path handling in scripts/folder-shape.sh."""
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.dont_write_bytecode = True

REPO_ROOT = Path(__file__).resolve().parent.parent
FILE_SIZE_SH = REPO_ROOT / "scripts" / "file-size.sh"
FOLDER_SHAPE_SH = REPO_ROOT / "scripts" / "folder-shape.sh"


def find_bash():
    if os.name == "nt":
        for candidate in (
            r"C:\Program Files\Git\bin\bash.exe",
            r"C:\Program Files\Git\usr\bin\bash.exe",
        ):
            if os.path.isfile(candidate):
                return candidate
    return shutil.which("bash")


def init_test_repo(root, files, *, quote_path=True):
    scripts_dir = root / "scripts"
    scripts_dir.mkdir(exist_ok=True)
    shutil.copy2(FILE_SIZE_SH, scripts_dir / "file-size.sh")
    shutil.copy2(FOLDER_SHAPE_SH, scripts_dir / "folder-shape.sh")
    for rel, content in files.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8", newline="\n")
    subprocess.run(
        ["git", "init", "-q"],
        cwd=str(root),
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    subprocess.run(
        ["git", "config", "core.quotePath", "true" if quote_path else "false"],
        cwd=str(root),
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    if files:
        subprocess.run(
            ["git", "-c", "core.autocrlf=false", "add", "--", *files.keys()],
            cwd=str(root),
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )


def run_script(root, script_rel, args=(), *, extra_env=None):
    bash = find_bash()
    if bash is None:
        raise unittest.SkipTest("bash not available on this host")
    env = os.environ.copy()
    env.pop("GITHUB_ACTIONS", None)
    if extra_env:
        env.update(extra_env)
    if os.name == "nt":
        env["PATH"] = f"{Path(bash).parent}{os.pathsep}{env.get('PATH', '')}"
    return subprocess.run(
        [bash, script_rel, *args],
        cwd=str(root),
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=False,
    )


class FolderShapeTests(unittest.TestCase):
    def test_non_ascii_suffix_prefix_family_detected_with_quotepath_true(self):
        files = {
            "crates/example/src/widget_é.rs": "fn a() {}\n",
            "crates/example/src/widget_ñ.rs": "fn b() {}\n",
            "crates/example/src/widget_ü.rs": "fn c() {}\n",
        }
        for locale_env in ({}, {"LC_ALL": "C"}):
            with self.subTest(locale_env=locale_env):
                with tempfile.TemporaryDirectory() as tmp:
                    root = Path(tmp)
                    init_test_repo(root, files, quote_path=True)
                    proc = run_script(root, "scripts/folder-shape.sh", extra_env=locale_env)
                    self.assertEqual(proc.returncode, 1, f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}")
                    self.assertIn(
                        "     3  ERROR  crates/example/src/widget_* (move into widget/)",
                        proc.stdout.splitlines(),
                    )
                    self.assertIn(
                        "folder shape: families: 1, folders over 40: 0, errors: 1, warnings: 0",
                        proc.stdout.splitlines(),
                    )

    def test_non_ascii_prefix_base_file_and_subdir_families(self):
        cases = [
            (
                "three_siblings",
                {
                    "crates/example/src/café_a.rs": "",
                    "crates/example/src/café_b.rs": "",
                    "crates/example/src/café_c.rs": "",
                },
                3,
            ),
            (
                "base_file_plus_two_siblings",
                {
                    "crates/example/src/café.rs": "",
                    "crates/example/src/café_a.rs": "",
                    "crates/example/src/café_b.rs": "",
                },
                2,
            ),
            (
                "subdir_plus_two_siblings",
                {
                    "crates/example/src/café/mod.rs": "",
                    "crates/example/src/café_a.rs": "",
                    "crates/example/src/café_b.rs": "",
                },
                2,
            ),
        ]
        for label, files, expected_count in cases:
            with self.subTest(case=label):
                with tempfile.TemporaryDirectory() as tmp:
                    root = Path(tmp)
                    init_test_repo(root, files, quote_path=True)
                    proc = run_script(root, "scripts/folder-shape.sh")
                    self.assertEqual(proc.returncode, 1, f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}")
                    self.assertIn(
                        f"{expected_count:6d}  ERROR  crates/example/src/café_* (move into café/)",
                        proc.stdout.splitlines(),
                    )
                    self.assertIn(
                        "folder shape: families: 1, folders over 40: 0, errors: 1, warnings: 0",
                        proc.stdout.splitlines(),
                    )

    def test_non_ascii_files_count_toward_folder_breadth(self):
        files = {f"crates/example/src/café/f{i:02d}_é.rs": "" for i in range(41)}
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            init_test_repo(root, files, quote_path=True)
            proc = run_script(root, "scripts/folder-shape.sh")
            self.assertEqual(proc.returncode, 0, f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}")
            self.assertIn(
                "    41  warn   crates/example/src/café/ (group into capability subfolders, soft limit 40)",
                proc.stdout.splitlines(),
            )
            self.assertIn(
                "folder shape: families: 0, folders over 40: 1, errors: 0, warnings: 1",
                proc.stdout.splitlines(),
            )

    def test_non_ascii_test_files_and_program_dirs_remain_excluded(self):
        files = {
            "crates/example/src/widget_é_tests.rs": "",
            "crates/example/src/widget_ñ_test.rs": "",
            "crates/example/src/café/tests/widget_a.rs": "",
            "crates/example/src/café/tests/widget_b.rs": "",
            "crates/example/src/café/tests/widget_c.rs": "",
            "examples/widget_é.rs": "",
            "examples/widget_ñ.rs": "",
            "examples/widget_ü.rs": "",
            "crates/example/src/alpha.rs": "",
            "crates/example/src/beta.rs": "",
        }
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            init_test_repo(root, files, quote_path=True)
            proc = run_script(root, "scripts/folder-shape.sh")
            self.assertEqual(proc.returncode, 0, f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}")
            self.assertEqual(
                proc.stdout.strip(),
                "folder shape: families: 0, folders over 40: 0, errors: 0, warnings: 0",
            )

    def test_non_ascii_exceptions_roundtrip(self):
        files = {
            "crates/example/src/café_a.rs": "",
            "crates/example/src/café_b.rs": "",
            "crates/example/src/café_c.rs": "",
        }
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            init_test_repo(root, files, quote_path=True)
            upd = run_script(root, "scripts/folder-shape.sh", ("--update-exceptions", "--allow-raise"))
            self.assertEqual(upd.returncode, 0, f"stdout:\n{upd.stdout}\nstderr:\n{upd.stderr}")
            exc_text = (root / "scripts/folder-shape-exceptions.txt").read_text(encoding="utf-8")
            self.assertIn("crates/example/src/café_* 3", exc_text.splitlines())

            chk = run_script(root, "scripts/folder-shape.sh")
            self.assertEqual(chk.returncode, 0, f"stdout:\n{chk.stdout}\nstderr:\n{chk.stderr}")
            self.assertIn(
                "     3  warn   crates/example/src/café_* (move into café/; exception, ceiling 3)",
                chk.stdout.splitlines(),
            )
            self.assertIn(
                "folder shape: families: 1, folders over 40: 0, errors: 0, warnings: 1",
                chk.stdout.splitlines(),
            )

    def test_file_size_reports_non_ascii_folder_shape_error(self):
        files = {
            "crates/example/src/widget_é.rs": "fn a() {}\n",
            "crates/example/src/widget_ñ.rs": "fn b() {}\n",
            "crates/example/src/widget_ü.rs": "fn c() {}\n",
        }
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            init_test_repo(root, files, quote_path=True)
            proc = run_script(root, "scripts/file-size.sh")
            self.assertEqual(proc.returncode, 1, f"stdout:\n{proc.stdout}\nstderr:\n{proc.stderr}")
            self.assertIn(
                "     3  ERROR  crates/example/src/widget_* (move into widget/)",
                proc.stdout.splitlines(),
            )
            self.assertIn(
                "over 800: 0, over 1500: 0, errors: 1, warnings: 0",
                proc.stdout.splitlines(),
            )


if __name__ == "__main__":
    unittest.main()
