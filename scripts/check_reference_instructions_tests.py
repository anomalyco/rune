#!/usr/bin/env python3
"""Zero-cargo tests for scripts/check-reference-instructions.sh CLI validation."""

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
SCRIPT = REPO_ROOT / "scripts" / "check-reference-instructions.sh"

EXPECTED_USAGE_LINE = (
    "Usage: scripts/check-reference-instructions.sh [MODE] [--filter PATTERN] [FILTER]"
)
EXPECTED_FILTER_ERROR = "error: --filter requires a non-empty pattern not starting with -"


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


def _write_executable(path: Path, content: str) -> None:
    path.write_bytes(content.encode("utf-8"))
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def install_stubs(tmp_dir: Path) -> tuple[Path, Path, Path, Path]:
    bin_dir = tmp_dir / "stub-bin"
    bin_dir.mkdir(parents=True, exist_ok=True)

    _write_executable(bin_dir / "uname", "#!/bin/sh\nprintf 'Linux\\n'\n")
    _write_executable(
        bin_dir / "cargo",
        "#!/bin/sh\n"
        'printf \'%s\\n\' "$*" >> "$FAKE_CARGO_LOG"\n'
        'printf \'{"reason":"compiler-artifact","target":{"name":"instructions",'
        '"kind":["bench"]},"executable":"%s"}\\n\' "$FAKE_INSTRUCTIONS_BIN"\n',
    )

    instructions_bin = tmp_dir / "instructions"
    _write_executable(
        instructions_bin,
        "#!/bin/sh\n"
        "set -eu\n"
        'printf \'CALL\\n\' >> "$FAKE_INSTRUCTIONS_LOG"\n'
        'for arg in "$@"; do\n'
        '    printf \'%s\\n\' "$arg" >> "$FAKE_INSTRUCTIONS_LOG"\n'
        "done\n"
        "list=0\n"
        "exact=0\n"
        "has_filter=0\n"
        'filter=""\n'
        'for arg in "$@"; do\n'
        '    case "$arg" in\n'
        "        --bench) ;;\n"
        "        --list) list=1 ;;\n"
        "        --exact) exact=1 ;;\n"
        "        -h|--help)\n"
        "            printf 'usage: instructions [--list] [--exact] [filter]\\n' >&2\n"
        "            exit 0\n"
        "            ;;\n"
        "        -*)\n"
        '            printf \'unknown option: %s\\n\' "$arg" >&2\n'
        "            printf 'usage: instructions [--list] [--exact] [filter]\\n' >&2\n"
        "            exit 2\n"
        "            ;;\n"
        "        *)\n"
        '            if [ "$has_filter" -ne 0 ]; then\n'
        '                printf \'unexpected extra argument: %s\\n\' "$arg" >&2\n'
        "                printf 'usage: instructions [--list] [--exact] [filter]\\n' >&2\n"
        "                exit 2\n"
        "            fi\n"
        "            has_filter=1\n"
        '            filter="$arg"\n'
        "            ;;\n"
        "    esac\n"
        "done\n"
        "matched=0\n"
        "for scene in steady_frame other_scene; do\n"
        "    ok=0\n"
        '    if [ "$has_filter" -eq 0 ]; then\n'
        "        ok=1\n"
        '    elif [ "$exact" -ne 0 ]; then\n'
        '        [ "$scene" = "$filter" ] && ok=1\n'
        "    else\n"
        '        case "$scene" in\n'
        '            *"$filter"*) ok=1 ;;\n'
        "        esac\n"
        "    fi\n"
        '    if [ "$ok" -ne 0 ]; then\n'
        "        matched=1\n"
        '        if [ "$list" -ne 0 ]; then\n'
        '            printf \'%s\\n\' "$scene"\n'
        "        fi\n"
        "    fi\n"
        "done\n"
        'if [ "$list" -eq 0 ] && [ "$matched" -eq 0 ]; then\n'
        '    printf \'no benchmark matched filter: %s\\n\' "$filter" >&2\n'
        "    exit 1\n"
        "fi\n",
    )

    return (
        bin_dir,
        tmp_dir / "cargo.log",
        instructions_bin,
        tmp_dir / "instructions.log",
    )


def _parse_argv_calls(log_path: Path) -> list[list[str]]:
    if not log_path.exists():
        return []
    calls: list[list[str]] = []
    for line in log_path.read_text(encoding="utf-8").splitlines():
        if line == "CALL":
            calls.append([])
        else:
            calls[-1].append(line)
    return calls


