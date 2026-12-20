#!/usr/bin/env python3
"""Zero-cargo tests for scripts/build-mermaid-wasm.sh and scripts/build-spell-wasm.sh."""

from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True

REPO_ROOT = Path(__file__).resolve().parent.parent
SEP = "\x1f"

SCRIPTS = (
    ("build-mermaid-wasm.sh", "mermaid_wasm.wasm", "mermaid.wasm", "67108864"),
    ("build-spell-wasm.sh", "spell_wasm.wasm", "spell.wasm", "268435456"),
)


def find_bash() -> str | None:
    if os.name == "nt":
        for candidate in (
            r"C:\Program Files\Git\usr\bin\bash.exe",
            r"C:\Program Files\Git\bin\bash.exe",
        ):
            if os.path.isfile(candidate):
                return candidate
        git_exe = shutil.which("git")
        if git_exe:
            for root in Path(git_exe).resolve().parents:
                for sub in ("usr/bin", "bin"):
                    candidate = root / sub / "bash.exe"
                    if candidate.is_file():
                        return str(candidate)
        return None
    return shutil.which("bash")


BASH = find_bash()


def install_fake_cargo(bin_dir: Path, artifact_name: str, record_path: Path) -> Path:
    bin_dir.mkdir(parents=True, exist_ok=True)
    helper = bin_dir / "cargo_stub.py"
    helper.write_text(
        "import json, os, pathlib, sys\n"
        "args = sys.argv[1:]\n"
        "target_dir = None\n"
        "for i, arg in enumerate(args):\n"
        '    if arg == "--target-dir" and i + 1 < len(args):\n'
        "        target_dir = pathlib.Path(args[i + 1])\n"
        "assert target_dir is not None, f'missing --target-dir in {args!r}'\n"
        'out_dir = target_dir / "wasm32-unknown-unknown" / "release"\n'
        "out_dir.mkdir(parents=True, exist_ok=True)\n"
        f'(out_dir / {artifact_name!r}).write_bytes(b"\\x00asm\\x01\\x00\\x00\\x00")\n'
        "record = {\n"
        '    "argv": args,\n'
        '    "has_encoded": "CARGO_ENCODED_RUSTFLAGS" in os.environ,\n'
        '    "encoded": os.environ.get("CARGO_ENCODED_RUSTFLAGS"),\n'
        '    "has_rustflags": "RUSTFLAGS" in os.environ,\n'
        '    "rustflags": os.environ.get("RUSTFLAGS"),\n'
        "}\n"
        f'pathlib.Path({str(record_path)!r}).write_text(json.dumps(record), encoding="utf-8")\n',
        encoding="utf-8",
        newline="\n",
    )
    stub = bin_dir / "cargo"
    stub.write_text(
        "#!/bin/sh\n"
        'exec "$FAKE_PYTHON" "$FAKE_CARGO_PY" "$@"\n',
        encoding="utf-8",
        newline="\n",
    )
    stub.chmod(stub.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return stub


def run_build_script(
    script_name: str,
    artifact_name: str,
    out_name: str,
    extra_env: dict[str, str | None] | None = None,
) -> tuple[subprocess.CompletedProcess[str], dict[str, object], dict[str, Path]]:
    assert BASH is not None
    with tempfile.TemporaryDirectory(prefix="rune-wasm-guest-test-") as tmp:
        tmp_dir = Path(tmp)
        repo_root = tmp_dir / "Rune Projects" / "rune checkout"
        scripts_dir = repo_root / "scripts"
        scripts_dir.mkdir(parents=True, exist_ok=True)
        script_copy = scripts_dir / script_name
        shutil.copy2(REPO_ROOT / "scripts" / script_name, script_copy)

        home_dir = tmp_dir / "Home Dir" / "dev user"
        cargo_home = tmp_dir / "Cargo Home" / "cache dir"
        out_path = tmp_dir / "Out Dir" / out_name
        home_dir.mkdir(parents=True, exist_ok=True)
        cargo_home.mkdir(parents=True, exist_ok=True)

        record_path = tmp_dir / "cargo-record.json"
        fake_cargo = install_fake_cargo(tmp_dir / "stub bin", artifact_name, record_path)

        env = os.environ.copy()
        env["HOME"] = str(home_dir)
        env["CARGO_HOME"] = str(cargo_home)
        env["CARGO"] = str(fake_cargo)
        env["FAKE_PYTHON"] = sys.executable
        env["FAKE_CARGO_PY"] = str(fake_cargo.parent / "cargo_stub.py")
        env["RUSTUP_TOOLCHAIN"] = "test-toolchain"
        env.pop("RUSTFLAGS", None)
        env.pop("CARGO_ENCODED_RUSTFLAGS", None)
        if extra_env:
            for key, value in extra_env.items():
                if value is None:
                    env.pop(key, None)
                else:
                    env[key] = value

        proc = subprocess.run(
            [BASH, str(script_copy), "--no-opt", "--out", str(out_path)],
            cwd=str(repo_root),
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            check=False,
            timeout=15,
        )
        record = (
            json.loads(record_path.read_text(encoding="utf-8"))
            if record_path.exists()
            else {}
        )
        paths = {
            "repo_root": repo_root.resolve(),
            "home_dir": home_dir,
            "cargo_home": cargo_home,
            "out_path": out_path,
        }
        return proc, record, paths


def expected_suffix(paths: dict[str, Path], max_memory: str) -> list[str]:
    return [
        f"--remap-path-prefix={paths['repo_root']}=/rune",
        f"--remap-path-prefix={paths['home_dir']}=/home",
        f"--remap-path-prefix={paths['cargo_home']}=/cargo",
        "-C",
        f"link-arg=--max-memory={max_memory}",
    ]


@unittest.skipUnless(BASH is not None, "bash is required to run wasm build scripts")
class BuildWasmGuestTests(unittest.TestCase):
    def test_paths_with_spaces_without_existing_flags(self) -> None:
        for script_name, artifact_name, out_name, max_mem in SCRIPTS:
            with self.subTest(script=script_name):
                proc, record, paths = run_build_script(script_name, artifact_name, out_name)
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertTrue(record.get("has_encoded"), record)
                self.assertFalse(record.get("has_rustflags"), record)
                flags = str(record["encoded"]).split(SEP)
                self.assertEqual(flags, expected_suffix(paths, max_mem))

    def test_preserves_existing_rustflags_and_spaces_in_paths(self) -> None:
        for script_name, artifact_name, out_name, max_mem in SCRIPTS:
            with self.subTest(script=script_name):
                proc, record, paths = run_build_script(
                    script_name,
                    artifact_name,
                    out_name,
                    extra_env={"RUSTFLAGS": "  -D   warnings\t-C target-feature=+simd128  "},
                )
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertTrue(record.get("has_encoded"), record)
                self.assertFalse(record.get("has_rustflags"), record)
                flags = str(record["encoded"]).split(SEP)
                self.assertEqual(
                    flags,
                    ["-D", "warnings", "-C", "target-feature=+simd128"]
                    + expected_suffix(paths, max_mem),
                )

    def test_whitespace_only_rustflags_adds_no_empty_argument(self) -> None:
        for script_name, artifact_name, out_name, max_mem in SCRIPTS:
            with self.subTest(script=script_name):
                proc, record, paths = run_build_script(
                    script_name,
                    artifact_name,
                    out_name,
                    extra_env={"RUSTFLAGS": "  \t \n  "},
                )
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertTrue(record.get("has_encoded"), record)
                flags = str(record["encoded"]).split(SEP)
                self.assertEqual(flags, expected_suffix(paths, max_mem))

    def test_preserves_existing_encoded_rustflags_including_spaces(self) -> None:
        existing = ["--remap-path-prefix=/custom dir/src=/custom", "-D", "warnings"]
        for script_name, artifact_name, out_name, max_mem in SCRIPTS:
            with self.subTest(script=script_name):
                proc, record, paths = run_build_script(
                    script_name,
                    artifact_name,
                    out_name,
                    extra_env={
                        "CARGO_ENCODED_RUSTFLAGS": SEP.join(existing),
                        "RUSTFLAGS": "--must-be-ignored",
                    },
                )
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertTrue(record.get("has_encoded"), record)
                self.assertFalse(record.get("has_rustflags"), record)
                flags = str(record["encoded"]).split(SEP)
                self.assertEqual(flags, existing + expected_suffix(paths, max_mem))

    def test_empty_encoded_rustflags_still_overrides_rustflags(self) -> None:
        for script_name, artifact_name, out_name, max_mem in SCRIPTS:
            with self.subTest(script=script_name):
                proc, record, paths = run_build_script(
                    script_name,
                    artifact_name,
                    out_name,
                    extra_env={
                        "CARGO_ENCODED_RUSTFLAGS": "",
                        "RUSTFLAGS": "--must-be-ignored",
                    },
                )
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertTrue(record.get("has_encoded"), record)
                self.assertFalse(record.get("has_rustflags"), record)
                flags = str(record["encoded"]).split(SEP)
                self.assertEqual(flags, expected_suffix(paths, max_mem))

    def test_rustflags_preserves_backslashes_and_globs_without_expansion(self) -> None:
        for script_name, artifact_name, out_name, max_mem in SCRIPTS:
            with self.subTest(script=script_name):
                proc, record, paths = run_build_script(
                    script_name,
                    artifact_name,
                    out_name,
                    extra_env={
                        "RUSTFLAGS": "--remap-path-prefix=C:\\work\\src=/src\r\n-C link-arg=--foo=*",
                    },
                )
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertTrue(record.get("has_encoded"), record)
                self.assertFalse(record.get("has_rustflags"), record)
                flags = str(record["encoded"]).split(SEP)
                self.assertEqual(
                    flags,
                    [
                        "--remap-path-prefix=C:\\work\\src=/src",
                        "-C",
                        "link-arg=--foo=*",
                    ]
                    + expected_suffix(paths, max_mem),
                )


if __name__ == "__main__":
    unittest.main()
