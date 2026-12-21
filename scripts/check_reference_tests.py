#!/usr/bin/env python3
"""Zero-cargo tests for scripts/check-reference.sh argument validation."""

from __future__ import annotations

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

DEFAULT_CALLS = [
    "test --locked -p rune-ref --test reference --test alloc",
    "test --locked -p rune --test alloc",
]
GPU_CALLS = DEFAULT_CALLS + [
    "test --locked -p rune-ref --features gpu --test differential -- --test-threads=1 --nocapture",
    "test --locked -p rune-ref --features gpu --test fx_blend -- --test-threads=1",
]
EXPECTED_USAGE = "usage: scripts/check-reference.sh [--gpu] [-h|--help]"


def find_shell() -> str | None:
    if os.name == "nt":
        for candidate in (
            r"C:\Program Files\Git\usr\bin\sh.exe",
            r"C:\Program Files\Git\bin\sh.exe",
            r"C:\Program Files\Git\usr\bin\bash.exe",
            r"C:\Program Files\Git\bin\bash.exe",
        ):
            if os.path.isfile(candidate):
                return candidate
        git_exe = shutil.which("git")
        if git_exe:
            for root in Path(git_exe).resolve().parents:
                for sub in ("usr/bin", "bin"):
                    for name in ("sh.exe", "bash.exe"):
                        candidate = root / sub / name
                        if candidate.is_file():
                            return str(candidate)
        return None
    return shutil.which("sh") or shutil.which("bash")


SHELL = find_shell()


def install_fake_cargo(bin_dir: Path) -> Path:
    bin_dir.mkdir(parents=True, exist_ok=True)
    stub = bin_dir / "cargo"
    stub.write_text(
        "#!/bin/sh\n"
        'printf \'%s\\n\' "$*" >> "$FAKE_CARGO_LOG"\n'
        'if [ -n "${FAKE_CARGO_ENV_LOG:-}" ]; then\n'
        '    printf \'RUSTC_WRAPPER=%s\\nRUSTFLAGS=%s\\n\' '
        '"${RUSTC_WRAPPER-__UNSET__}" "${RUSTFLAGS-__UNSET__}" > "$FAKE_CARGO_ENV_LOG"\n'
        "fi\n",
        encoding="utf-8",
        newline="\n",
    )
    stub.chmod(stub.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return bin_dir / "cargo.log"


def run_check_reference(
    *args: str,
    shell: str | None = None,
    extra_env: dict[str, str | None] | None = None,
    record_env: bool = False,
) -> tuple[subprocess.CompletedProcess[str], list[str], str]:
    sh = shell or SHELL
    assert sh is not None
    with tempfile.TemporaryDirectory(prefix="rune-check-ref-test-") as tmp:
        tmp_dir = Path(tmp)
        bin_dir = tmp_dir / "stub-bin"
        log_path = install_fake_cargo(bin_dir)
        env = os.environ.copy()
        if extra_env:
            for key, value in extra_env.items():
                if value is None:
                    env.pop(key, None)
                else:
                    env[key] = value
        path_entries = [str(bin_dir)]
        if os.name == "nt":
            path_entries.append(str(Path(sh).parent))
        elif env.get("PATH"):
            path_entries.append(env["PATH"])
        env["PATH"] = os.pathsep.join(path_entries)
        env["FAKE_CARGO_LOG"] = log_path.as_posix()
        env_log = tmp_dir / "cargo.env"
        if record_env:
            env["FAKE_CARGO_ENV_LOG"] = env_log.as_posix()
        else:
            env.pop("FAKE_CARGO_ENV_LOG", None)
        proc = subprocess.run(
            [sh, CHECK_REFERENCE.as_posix(), *args],
            cwd=str(REPO_ROOT),
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            check=False,
            timeout=15,
        )
        calls = (
            log_path.read_text(encoding="utf-8").splitlines()
            if log_path.exists()
            else []
        )
        recorded_env = env_log.read_text(encoding="utf-8") if env_log.exists() else ""
        return proc, calls, recorded_env


@unittest.skipUnless(SHELL is not None, "POSIX sh/bash is required to run scripts/check-reference.sh")
class CheckReferenceTests(unittest.TestCase):
    def test_no_args_runs_default_commands(self) -> None:
        proc, calls, recorded_env = run_check_reference(
            extra_env={"RUSTC_WRAPPER": "sccache", "RUSTFLAGS": None},
            record_env=True,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(proc.stdout, "")
        self.assertEqual(proc.stderr, "")
        self.assertEqual(calls, DEFAULT_CALLS)
        self.assertEqual(
            recorded_env,
            "RUSTC_WRAPPER=\nRUSTFLAGS= -C llvm-args=-fp-contract=off\n",
        )

    def test_preserves_existing_rustflags(self) -> None:
        proc, calls, recorded_env = run_check_reference(
            extra_env={"RUSTFLAGS": "-D warnings"},
            record_env=True,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(calls, DEFAULT_CALLS)
        self.assertEqual(
            recorded_env,
            "RUSTC_WRAPPER=\nRUSTFLAGS=-D warnings -C llvm-args=-fp-contract=off\n",
        )

    def test_gpu_runs_gpu_commands(self) -> None:
        for argv in (("--gpu",), ("--gpu", "--gpu")):
            with self.subTest(argv=argv):
                proc, calls, _ = run_check_reference(*argv)
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertEqual(proc.stdout, "")
                self.assertEqual(proc.stderr, "")
                self.assertEqual(calls, GPU_CALLS)

    def test_help_prints_usage_without_running_cargo(self) -> None:
        for argv in (("-h",), ("--help",), ("--gpu", "--help")):
            with self.subTest(argv=argv):
                proc, calls, _ = run_check_reference(*argv)
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertEqual(proc.stdout.strip(), EXPECTED_USAGE)
                self.assertEqual(proc.stderr, "")
                self.assertEqual(calls, [])

    def test_unknown_options_fail_with_exit_2_and_zero_cargo_calls(self) -> None:
        cases = [
            (("--gup",), "--gup"),
            (("--gp",), "--gp"),
            (("--nope",), "--nope"),
            (("-x",), "-x"),
            (("--gpu=1",), "--gpu=1"),
            (("--",), "--"),
            (("-",), "-"),
            (("--gpu", "--nope"), "--nope"),
            (("--nope", "--help"), "--nope"),
        ]
        for argv, bad in cases:
            with self.subTest(argv=argv):
                proc, calls, _ = run_check_reference(*argv)
                self.assertEqual(proc.returncode, 2, proc.stderr)
                self.assertEqual(proc.stdout, "")
                self.assertEqual(
                    proc.stderr.splitlines(),
                    [f"error: unknown option: {bad}", EXPECTED_USAGE],
                )
                self.assertEqual(calls, [])

    def test_unexpected_positional_args_fail_with_exit_2_and_zero_cargo_calls(self) -> None:
        cases = [
            (("gpu",), "gpu"),
            (("foo",), "foo"),
            (("",), ""),
            (("--gpu", "gpu"), "gpu"),
        ]
        for argv, bad in cases:
            with self.subTest(argv=argv):
                proc, calls, _ = run_check_reference(*argv)
                self.assertEqual(proc.returncode, 2, proc.stderr)
                self.assertEqual(proc.stdout, "")
                self.assertEqual(
                    proc.stderr.splitlines(),
                    [f"error: unexpected argument: {bad}", EXPECTED_USAGE],
                )
                self.assertEqual(calls, [])


if __name__ == "__main__":
    unittest.main()