def run_script(
    *args: str,
    shell: str | None = None,
) -> tuple[subprocess.CompletedProcess[str], list[str], list[list[str]]]:
    bash = shell or BASH
    assert bash is not None
    with tempfile.TemporaryDirectory(prefix="rune-check-ref-inst-test-") as tmp:
        tmp_dir = Path(tmp)
        bin_dir, cargo_log, instructions_bin, instructions_log = install_stubs(tmp_dir)
        env = os.environ.copy()
        path_entries = [str(bin_dir)]
        if os.name == "nt":
            bash_dir = Path(bash).parent
            path_entries.append(str(bash_dir))
            usr_bin = bash_dir.parent / "usr" / "bin"
            if usr_bin.is_dir() and str(usr_bin) not in path_entries:
                path_entries.append(str(usr_bin))
        elif env.get("PATH"):
            path_entries.append(env["PATH"])
        env["PATH"] = os.pathsep.join(path_entries)
        env["FAKE_CARGO_LOG"] = cargo_log.as_posix()
        env["FAKE_INSTRUCTIONS_BIN"] = instructions_bin.as_posix()
        env["FAKE_INSTRUCTIONS_LOG"] = instructions_log.as_posix()
        env["CARGO_TARGET_DIR"] = (tmp_dir / "target").as_posix()
        proc = subprocess.run(
            [bash, SCRIPT.as_posix(), *args],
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
        bin_calls = _parse_argv_calls(instructions_log)
        return proc, cargo_calls, bin_calls


@unittest.skipUnless(
    BASH is not None,
    "bash is required to run scripts/check-reference-instructions.sh",
)
class CheckReferenceInstructionsTests(unittest.TestCase):
    def assert_rejected_with_usage(
        self,
        argv: tuple[str, ...],
        expected_error: str,
    ) -> None:
        proc, cargo_calls, bin_calls = run_script(*argv)
        self.assertEqual(proc.returncode, 2, proc.stderr)
        self.assertEqual(proc.stdout, "")
        lines = proc.stderr.splitlines()
        self.assertGreaterEqual(len(lines), 2, proc.stderr)
        self.assertEqual(lines[0], expected_error)
        self.assertEqual(lines[1], EXPECTED_USAGE_LINE)
        self.assertEqual(cargo_calls, [])
        self.assertEqual(bin_calls, [])

    def test_help_prints_usage_without_running_cargo(self) -> None:
        for argv in (("-h",), ("--help",), ("--list", "--help")):
            with self.subTest(argv=argv):
                proc, cargo_calls, bin_calls = run_script(*argv)
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertEqual(proc.stderr, "")
                lines = proc.stdout.splitlines()
                self.assertTrue(lines, proc.stdout)
                self.assertEqual(lines[0], EXPECTED_USAGE_LINE)
                self.assertEqual(cargo_calls, [])
                self.assertEqual(bin_calls, [])

    def test_invalid_and_empty_filters_fail_with_exit_2(self) -> None:
        cases = (
            ("--filter",),
            ("--list", "--filter"),
            ("--list", "--filter", "--help"),
            ("--filter", "-h"),
            ("--filter", "--list"),
            ("--filter", "-"),
            ("--filter=-literal",),
            ("--list", "--filter=-literal"),
            ("--filter=--exact",),
            ("--list", "--filter=--exact"),
            ("--filter=--help",),
            ("--list", "--filter=--help"),
            ("--filter=-",),
            ("--filter=--",),
            ("--list", "--filter", ""),
            ("--list", "--filter="),
            ("--list", ""),
            ("",),
            ("--filter", "a", "--filter", ""),
            ("--filter", "a", "--filter="),
            ("--filter", "a", "--filter=--exact"),
        )
        for argv in cases:
            with self.subTest(argv=argv):
                self.assert_rejected_with_usage(argv, EXPECTED_FILTER_ERROR)

    def test_unknown_options_fail_with_exit_2(self) -> None:
        cases = (
            (("--nope",), "--nope"),
            (("-x",), "-x"),
            (("--",), "--"),
            (("-",), "-"),
        )
        for argv, bad in cases:
            with self.subTest(argv=argv):
                self.assert_rejected_with_usage(argv, f"error: unknown option: {bad}")

    def test_duplicate_filters_fail_with_exit_2(self) -> None:
        cases = (
            (("--filter", "a", "--filter", "b"), "b"),
            (("--filter=a", "b"), "b"),
            (("a", "b"), "b"),
        )
        for argv, extra in cases:
            with self.subTest(argv=argv):
                self.assert_rejected_with_usage(
                    argv,
                    f"error: unexpected extra filter: {extra}",
                )

    def test_conflicting_modes_fail_with_exit_2(self) -> None:
        self.assert_rejected_with_usage(
            ("save", "check"),
            "error: cannot combine save and check modes",
        )

    def test_invalid_baseline_names_fail_with_exit_2(self) -> None:
        cases = (
            (("--baseline=",), ""),
            (("--baseline=..",), ".."),
        )
        for argv, bad in cases:
            with self.subTest(argv=argv):
                proc, cargo_calls, bin_calls = run_script(*argv)
                self.assertEqual(proc.returncode, 2, proc.stderr)
                self.assertEqual(proc.stdout, "")
                self.assertEqual(
                    proc.stderr.splitlines(),
                    [f"error: invalid baseline name: {bad}"],
                )
                self.assertEqual(cargo_calls, [])
                self.assertEqual(bin_calls, [])

    def test_list_without_filter_lists_all_scenes(self) -> None:
        proc, cargo_calls, bin_calls = run_script("--list")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(proc.stderr, "")
        self.assertEqual(proc.stdout, "steady_frame\nother_scene\n")
        self.assertEqual(len(cargo_calls), 1)
        self.assertEqual(bin_calls, [["--list"]])

    def test_valid_filters_invoke_cargo_and_pass_exact_pattern(self) -> None:
        cases = (
            (("--list", "--filter", "steady_frame"), "steady_frame", "steady_frame\n"),
            (("--list", "--filter=steady_frame"), "steady_frame", "steady_frame\n"),
            (("--list", "steady_frame"), "steady_frame", "steady_frame\n"),
            (("--list", "--filter", "other"), "other", "other_scene\n"),
        )
        for argv, expected_filter, expected_stdout in cases:
            with self.subTest(argv=argv):
                proc, cargo_calls, bin_calls = run_script(*argv)
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertEqual(proc.stderr, "")
                self.assertEqual(proc.stdout, expected_stdout)
                self.assertEqual(len(cargo_calls), 1)
                self.assertIn(
                    "build --release --bench instructions -p rune-ref --locked",
                    cargo_calls[0],
                )
                self.assertEqual(bin_calls, [["--list", expected_filter]])


if __name__ == "__main__":
    unittest.main()
