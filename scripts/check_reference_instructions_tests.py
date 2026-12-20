#!/usr/bin/env python3
"""Zero-cargo tests for scripts/check-reference-instructions.sh argument validation."""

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
SCRIPT = REPO_ROOT / "scripts" / "check-reference-instructions.sh"
USAGE_PREFIX = "Usage: scripts/check-reference-instructions.sh [MODE] [--filter PATTERN] [FILTER]"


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


def install_stubs(bin_dir: Path) -> tuple[Path, Path]:
    bin_dir.mkdir(parents=True, exist_ok=True)
    cargo_log = bin_dir / "cargo.log"
    bench_log = bin_dir / "bench.log"
    fake_bench = bin_dir / "fake-instructions"

    fake_bench.write_text(
        "#!/usr/bin/env bash\n"
        "set -euo pipefail\n"
        'printf \'%s\\n\' "$*" >> "$FAKE_BENCH_LOG"\n'
        "list=0\n"
        'filter=""\n'
        'for arg in "$@"; do\n'
        '  case "$arg" in\n'
        "    --bench) continue ;;\n"
        "    --list) list=1; continue ;;\n"
        "    --exact) continue ;;\n"
        "    -h|--help) echo 'usage: instructions [--list] [--exact] [filter]' >&2; exit 0 ;;\n"
        '    -*) printf \'unknown option: %s\\n\' "$arg" >&2; exit 2 ;;\n'
        "  esac\n"
        '  filter="$arg"\n'
        "done\n"
        'if [ "$list" -eq 1 ]; then\n'
        '  for name in steady_frame other_scene; do\n'
        '    if [ -z "$filter" ] || [[ "$name" == *"$filter"* ]]; then\n'
        '      printf \'%s\\n\' "$name"\n'
        "    fi\n"
        "  done\n"
        "fi\n",
        encoding="utf-8",
        newline="\n",
    )
    fake_bench.chmod(fake_bench.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

    artifact_line = json.dumps(
        {
            "reason": "compiler-artifact",
            "target": {"name": "instructions", "kind": ["bench"]},
            "executable": fake_bench.as_posix(),
        },
        separators=(",", ":"),
    )
    fake_cargo = bin_dir / "cargo"
    fake_cargo.write_text(
        "#!/usr/bin/env bash\n"
        "set -euo pipefail\n"
        'printf \'%s\\n\' "$*" >> "$FAKE_CARGO_LOG"\n'
        f"printf '%s\\n' '{artifact_line}'\n",
        encoding="utf-8",
        newline="\n",
    )
    fake_cargo.chmod(fake_cargo.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return cargo_log, bench_log


def run_script(*args: str) -> tuple[subprocess.CompletedProcess[str], list[str], list[str]]:
    assert BASH is not None
    with tempfile.TemporaryDirectory(prefix="rune-check-ref-instr-test-") as tmp:
        tmp_dir = Path(tmp)
        bin_dir = tmp_dir / "stub-bin"
        cargo_log, bench_log = install_stubs(bin_dir)
        env = os.environ.copy()
        path_entries = [str(bin_dir)]
        if env.get("PATH"):
            path_entries.append(env["PATH"])
        env["PATH"] = os.pathsep.join(path_entries)
        env["FAKE_CARGO_LOG"] = cargo_log.as_posix()
        env["FAKE_BENCH_LOG"] = bench_log.as_posix()
        proc = subprocess.run(
            [BASH, SCRIPT.as_posix(), *args],
            cwd=str(REPO_ROOT),
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            check=False,
            timeout=15,
        )
        cargo_calls = (
            cargo_log.read_text(encoding="utf-8").splitlines()
            if cargo_log.exists()
            else []
        )
        bench_calls = (
            bench_log.read_text(encoding="utf-8").splitlines()
            if bench_log.exists()
            else []
        )
        return proc, cargo_calls, bench_calls


@unittest.skipUnless(BASH is not None, "bash is required to run scripts/check-reference-instructions.sh")
class CheckReferenceInstructionsTests(unittest.TestCase):
    def test_help_prints_usage_without_invoking_cargo(self) -> None:
        for argv in (("-h",), ("--help",), ("--list", "--help")):
            with self.subTest(argv=argv):
                proc, cargo_calls, bench_calls = run_script(*argv)
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertTrue(proc.stdout.startswith(USAGE_PREFIX), proc.stdout)
                self.assertEqual(proc.stderr, "")
                self.assertEqual(cargo_calls, [])
                self.assertEqual(bench_calls, [])

    def test_invalid_or_empty_filter_flag_fails_with_exit_2_and_zero_cargo_calls(self) -> None:
        cases = [
            ("--list", "--filter"),
            ("--list", "--filter", "--help"),
            ("--list", "--filter", "-h"),
            ("--list", "--filter", "--list"),
            ("--list", "--filter", "-"),
            ("--list", "--filter", "--"),
            ("--list", "--filter", ""),
            ("--list", "--filter="),
            ("--filter", "--help"),
            ("--filter", ""),
            ("--filter=",),
            ("--list", "--filter", "steady_frame", "--filter="),
        ]
        for argv in cases:
            with self.subTest(argv=argv):
                proc, cargo_calls, bench_calls = run_script(*argv)
                self.assertEqual(proc.returncode, 2, proc.stderr)
                self.assertEqual(proc.stdout, "")
                lines = proc.stderr.splitlines()
                self.assertGreaterEqual(len(lines), 2, proc.stderr)
                self.assertEqual(lines[0], "error: --filter requires a non-empty pattern")
                self.assertEqual(lines[1], USAGE_PREFIX)
                self.assertEqual(cargo_calls, [])
                self.assertEqual(bench_calls, [])

    def test_empty_positional_filter_fails_with_exit_2_and_zero_cargo_calls(self) -> None:
        for argv in (("--list", ""), ("",)):
            with self.subTest(argv=argv):
                proc, cargo_calls, bench_calls = run_script(*argv)
                self.assertEqual(proc.returncode, 2, proc.stderr)
                self.assertEqual(proc.stdout, "")
                lines = proc.stderr.splitlines()
                self.assertGreaterEqual(len(lines), 2, proc.stderr)
                self.assertEqual(lines[0], "error: filter requires a non-empty pattern")
                self.assertEqual(lines[1], USAGE_PREFIX)
                self.assertEqual(cargo_calls, [])
                self.assertEqual(bench_calls, [])

    def test_duplicate_filter_fails_with_exit_2_and_zero_cargo_calls(self) -> None:
        cases = [
            (("--list", "--filter", "a", "--filter", "b"), "b"),
            (("--list", "a", "b"), "b"),
            (("--list", "--filter=a", "b"), "b"),
        ]
        for argv, extra in cases:
            with self.subTest(argv=argv):
                proc, cargo_calls, bench_calls = run_script(*argv)
                self.assertEqual(proc.returncode, 2, proc.stderr)
                self.assertEqual(proc.stdout, "")
                lines = proc.stderr.splitlines()
                self.assertGreaterEqual(len(lines), 2, proc.stderr)
                self.assertEqual(lines[0], f"error: unexpected extra filter: {extra}")
                self.assertEqual(lines[1], USAGE_PREFIX)
                self.assertEqual(cargo_calls, [])
                self.assertEqual(bench_calls, [])

    def test_invalid_baseline_names_fail_with_exit_2_and_zero_cargo_calls(self) -> None:
        cases = [
            ("--baseline=",),
            ("--baseline", ""),
            ("--save-baseline=",),
            ("--save-baseline", ""),
            ("--baseline", ".."),
        ]
        for argv in cases:
            with self.subTest(argv=argv):
                proc, cargo_calls, bench_calls = run_script(*argv)
                self.assertEqual(proc.returncode, 2, proc.stderr)
                self.assertEqual(proc.stdout, "")
                self.assertTrue(
                    proc.stderr.startswith("error: invalid baseline name:"),
                    proc.stderr,
                )
                self.assertEqual(cargo_calls, [])
                self.assertEqual(bench_calls, [])

    @unittest.skipUnless(sys.platform.startswith("linux"), "list execution requires Linux")
    def test_valid_list_invocations_build_and_forward_filter(self) -> None:
        cases = [
            (("--list",), ["--list"], ["steady_frame", "other_scene"]),
            (("--list", "--filter", "steady_frame"), ["--list steady_frame"], ["steady_frame"]),
            (("--list", "--filter=steady_frame"), ["--list steady_frame"], ["steady_frame"]),
            (("--list", "steady_frame"), ["--list steady_frame"], ["steady_frame"]),
        ]
        for argv, expected_bench_calls, expected_lines in cases:
            with self.subTest(argv=argv):
                proc, cargo_calls, bench_calls = run_script(*argv)
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertEqual(proc.stdout.splitlines(), expected_lines)
                self.assertEqual(proc.stderr, "")
                self.assertEqual(len(cargo_calls), 1)
                self.assertTrue(
                    cargo_calls[0].startswith("build --release --bench instructions -p rune-ref --locked"),
                    cargo_calls[0],
                )
                self.assertEqual(bench_calls, expected_bench_calls)

    def test_equals_filter_starting_with_hyphen_fails_with_exit_2_and_zero_cargo_calls(self) -> None:
        for pattern in ("-foo", "--help", "--exact", "-", "--"):
            with self.subTest(pattern=pattern):
                proc, cargo_calls, bench_calls = run_script("--list", f"--filter={pattern}")
                self.assertEqual(proc.returncode, 2, proc.stderr)
                self.assertEqual(proc.stdout, "")
                lines = proc.stderr.splitlines()
                self.assertGreaterEqual(len(lines), 2, proc.stderr)
                self.assertEqual(lines[0], f"error: invalid --filter pattern: {pattern}")
                self.assertEqual(lines[1], USAGE_PREFIX)
                self.assertEqual(cargo_calls, [])
                self.assertEqual(bench_calls, [])


if __name__ == "__main__":
    unittest.main()
