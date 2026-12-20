#!/usr/bin/env python3
"""CLI option parsing and Cargo invocation tests for scripts/check-reference.sh."""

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
CHECK_REFERENCE = REPO_ROOT / "scripts" / "check-reference.sh"
SH = shutil.which("sh")

EXPECTED_DEFAULT_CALLS = [
    ["test", "--locked", "-p", "rune-ref", "--test", "reference", "--test", "alloc"],
    ["test", "--locked", "-p", "rune", "--test", "alloc"],
]

EXPECTED_GPU_CALLS = [
    *EXPECTED_DEFAULT_CALLS,
    [
        "test",
        "--locked",
        "-p",
        "rune-ref",
        "--features",
        "gpu",
        "--test",
        "differential",
        "--",
        "--test-threads=1",
        "--nocapture",
    ],
    [
        "test",
        "--locked",
        "-p",
        "rune-ref",
        "--features",
        "gpu",
        "--test",
        "fx_blend",
        "--",
        "--test-threads=1",
    ],
]

MOCK_CARGO = """#!/bin/sh
printf 'CALL' >> "$MOCK_CARGO_LOG"
for arg in "$@"; do
    printf '\\t%s' "$arg" >> "$MOCK_CARGO_LOG"
done
printf '\\n' >> "$MOCK_CARGO_LOG"
printf 'ENV\\tRUSTC_WRAPPER=%s\\tRUSTFLAGS=%s\\n' "${RUSTC_WRAPPER-__UNSET__}" "${RUSTFLAGS-__UNSET__}" >> "$MOCK_CARGO_LOG"
"""


def run_check_reference(*args: str, extra_env: dict[str, str] | None = None):
    assert SH is not None
    with tempfile.TemporaryDirectory() as tmp:
        tmp_path = Path(tmp)
        bin_dir = tmp_path / "bin"
        bin_dir.mkdir()
        cargo_path = bin_dir / "cargo"
        cargo_path.write_text(MOCK_CARGO, encoding="utf-8", newline="\n")
        cargo_path.chmod(cargo_path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

        log_path = tmp_path / "cargo.log"
        env = os.environ.copy()
        env["PATH"] = f"{bin_dir}{os.pathsep}{env.get('PATH', '')}"
        env["MOCK_CARGO_LOG"] = str(log_path)
        env.pop("RUSTC_WRAPPER", None)
        env.pop("RUSTFLAGS", None)
        if extra_env:
            env.update(extra_env)

        proc = subprocess.run(
            [SH, str(CHECK_REFERENCE), *args],
            cwd=str(REPO_ROOT),
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            check=False,
            timeout=15,
        )

        calls: list[list[str]] = []
        envs: list[dict[str, str]] = []
        if log_path.exists():
            for line in log_path.read_text(encoding="utf-8").splitlines():
                parts = line.split("\t")
                if parts[0] == "CALL":
                    calls.append(parts[1:])
                elif parts[0] == "ENV":
                    envs.append(dict(item.split("=", 1) for item in parts[1:]))

        return proc, calls, envs


@unittest.skipUnless(SH, "POSIX sh is required to run scripts/check-reference.sh")
class CheckReferenceTests(unittest.TestCase):
    def test_default_invocation_runs_cpu_tests(self) -> None:
        proc, calls, envs = run_check_reference(extra_env={"RUSTC_WRAPPER": "sccache", "RUSTFLAGS": "-C debuginfo=1"})
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(calls, EXPECTED_DEFAULT_CALLS)
        for env in envs:
            self.assertEqual(env["RUSTC_WRAPPER"], "")
            self.assertEqual(env["RUSTFLAGS"], "-C debuginfo=1 -C llvm-args=-fp-contract=off")

    def test_gpu_flag_runs_cpu_and_gpu_tests(self) -> None:
        proc, calls, _ = run_check_reference("--gpu")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(calls, EXPECTED_GPU_CALLS)

    def test_help_prints_usage_without_running_cargo(self) -> None:
        for flag in ("-h", "--help"):
            with self.subTest(flag=flag):
                proc, calls, _ = run_check_reference(flag)
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertEqual(calls, [])
                self.assertIn("usage: scripts/check-reference.sh [--gpu]", proc.stdout)
                self.assertEqual(proc.stderr, "")

    def test_unknown_and_extra_arguments_fail_before_cargo(self) -> None:
        cases = [
            ("--gup", "--gup"),
            ("-x", "-x"),
            ("--", "--"),
            ("extra", "extra"),
            ("", ""),
            ("--gpu --gup", "--gup"),
            ("--gpu extra", "extra"),
            ("--gup --gpu", "--gup"),
        ]
        for label, bad_arg in cases:
            argv = [label] if " " not in label else label.split(" ")
            with self.subTest(argv=argv):
                proc, calls, _ = run_check_reference(*argv)
                self.assertEqual(proc.returncode, 2, f"stdout={proc.stdout!r} stderr={proc.stderr!r}")
                self.assertEqual(calls, [])
                self.assertEqual(proc.stdout, "")
                self.assertIn(f"error: unknown option: {bad_arg}", proc.stderr)
                self.assertIn("usage: scripts/check-reference.sh [--gpu]", proc.stderr)


if __name__ == "__main__":
    unittest.main()
