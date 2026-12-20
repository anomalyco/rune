#!/usr/bin/env python3
"""Zero-cargo tests for scripts/build-mermaid-wasm.sh and scripts/build-spell-wasm.sh."""

from __future__ import annotations

from dataclasses import dataclass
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
DUMMY_WASM = b"\x00asm\x01\x00\x00\x00"
DUMMY_OPT_WASM = b"\x00asm-opt"


@dataclass(frozen=True)
class WasmScriptSpec:
    script: str
    crate_dir: str
    artifact: str
    max_memory: str


SCRIPTS = (
    WasmScriptSpec(
        script="build-mermaid-wasm.sh",
        crate_dir="mermaid-wasm",
        artifact="mermaid_wasm.wasm",
        max_memory="67108864",
    ),
    WasmScriptSpec(
        script="build-spell-wasm.sh",
        crate_dir="spell-wasm",
        artifact="spell_wasm.wasm",
        max_memory="268435456",
    ),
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


def make_executable(path: Path) -> None:
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def write_script(path: Path, body: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8", newline="\n") as fh:
        fh.write(body)
    make_executable(path)
    return path


def read_nul_argv(path: Path) -> list[str]:
    if not path.exists():
        return []
    raw = path.read_bytes()
    if not raw:
        return []
    if raw.endswith(b"\x00"):
        raw = raw[:-1]
    return [part.decode("utf-8") for part in raw.split(b"\x00")]


@dataclass(frozen=True)
class RunResult:
    proc: subprocess.CompletedProcess[str]
    rustflags_set: bool | None
    encoded_set: bool | None
    encoded_raw: str | None
    toolchain: str | None
    cargo_argv: list[str]
    wasm_opt_argv: list[str]
    out_bytes: bytes | None
    out_tmp_exists: bool
    repo_root: Path
    home_dir: Path
    cargo_home: Path
    out_path: Path

    @property
    def encoded_tokens(self) -> list[str]:
        assert self.encoded_raw is not None
        return self.encoded_raw.split(SEP)

    def expected_suffix(self, spec: WasmScriptSpec) -> list[str]:
        return [
            f"--remap-path-prefix={self.repo_root}=/rune",
            f"--remap-path-prefix={self.home_dir}=/home",
            f"--remap-path-prefix={self.cargo_home}=/cargo",
            "-C",
            f"link-arg=--max-memory={spec.max_memory}",
        ]


def run_wasm_script(
    spec: WasmScriptSpec,
    *,
    extra_args: tuple[str, ...] = ("--no-opt",),
    extra_env: dict[str, str | None] | None = None,
    with_wasm_opt: bool = False,
    relative_out: str | None = None,
    rustup_cargo_with_cr: bool = False,
    rustup_toolchain: str | None = None,
) -> RunResult:
    assert BASH is not None
    with tempfile.TemporaryDirectory(prefix="rune-wasm-script-test-") as tmp:
        tmp_dir = Path(tmp).resolve()
        repo_root = tmp_dir / "Rune Projects" / "rune copy"
        scripts_dir = repo_root / "scripts"
        scripts_dir.mkdir(parents=True)
        script_copy = scripts_dir / spec.script
        shutil.copy2(REPO_ROOT / "scripts" / spec.script, script_copy)
        make_executable(script_copy)

        cwd_dir = tmp_dir / "work dir"
        cwd_dir.mkdir()
        (cwd_dir / "decoy-glob-match.txt").write_text("decoy\n", encoding="utf-8")
        (repo_root / "decoy-glob-match.txt").write_text("decoy\n", encoding="utf-8")

        home_dir = tmp_dir / "home dir with spaces"
        home_dir.mkdir()
        cargo_home = tmp_dir / "cargo home with spaces"
        cargo_home.mkdir()
        cargo_bin_dir = tmp_dir / "cargo bin with spaces"
        stub_bin_dir = tmp_dir / "stub bin"
        stub_bin_dir.mkdir()
        record_dir = tmp_dir / "record"
        record_dir.mkdir()

        artifact_path = (
            repo_root
            / "target"
            / spec.crate_dir
            / "wasm32-unknown-unknown"
            / "release"
            / spec.artifact
        )

        cargo_stub = write_script(
            cargo_bin_dir / "cargo",
            "#!/bin/sh\n"
            "set -eu\n"
            'if [ "${RUSTFLAGS+x}" = "x" ]; then printf 1; else printf 0; fi > "$FAKE_RUSTFLAGS_SET"\n'
            'if [ "${CARGO_ENCODED_RUSTFLAGS+x}" = "x" ]; then printf 1; else printf 0; fi > "$FAKE_ENCODED_SET"\n'
            'printf \'%s\' "${CARGO_ENCODED_RUSTFLAGS-}" > "$FAKE_ENCODED_RAW"\n'
            'printf \'%s\' "${RUSTUP_TOOLCHAIN-__UNSET__}" > "$FAKE_TOOLCHAIN"\n'
            'printf \'%s\\0\' "$@" > "$FAKE_CARGO_ARGV"\n'
            'mkdir -p -- "$(dirname -- "$FAKE_ARTIFACT")"\n'
            'printf \'\\000asm\\001\\000\\000\\000\' > "$FAKE_ARTIFACT"\n',
        )

        write_script(
            stub_bin_dir / "rustup",
            "#!/bin/sh\n"
            "set -eu\n"
            'if [ "${1-}" = "which" ] && [ "${2-}" = "cargo" ] && [ -n "${FAKE_RUSTUP_CARGO:-}" ]; then\n'
            '    printf \'%s\\r\\n\' "$FAKE_RUSTUP_CARGO"\n'
            "    exit 0\n"
            "fi\n"
            'if [ "${1-}" = "show" ] && [ "${2-}" = "active-toolchain" ] && [ -n "${FAKE_RUSTUP_TOOLCHAIN:-}" ]; then\n'
            '    printf \'%s\\r\\n\' "$FAKE_RUSTUP_TOOLCHAIN"\n'
            "    exit 0\n"
            "fi\n"
            "exit 1\n",
        )

        if with_wasm_opt:
            write_script(
                stub_bin_dir / "wasm-opt",
                "#!/bin/sh\n"
                "set -eu\n"
                'printf \'%s\\0\' "$@" > "$FAKE_WASM_OPT_ARGV"\n'
                'out=""\n'
                'while [ "$#" -gt 0 ]; do\n'
                '    if [ "$1" = "-o" ]; then out="$2"; shift 2; else shift; fi\n'
                "done\n"
                'printf \'\\000asm-opt\' > "$out"\n',
            )
        else:
            write_script(
                stub_bin_dir / "wasm-opt",
                "#!/bin/sh\n"
                "echo 'wasm-opt should not have been called' >&2\n"
                "exit 99\n",
            )

        if relative_out is not None:
            out_arg = relative_out
            out_path = cwd_dir / relative_out
        else:
            out_path = tmp_dir / "out dir with spaces" / f"{spec.crate_dir}.wasm"
            out_arg = str(out_path)

        rustflags_set_path = record_dir / "rustflags_set"
        encoded_set_path = record_dir / "encoded_set"
        encoded_raw_path = record_dir / "encoded_raw"
        toolchain_path = record_dir / "toolchain"
        cargo_argv_path = record_dir / "cargo_argv"
        wasm_opt_argv_path = record_dir / "wasm_opt_argv"

        env = os.environ.copy()
        for key in (
            "RUSTFLAGS",
            "CARGO_ENCODED_RUSTFLAGS",
            "RUSTUP_TOOLCHAIN",
            "CARGO",
            "CARGO_HOME",
            "FAKE_RUSTUP_CARGO",
            "FAKE_RUSTUP_TOOLCHAIN",
        ):
            env.pop(key, None)

        env["HOME"] = str(home_dir)
        env["CARGO_HOME"] = str(cargo_home)
        if rustup_cargo_with_cr:
            env["FAKE_RUSTUP_CARGO"] = str(cargo_stub)
        else:
            env["CARGO"] = str(cargo_stub)
        if rustup_toolchain is not None:
            env["FAKE_RUSTUP_TOOLCHAIN"] = rustup_toolchain

        path_entries = [str(stub_bin_dir)]
        if os.name == "nt":
            path_entries.append(str(Path(BASH).parent))
        elif env.get("PATH"):
            path_entries.append(env["PATH"])
        env["PATH"] = os.pathsep.join(path_entries)

        env["FAKE_RUSTFLAGS_SET"] = str(rustflags_set_path)
        env["FAKE_ENCODED_SET"] = str(encoded_set_path)
        env["FAKE_ENCODED_RAW"] = str(encoded_raw_path)
        env["FAKE_TOOLCHAIN"] = str(toolchain_path)
        env["FAKE_CARGO_ARGV"] = str(cargo_argv_path)
        env["FAKE_WASM_OPT_ARGV"] = str(wasm_opt_argv_path)
        env["FAKE_ARTIFACT"] = str(artifact_path)

        if extra_env:
            for key, value in extra_env.items():
                if value is None:
                    env.pop(key, None)
                else:
                    env[key] = value

        proc = subprocess.run(
            [BASH, str(script_copy), "--out", out_arg, *extra_args],
            cwd=str(cwd_dir),
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            check=False,
            timeout=15,
        )

        rustflags_set = (
            rustflags_set_path.read_text(encoding="utf-8") == "1"
            if rustflags_set_path.exists()
            else None
        )
        encoded_set = (
            encoded_set_path.read_text(encoding="utf-8") == "1"
            if encoded_set_path.exists()
            else None
        )
        encoded_raw = (
            encoded_raw_path.read_bytes().decode("utf-8")
            if encoded_raw_path.exists()
            else None
        )
        toolchain = (
            toolchain_path.read_bytes().decode("utf-8")
            if toolchain_path.exists()
            else None
        )
        out_bytes = out_path.read_bytes() if out_path.exists() else None
        out_tmp_exists = Path(f"{out_path}.tmp").exists()

        return RunResult(
            proc=proc,
            rustflags_set=rustflags_set,
            encoded_set=encoded_set,
            encoded_raw=encoded_raw,
            toolchain=toolchain,
            cargo_argv=read_nul_argv(cargo_argv_path),
            wasm_opt_argv=read_nul_argv(wasm_opt_argv_path),
            out_bytes=out_bytes,
            out_tmp_exists=out_tmp_exists,
            repo_root=repo_root,
            home_dir=home_dir,
            cargo_home=cargo_home,
            out_path=out_path,
        )


@unittest.skipUnless(BASH is not None, "bash is required to run WASM build scripts")
class BuildWasmScriptsTests(unittest.TestCase):
    def test_unset_flags_preserve_spaces_in_paths(self) -> None:
        for spec in SCRIPTS:
            with self.subTest(script=spec.script):
                res = run_wasm_script(spec)
                self.assertEqual(res.proc.returncode, 0, res.proc.stderr)
                self.assertFalse(res.rustflags_set)
                self.assertTrue(res.encoded_set)
                self.assertEqual(res.encoded_tokens, res.expected_suffix(spec))
                self.assertEqual(res.out_bytes, DUMMY_WASM)
                self.assertEqual(
                    res.cargo_argv,
                    [
                        "build",
                        "--locked",
                        "--release",
                        "--target",
                        "wasm32-unknown-unknown",
                        "--manifest-path",
                        str(res.repo_root / "tools" / spec.crate_dir / "Cargo.toml"),
                        "--target-dir",
                        str(res.repo_root / "target" / spec.crate_dir),
                    ],
                )
                self.assertEqual(res.wasm_opt_argv, [])

    def test_rustflags_merged_without_glob_expansion(self) -> None:
        for spec in SCRIPTS:
            with self.subTest(script=spec.script):
                res = run_wasm_script(spec, extra_env={"RUSTFLAGS": "-D warnings *"})
                self.assertEqual(res.proc.returncode, 0, res.proc.stderr)
                self.assertFalse(res.rustflags_set)
                self.assertEqual(
                    res.encoded_tokens,
                    ["-D", "warnings", "*", *res.expected_suffix(spec)],
                )

    def test_rustflags_whitespace_only_produces_no_empty_tokens(self) -> None:
        for spec in SCRIPTS:
            for value in ("   ", " \t\r\n ", "\f\v\r\n", "\f\f\v\v\r\r\n\n \t"):
                with self.subTest(script=spec.script, rustflags=value):
                    res = run_wasm_script(spec, extra_env={"RUSTFLAGS": value})
                    self.assertEqual(res.proc.returncode, 0, res.proc.stderr)
                    self.assertFalse(res.rustflags_set)
                    self.assertEqual(res.encoded_tokens, res.expected_suffix(spec))

    def test_rustflags_splits_all_ascii_whitespace_without_empty_tokens(self) -> None:
        cases = (
            (
                "-D\fwarnings\v-C\ftarget-feature=+simd128",
                ["-D", "warnings", "-C", "target-feature=+simd128"],
            ),
            (
                "-D\f\v\r\nwarnings\r\r-C\f\f\v\vtarget-feature=+simd128",
                ["-D", "warnings", "-C", "target-feature=+simd128"],
            ),
            (
                "\f\v-D warnings\v\f",
                ["-D", "warnings"],
            ),
            (
                "\r\n\f\v-D\t*\f\n\v",
                ["-D", "*"],
            ),
        )
        for spec in SCRIPTS:
            for value, expected_prefix in cases:
                with self.subTest(script=spec.script, rustflags=value):
                    res = run_wasm_script(spec, extra_env={"RUSTFLAGS": value})
                    self.assertEqual(res.proc.returncode, 0, res.proc.stderr)
                    self.assertFalse(res.rustflags_set)
                    tokens = res.encoded_tokens
                    self.assertEqual(tokens, [*expected_prefix, *res.expected_suffix(spec)])
                    for token in tokens:
                        self.assertNotEqual(token, "")
                        for ch in ("\f", "\v", "\r", "\n"):
                            self.assertNotIn(ch, token)

    def test_encoded_rustflags_preserved_verbatim(self) -> None:
        for spec in SCRIPTS:
            with self.subTest(script=spec.script):
                res = run_wasm_script(
                    spec,
                    extra_env={
                        "CARGO_ENCODED_RUSTFLAGS": f"-C{SEP}target-feature=+simd128"
                    },
                )
                self.assertEqual(res.proc.returncode, 0, res.proc.stderr)
                self.assertFalse(res.rustflags_set)
                self.assertEqual(
                    res.encoded_tokens,
                    ["-C", "target-feature=+simd128", *res.expected_suffix(spec)],
                )

    def test_empty_encoded_rustflags_overrides_rustflags_without_leading_sep(self) -> None:
        for spec in SCRIPTS:
            with self.subTest(script=spec.script):
                res = run_wasm_script(
                    spec,
                    extra_env={
                        "CARGO_ENCODED_RUSTFLAGS": "",
                        "RUSTFLAGS": "-D warnings",
                    },
                )
                self.assertEqual(res.proc.returncode, 0, res.proc.stderr)
                self.assertFalse(res.rustflags_set)
                assert res.encoded_raw is not None
                self.assertFalse(res.encoded_raw.startswith(SEP))
                self.assertEqual(res.encoded_tokens, res.expected_suffix(spec))

    def test_nonempty_encoded_rustflags_overrides_rustflags(self) -> None:
        for spec in SCRIPTS:
            with self.subTest(script=spec.script):
                res = run_wasm_script(
                    spec,
                    extra_env={
                        "CARGO_ENCODED_RUSTFLAGS": f"-C{SEP}target-feature=+simd128",
                        "RUSTFLAGS": "-D warnings",
                    },
                )
                self.assertEqual(res.proc.returncode, 0, res.proc.stderr)
                self.assertFalse(res.rustflags_set)
                self.assertEqual(
                    res.encoded_tokens,
                    ["-C", "target-feature=+simd128", *res.expected_suffix(spec)],
                )

    def test_wasm_opt_with_spaces_in_out_path(self) -> None:
        for spec in SCRIPTS:
            with self.subTest(script=spec.script):
                res = run_wasm_script(spec, extra_args=(), with_wasm_opt=True)
                self.assertEqual(res.proc.returncode, 0, res.proc.stderr)
                self.assertEqual(res.out_bytes, DUMMY_OPT_WASM)
                self.assertIn(f"{res.out_path}.tmp", res.wasm_opt_argv)
                self.assertFalse(res.out_tmp_exists)

    def test_relative_out_with_leading_dash_and_spaces(self) -> None:
        for spec in SCRIPTS:
            with self.subTest(script=spec.script):
                res = run_wasm_script(
                    spec,
                    relative_out=f"-out dir/{spec.crate_dir}.wasm",
                )
                self.assertEqual(res.proc.returncode, 0, res.proc.stderr)
                self.assertEqual(res.out_bytes, DUMMY_WASM)

    def test_strips_trailing_cr_from_rustup_cargo_and_toolchain(self) -> None:
        for spec in SCRIPTS:
            for raw_tc, expected_tc in (
                ("stable-test (default)", "stable-test"),
                ("nightly-test", "nightly-test"),
            ):
                with self.subTest(script=spec.script, toolchain=raw_tc):
                    res = run_wasm_script(
                        spec,
                        rustup_cargo_with_cr=True,
                        rustup_toolchain=raw_tc,
                    )
                    self.assertEqual(res.proc.returncode, 0, res.proc.stderr)
                    self.assertEqual(res.toolchain, expected_tc)


if __name__ == "__main__":
    unittest.main()
