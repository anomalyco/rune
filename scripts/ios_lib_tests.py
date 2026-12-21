#!/usr/bin/env python3
"""Regressions for scripts/ios-lib staticlib target name and Cargo metadata resolution."""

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
IOS_LIB = REPO_ROOT / "scripts" / "ios-lib"
BASH = shutil.which("bash")
PYTHON3 = shutil.which("python3")
REAL_CARGO = shutil.which("cargo")

STUB_UNAME = """#!/bin/sh
echo "${FAKE_UNAME:-Darwin}"
"""

STUB_RUSTUP = """#!/bin/sh
if [ "$1" = "target" ] && [ "$2" = "list" ]; then
  printf '%s\\n' aarch64-apple-ios aarch64-apple-ios-sim x86_64-apple-ios-sim
  exit 0
fi
exit 0
"""

STUB_LIPO = """#!/usr/bin/env python3
import json, os, pathlib, sys
args = sys.argv[1:]
out_path = None
inputs = []
i = 0
while i < len(args):
    if args[i] == "-output":
        out_path = args[i + 1]
        i += 2
    elif args[i] == "-create":
        i += 1
    else:
        inputs.append(args[i])
        i += 1
for inp in inputs:
    if not os.path.isfile(inp):
        sys.stderr.write("stub lipo: missing input: {}\\n".format(inp))
        sys.exit(1)
if not out_path:
    sys.stderr.write("stub lipo: missing -output\\n")
    sys.exit(1)
pathlib.Path(out_path).parent.mkdir(parents=True, exist_ok=True)
pathlib.Path(out_path).write_bytes(b"FAT-ARCHIVE\\n")
with open(os.environ["STUB_LOG"], "a", encoding="utf-8") as fh:
    fh.write(json.dumps({"tool": "lipo", "args": args, "inputs": inputs, "output": out_path}) + "\\n")
"""

STUB_XCODEBUILD = """#!/usr/bin/env python3
import json, os, pathlib, sys
args = sys.argv[1:]
out_path = None
libraries = []
headers = []
i = 0
while i < len(args):
    if args[i] == "-library":
        libraries.append(args[i + 1])
        i += 2
    elif args[i] == "-headers":
        headers.append(args[i + 1])
        i += 2
    elif args[i] == "-output":
        out_path = args[i + 1]
        i += 2
    else:
        i += 1
for lib in libraries:
    if not os.path.isfile(lib):
        sys.stderr.write("stub xcodebuild: missing library: {}\\n".format(lib))
        sys.exit(1)
staged_headers = {}
for hdir in headers:
    if not os.path.isdir(hdir):
        sys.stderr.write("stub xcodebuild: missing headers: {}\\n".format(hdir))
        sys.exit(1)
    files = sorted(os.listdir(hdir))
    modulemap = ""
    mm_path = os.path.join(hdir, "module.modulemap")
    if os.path.isfile(mm_path):
        with open(mm_path, "r", encoding="utf-8") as mf:
            modulemap = mf.read()
    staged_headers[hdir] = {"files": files, "modulemap": modulemap}
if not out_path:
    sys.stderr.write("stub xcodebuild: missing -output\\n")
    sys.exit(1)
out = pathlib.Path(out_path)
out.mkdir(parents=True, exist_ok=True)
(out / "Info.plist").write_text("<plist/>\\n", encoding="utf-8")
with open(os.environ["STUB_LOG"], "a", encoding="utf-8") as fh:
    fh.write(json.dumps({
        "tool": "xcodebuild",
        "args": args,
        "libraries": libraries,
        "headers": headers,
        "staged_headers": staged_headers,
        "output": out_path,
    }) + "\\n")
"""

STUB_CARGO = """#!/usr/bin/env python3
import json, os, pathlib, subprocess, sys

args = sys.argv[1:]
subcmd = args[0] if args else ""
with open(os.environ["STUB_LOG"], "a", encoding="utf-8") as fh:
    fh.write(json.dumps({
        "tool": "cargo",
        "subcmd": subcmd,
        "args": args,
        "cwd": os.getcwd(),
        "cargo_target_dir_present": "CARGO_TARGET_DIR" in os.environ,
        "cargo_target_dir": os.environ.get("CARGO_TARGET_DIR"),
    }) + "\\n")

if subcmd == "metadata":
    fake_json = os.environ.get("FAKE_METADATA_JSON", "")
    if fake_json:
        with open(fake_json, "r", encoding="utf-8") as fh:
            sys.stdout.write(fh.read())
        sys.exit(0)
    real_cargo = os.environ.get("REAL_CARGO", "")
    if not real_cargo:
        sys.stderr.write("stub cargo: REAL_CARGO unset and FAKE_METADATA_JSON unset\\n")
        sys.exit(1)
    proc = subprocess.run([real_cargo] + args)
    sys.exit(proc.returncode)

if subcmd == "build":
    manifest = None
    pkg = None
    triple = None
    release = False
    i = 1
    while i < len(args):
        if args[i] == "--manifest-path":
            manifest = args[i + 1]
            i += 2
        elif args[i] in ("-p", "--package"):
            pkg = args[i + 1]
            i += 2
        elif args[i] == "--target":
            triple = args[i + 1]
            i += 2
        elif args[i] == "--release":
            release = True
            i += 1
        else:
            i += 1
    profile = "release" if release else "debug"
    env_td = os.environ.get("CARGO_TARGET_DIR", "")
    if env_td:
        target_dir = pathlib.Path(env_td)
    else:
        default_td = os.environ.get("FAKE_DEFAULT_TARGET_DIR", "")
        target_dir = pathlib.Path(default_td) if default_td else pathlib.Path(manifest).resolve().parent / "target"
    stem = os.environ.get("FAKE_BUILD_STEM", "")
    if not stem:
        stem = (pkg or "lib").replace("-", "_")
    out_file = target_dir / triple / profile / "lib{}.a".format(stem)
    out_file.parent.mkdir(parents=True, exist_ok=True)
    out_file.write_bytes(b"!<arch>\\n")
    sys.exit(0)

sys.stderr.write("stub cargo: unsupported subcommand: {}\\n".format(subcmd))
sys.exit(1)
"""


def write_file(path: Path, content: str, executable: bool = False) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8", newline="\n") as fh:
        fh.write(content)
    if executable:
        path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return path


def make_crate(
    root: Path,
    pkg_name: str,
    lib_section: str | None = None,
    extra_toml: str = "",
    has_lib_rs: bool = True,
    has_main_rs: bool = False,
    examples: dict[str, str] | None = None,
    headers: dict[str, str] | None = None,
) -> Path:
    lines = [
        "[package]",
        'name = "{}"'.format(pkg_name),
        'version = "0.1.0"',
        'edition = "2021"',
        "",
    ]
    if lib_section is not None:
        lines.append(lib_section.strip())
        lines.append("")
    if extra_toml:
        lines.append(extra_toml.strip())
        lines.append("")
    manifest = write_file(root / "Cargo.toml", "\n".join(lines))
    if has_lib_rs:
        write_file(root / "src" / "lib.rs", "pub fn stub() {}\n")
    if has_main_rs:
        write_file(root / "src" / "main.rs", "fn main() {}\n")
    for name, body in (examples or {}).items():
        write_file(root / "examples" / name, body)
    for name, body in (headers or {}).items():
        write_file(root / "include" / name, body)
    return manifest


def make_metadata_json(
    packages: list[dict[str, object]],
    target_directory: Path,
    default_members: list[str] | None = None,
) -> dict[str, object]:
    return {
        "packages": packages,
        "workspace_members": [p["id"] for p in packages],
        "workspace_default_members": default_members if default_members is not None else [p["id"] for p in packages],
        "resolve": None,
        "target_directory": str(target_directory),
        "version": 1,
        "workspace_root": str(target_directory.parent),
    }


def pkg_entry(
    name: str,
    manifest: Path,
    targets: list[dict[str, object]],
) -> dict[str, object]:
    return {
        "name": name,
        "version": "0.1.0",
        "id": "path+file://{}#0.1.0".format(manifest.parent),
        "manifest_path": str(manifest),
        "targets": targets,
        "dependencies": [],
        "features": {},
    }


@unittest.skipIf(os.name == "nt", "scripts/ios-lib requires a POSIX environment")
@unittest.skipUnless(BASH and PYTHON3, "bash and python3 are required to run scripts/ios-lib")
class IosLibTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.stub_bin = self.tmp / "stub-bin"
        self.stub_bin.mkdir()
        write_file(self.stub_bin / "uname", STUB_UNAME, executable=True)
        write_file(self.stub_bin / "rustup", STUB_RUSTUP, executable=True)
        write_file(self.stub_bin / "lipo", STUB_LIPO, executable=True)
        write_file(self.stub_bin / "xcodebuild", STUB_XCODEBUILD, executable=True)
        self.stub_cargo = write_file(self.stub_bin / "cargo", STUB_CARGO, executable=True)
        self.log_path = self.tmp / "stub.jsonl"

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def read_log(self) -> list[dict[str, object]]:
        if not self.log_path.exists():
            return []
        return [
            json.loads(line)
            for line in self.log_path.read_text(encoding="utf-8").splitlines()
            if line.strip()
        ]

    def run_ios_lib(
        self,
        *args: str,
        script: Path = IOS_LIB,
        cwd: Path | None = None,
        build_stem: str | None = None,
        metadata: dict[str, object] | None = None,
        default_target_dir: Path | None = None,
        cargo_target_dir: str | None = None,
        cargo_bin: str | None = None,
        fake_uname: str | None = None,
    ) -> tuple[subprocess.CompletedProcess[str], list[dict[str, object]]]:
        assert BASH is not None
        if self.log_path.exists():
            self.log_path.unlink()
        env = os.environ.copy()
        env["PATH"] = "{}:{}".format(self.stub_bin, env.get("PATH", ""))
        env["STUB_LOG"] = str(self.log_path)
        env["CARGO"] = cargo_bin if cargo_bin is not None else str(self.stub_cargo)
        if REAL_CARGO:
            env["REAL_CARGO"] = REAL_CARGO
        if build_stem is not None:
            env["FAKE_BUILD_STEM"] = build_stem
        else:
            env.pop("FAKE_BUILD_STEM", None)
        if default_target_dir is not None:
            env["FAKE_DEFAULT_TARGET_DIR"] = str(default_target_dir)
        else:
            env.pop("FAKE_DEFAULT_TARGET_DIR", None)
        if metadata is not None:
            meta_file = self.tmp / "metadata.json"
            write_file(meta_file, json.dumps(metadata))
            env["FAKE_METADATA_JSON"] = str(meta_file)
        else:
            env.pop("FAKE_METADATA_JSON", None)
        if cargo_target_dir is not None:
            env["CARGO_TARGET_DIR"] = cargo_target_dir
        else:
            env.pop("CARGO_TARGET_DIR", None)
        if fake_uname is not None:
            env["FAKE_UNAME"] = fake_uname
        else:
            env.pop("FAKE_UNAME", None)

        proc = subprocess.run(
            [BASH, str(script), *args],
            cwd=str(cwd or self.tmp),
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            check=False,
            timeout=30,
        )
        return proc, self.read_log()

    def _maybe_meta(
        self,
        packages: list[dict[str, object]],
        target_directory: Path,
        default_members: list[str] | None = None,
    ) -> dict[str, object] | None:
        if REAL_CARGO:
            return None
        return make_metadata_json(packages, target_directory, default_members)

    def test_default_simple_and_hyphenated_lib_names(self) -> None:
        for pkg, expected_stem in (("simple", "simple"), ("my-lib", "my_lib")):
            with self.subTest(pkg=pkg):
                crate = self.tmp / "default-{}".format(pkg)
                manifest = make_crate(crate, pkg, '[lib]\ncrate-type = ["staticlib"]')
                meta = self._maybe_meta(
                    [pkg_entry(pkg, manifest, [{"name": expected_stem, "kind": ["staticlib"], "crate_types": ["staticlib"]}])],
                    crate / "target",
                )
                out_dir = self.tmp / "out-{}".format(pkg)
                proc, log = self.run_ios_lib(
                    "--manifest-path", str(manifest),
                    "--package", pkg,
                    "--target", "sim",
                    "--out", str(out_dir),
                    build_stem=expected_stem,
                    metadata=meta,
                )
                self.assertEqual(proc.returncode, 0, proc.stderr)
                xc = [e for e in log if e["tool"] == "xcodebuild"][0]
                self.assertEqual(xc["output"], str(out_dir / "RuneView.xcframework"))
                self.assertTrue(xc["libraries"][0].endswith("/aarch64-apple-ios-sim/release/lib{}.a".format(expected_stem)))

    def test_custom_lib_name_preserves_xcframework_name_and_module(self) -> None:
        crate = self.tmp / "custom-crate"
        manifest = make_crate(crate, "my-lib", '[lib]\nname = "custom_ffi"\ncrate-type = ["staticlib", "rlib"]')
        meta = self._maybe_meta(
            [pkg_entry("my-lib", manifest, [{"name": "custom_ffi", "kind": ["staticlib", "rlib"], "crate_types": ["staticlib", "rlib"]}])],
            crate / "target",
        )
        out_default = self.tmp / "out-default"
        proc, log = self.run_ios_lib(
            "--manifest-path", str(manifest),
            "--package", "my-lib",
            "--target", "sim",
            "--out", str(out_default),
            build_stem="custom_ffi",
            metadata=meta,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        xc = [e for e in log if e["tool"] == "xcodebuild"][0]
        self.assertEqual(xc["output"], str(out_default / "RuneView.xcframework"))
        self.assertTrue(xc["libraries"][0].endswith("/libcustom_ffi.a"))
        staged = next(iter(xc["staged_headers"].values()))
        self.assertIn("RuneView.h", staged["files"])
        self.assertIn("module RuneViewBinary {", staged["modulemap"])

        out_named = self.tmp / "out-named"
        proc2, log2 = self.run_ios_lib(
            "--manifest-path", str(manifest),
            "--package", "my-lib",
            "--name", "Custom-Kit",
            "--target", "sim",
            "--out", str(out_named),
            build_stem="custom_ffi",
            metadata=meta,
        )
        self.assertEqual(proc2.returncode, 0, proc2.stderr)
        xc2 = [e for e in log2 if e["tool"] == "xcodebuild"][0]
        self.assertEqual(xc2["output"], str(out_named / "Custom-Kit.xcframework"))
        self.assertTrue(xc2["libraries"][0].endswith("/libcustom_ffi.a"))
        staged2 = next(iter(xc2["staged_headers"].values()))
        self.assertIn("RuneView.h", staged2["files"])
        self.assertIn("module CustomKitBinary {", staged2["modulemap"])

    def test_custom_hyphenated_lib_name_normalizes_to_underscores(self) -> None:
        crate = self.tmp / "hyphen-lib"
        manifest = make_crate(crate, "my-lib", '[lib]\nname = "custom_ffi"\ncrate-type = ["staticlib"]')
        meta = make_metadata_json(
            [pkg_entry("my-lib", manifest, [{"name": "custom-ffi", "kind": ["staticlib"], "crate_types": ["staticlib"]}])],
            crate / "target",
        )
        out_dir = self.tmp / "out-hyphen-lib"
        proc, log = self.run_ios_lib(
            "--manifest-path", str(manifest),
            "--package", "my-lib",
            "--target", "sim",
            "--out", str(out_dir),
            build_stem="custom_ffi",
            metadata=meta,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        xc = [e for e in log if e["tool"] == "xcodebuild"][0]
        self.assertTrue(xc["libraries"][0].endswith("/libcustom_ffi.a"))

    def test_debug_and_release_profiles(self) -> None:
        crate = self.tmp / "profiles"
        manifest = make_crate(crate, "my-lib", '[lib]\nname = "custom_ffi"\ncrate-type = ["staticlib"]')
        meta = self._maybe_meta(
            [pkg_entry("my-lib", manifest, [{"name": "custom_ffi", "kind": ["staticlib"], "crate_types": ["staticlib"]}])],
            crate / "target",
        )
        for flag, expected_profile, expect_release_flag in (
            ("--debug", "debug", False),
            ("--release", "release", True),
        ):
            with self.subTest(profile=expected_profile):
                out_dir = self.tmp / "out-{}".format(expected_profile)
                proc, log = self.run_ios_lib(
                    "--manifest-path", str(manifest),
                    "--target", "sim",
                    flag,
                    "--out", str(out_dir),
                    build_stem="custom_ffi",
                    metadata=meta,
                )
                self.assertEqual(proc.returncode, 0, proc.stderr)
                builds = [e for e in log if e["tool"] == "cargo" and e["subcmd"] == "build"]
                self.assertEqual(len(builds), 1)
                self.assertEqual("--release" in builds[0]["args"], expect_release_flag)
                xc = [e for e in log if e["tool"] == "xcodebuild"][0]
                self.assertTrue(xc["libraries"][0].endswith("/aarch64-apple-ios-sim/{}/libcustom_ffi.a".format(expected_profile)))

    def test_target_modes_and_universal_sim(self) -> None:
        crate = self.tmp / "targets"
        manifest = make_crate(crate, "my-lib", '[lib]\nname = "custom_ffi"\ncrate-type = ["staticlib"]')
        meta = self._maybe_meta(
            [pkg_entry("my-lib", manifest, [{"name": "custom_ffi", "kind": ["staticlib"], "crate_types": ["staticlib"]}])],
            crate / "target",
        )

        cases = [
            (["--target", "sim"], ["/aarch64-apple-ios-sim/release/libcustom_ffi.a"], False),
            (["--target", "device"], ["/aarch64-apple-ios/release/libcustom_ffi.a"], False),
            (
                ["--target", "all"],
                [
                    "/aarch64-apple-ios/release/libcustom_ffi.a",
                    "/aarch64-apple-ios-sim/release/libcustom_ffi.a",
                ],
                False,
            ),
            (["--target", "all", "--universal-sim"], ["/aarch64-apple-ios/release/libcustom_ffi.a"], True),
        ]
        for flags, suffixes, expect_lipo in cases:
            with self.subTest(flags=flags):
                out_dir = self.tmp / "out-{}".format("_".join(f.strip("-") for f in flags))
                proc, log = self.run_ios_lib(
                    "--manifest-path", str(manifest),
                    *flags,
                    "--out", str(out_dir),
                    build_stem="custom_ffi",
                    metadata=meta,
                )
                self.assertEqual(proc.returncode, 0, proc.stderr)
                lipos = [e for e in log if e["tool"] == "lipo"]
                xc = [e for e in log if e["tool"] == "xcodebuild"][0]
                if not expect_lipo:
                    self.assertEqual(lipos, [])
                    self.assertEqual(len(xc["libraries"]), len(suffixes))
                    for lib, suffix in zip(xc["libraries"], suffixes):
                        self.assertTrue(lib.endswith(suffix), (lib, suffix))
                else:
                    self.assertEqual(len(lipos), 1)
                    lipo = lipos[0]
                    self.assertTrue(lipo["inputs"][0].endswith("/aarch64-apple-ios-sim/release/libcustom_ffi.a"))
                    self.assertTrue(lipo["inputs"][1].endswith("/x86_64-apple-ios-sim/release/libcustom_ffi.a"))
                    self.assertEqual(os.path.basename(lipo["output"]), "libcustom_ffi.a")
                    self.assertIn("rune-ios-lib.", os.path.dirname(lipo["output"]))
                    self.assertEqual(len(xc["libraries"]), 2)
                    self.assertTrue(xc["libraries"][0].endswith(suffixes[0]))
                    self.assertEqual(xc["libraries"][1], lipo["output"])

    def test_cargo_target_dir_variants(self) -> None:
        crate = self.tmp / "target-dirs"
        manifest = make_crate(crate, "my-lib", '[lib]\nname = "custom_ffi"\ncrate-type = ["staticlib"]')
        meta = self._maybe_meta(
            [pkg_entry("my-lib", manifest, [{"name": "custom_ffi", "kind": ["staticlib"], "crate_types": ["staticlib"]}])],
            crate / "target",
        )
        run_cwd = self.tmp / "cwd"
        run_cwd.mkdir()
        abs_td = self.tmp / "abs-target"

        cases = [
            ("unset", None, crate / "target", False),
            ("absolute", str(abs_td), abs_td, True),
            ("relative", "rel-target", run_cwd / "rel-target", True),
            ("empty", "", crate / "target", False),
        ]
        for label, env_val, expected_td, expect_present in cases:
            with self.subTest(case=label):
                proc, log = self.run_ios_lib(
                    "--manifest-path", str(manifest),
                    "--target", "sim",
                    cwd=run_cwd,
                    build_stem="custom_ffi",
                    metadata=meta,
                    cargo_target_dir=env_val,
                )
                self.assertEqual(proc.returncode, 0, proc.stderr)
                builds = [e for e in log if e["tool"] == "cargo" and e["subcmd"] == "build"]
                self.assertEqual(builds[0]["cargo_target_dir_present"], expect_present)
                xc = [e for e in log if e["tool"] == "xcodebuild"][0]
                self.assertEqual(
                    Path(xc["libraries"][0]).resolve(),
                    (expected_td / "aarch64-apple-ios-sim" / "release" / "libcustom_ffi.a").resolve(),
                )
                self.assertEqual(
                    Path(xc["output"]).resolve(),
                    (expected_td / "ios" / "RuneView.xcframework").resolve(),
                )

    def test_workspace_package_header_discovery_and_default_members(self) -> None:
        ws = self.tmp / "ws"
        c1 = ws / "crates" / "alpha-lib"
        c2 = ws / "crates" / "beta-lib"
        m1 = make_crate(
            c1,
            "alpha-lib",
            '[lib]\nname = "alpha_ffi"\ncrate-type = ["staticlib"]',
            headers={"alpha.h": "void alpha_init(void);\n"},
        )
        m2 = make_crate(c2, "beta-lib", '[lib]\nname = "beta_ffi"\ncrate-type = ["staticlib"]')
        ws_manifest = write_file(
            ws / "Cargo.toml",
            '[workspace]\nresolver = "2"\nmembers = ["crates/alpha-lib", "crates/beta-lib"]\n',
        )
        e1 = pkg_entry("alpha-lib", m1, [{"name": "alpha_ffi", "kind": ["staticlib"], "crate_types": ["staticlib"]}])
        e2 = pkg_entry("beta-lib", m2, [{"name": "beta_ffi", "kind": ["staticlib"], "crate_types": ["staticlib"]}])

        # --package discovers <crate-dir>/include/alpha.h
        out_dir = self.tmp / "out-ws"
        proc, log = self.run_ios_lib(
            "--manifest-path", str(ws_manifest),
            "--package", "alpha-lib",
            "--target", "sim",
            "--out", str(out_dir),
            build_stem="alpha_ffi",
            default_target_dir=ws / "target",
            metadata=self._maybe_meta([e1, e2], ws / "target"),
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        xc = [e for e in log if e["tool"] == "xcodebuild"][0]
        self.assertTrue(xc["libraries"][0].endswith("/libalpha_ffi.a"))
        staged = next(iter(xc["staged_headers"].values()))
        self.assertIn("alpha.h", staged["files"])
        self.assertIn('header "alpha.h"', staged["modulemap"])

        # Ambiguous multi-package workspace without --package fails fast before build
        proc_amb, log_amb = self.run_ios_lib(
            "--manifest-path", str(ws_manifest),
            "--target", "sim",
            metadata=self._maybe_meta([e1, e2], ws / "target"),
        )
        self.assertEqual(proc_amb.returncode, 1)
        self.assertIn("--package is required", proc_amb.stderr)
        self.assertEqual([e for e in log_amb if e["tool"] == "cargo" and e["subcmd"] == "build"], [])

        # Positional crate dir resolves beta-lib
        proc_dir, log_dir = self.run_ios_lib(
            str(c2),
            "--target", "sim",
            "--out", str(self.tmp / "out-beta"),
            build_stem="beta_ffi",
            default_target_dir=ws / "target",
            metadata=self._maybe_meta([e1, e2], ws / "target"),
        )
        self.assertEqual(proc_dir.returncode, 0, proc_dir.stderr)
        xc_dir = [e for e in log_dir if e["tool"] == "xcodebuild"][0]
        self.assertTrue(xc_dir["libraries"][0].endswith("/libbeta_ffi.a"))

        # Single workspace default-members selects beta-lib without --package
        write_file(
            ws_manifest,
            '[workspace]\nresolver = "2"\nmembers = ["crates/alpha-lib", "crates/beta-lib"]\n'
            'default-members = ["crates/beta-lib"]\n',
        )
        proc_dm, log_dm = self.run_ios_lib(
            "--manifest-path", str(ws_manifest),
            "--target", "sim",
            "--out", str(self.tmp / "out-dm"),
            build_stem="beta_ffi",
            default_target_dir=ws / "target",
            metadata=self._maybe_meta([e1, e2], ws / "target", default_members=[str(e2["id"])]),
        )
        self.assertEqual(proc_dm.returncode, 0, proc_dm.stderr)
        xc_dm = [e for e in log_dm if e["tool"] == "xcodebuild"][0]
        self.assertTrue(xc_dm["libraries"][0].endswith("/libbeta_ffi.a"))

    def test_default_repo_falls_back_to_ios_hello(self) -> None:
        fake_repo = self.tmp / "repo"
        copied = fake_repo / "scripts" / "ios-lib"
        copied.parent.mkdir(parents=True)
        shutil.copy2(IOS_LIB, copied)
        hello_dir = fake_repo / "examples" / "ios-hello"
        other_dir = fake_repo / "crates" / "other"
        m_hello = make_crate(
            hello_dir,
            "ios-hello",
            '[lib]\nname = "hello_ffi"\ncrate-type = ["staticlib"]',
            headers={"hello.h": "void hello(void);\n"},
        )
        m_other = make_crate(other_dir, "other", '[lib]\ncrate-type = ["rlib"]')
        ws_manifest = write_file(
            fake_repo / "Cargo.toml",
            '[workspace]\nresolver = "2"\nmembers = ["examples/ios-hello", "crates/other"]\n',
        )
        e_hello = pkg_entry("ios-hello", m_hello, [{"name": "hello_ffi", "kind": ["staticlib"], "crate_types": ["staticlib"]}])
        e_other = pkg_entry("other", m_other, [{"name": "other", "kind": ["rlib"], "crate_types": ["rlib"]}])

        proc, log = self.run_ios_lib(
            "--target", "sim",
            "--out", str(self.tmp / "out-hello"),
            script=copied,
            build_stem="hello_ffi",
            default_target_dir=fake_repo / "target",
            metadata=self._maybe_meta([e_hello, e_other], fake_repo / "target"),
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        xc = [e for e in log if e["tool"] == "xcodebuild"][0]
        self.assertTrue(xc["libraries"][0].endswith("/libhello_ffi.a"))
        staged = next(iter(xc["staged_headers"].values()))
        self.assertIn("hello.h", staged["files"])

        # Explicit --manifest-path pointing at default root manifest also picks ios-hello
        proc2, log2 = self.run_ios_lib(
            "--manifest-path", str(ws_manifest),
            "--target", "sim",
            "--out", str(self.tmp / "out-hello2"),
            script=copied,
            build_stem="hello_ffi",
            default_target_dir=fake_repo / "target",
            metadata=self._maybe_meta([e_hello, e_other], fake_repo / "target"),
        )
        self.assertEqual(proc2.returncode, 0, proc2.stderr)
        xc2 = [e for e in log2 if e["tool"] == "xcodebuild"][0]
        self.assertTrue(xc2["libraries"][0].endswith("/libhello_ffi.a"))

    def test_example_staticlib_is_ignored(self) -> None:
        # 1. Example-only staticlib -> no [lib] target
        c_only = self.tmp / "ex-only"
        m_only = make_crate(
            c_only,
            "ex-only",
            lib_section=None,
            extra_toml='[[example]]\nname = "demo"\ncrate-type = ["staticlib"]',
            has_lib_rs=False,
            examples={"demo.rs": "pub fn demo() {}\n"},
        )
        proc, log = self.run_ios_lib(
            "--manifest-path", str(m_only),
            "--target", "sim",
            metadata=self._maybe_meta(
                [pkg_entry("ex-only", m_only, [{"name": "demo", "kind": ["example"], "crate_types": ["staticlib"]}])],
                c_only / "target",
            ),
        )
        self.assertEqual(proc.returncode, 1)
        self.assertIn("has no [lib] target", proc.stderr)
        self.assertEqual([e for e in log if e["tool"] == "cargo" and e["subcmd"] == "build"], [])

        # 2. Example staticlib + rlib-only [lib] -> fails lacking staticlib
        c_rlib = self.tmp / "ex-plus-rlib"
        m_rlib = make_crate(
            c_rlib,
            "ex-plus-rlib",
            lib_section='[lib]\ncrate-type = ["rlib"]',
            extra_toml='[[example]]\nname = "demo"\ncrate-type = ["staticlib"]',
            examples={"demo.rs": "pub fn demo() {}\n"},
        )
        proc2, log2 = self.run_ios_lib(
            "--manifest-path", str(m_rlib),
            "--target", "sim",
            metadata=self._maybe_meta(
                [pkg_entry("ex-plus-rlib", m_rlib, [
                    {"name": "demo", "kind": ["example"], "crate_types": ["staticlib"]},
                    {"name": "ex_plus_rlib", "kind": ["rlib"], "crate_types": ["rlib"]},
                ])],
                c_rlib / "target",
            ),
        )
        self.assertEqual(proc2.returncode, 1)
        self.assertIn('does not include crate-type "staticlib"', proc2.stderr)
        self.assertEqual([e for e in log2 if e["tool"] == "cargo" and e["subcmd"] == "build"], [])

        # 3. Example staticlib listed before real staticlib [lib] -> picks [lib]
        c_both = self.tmp / "ex-plus-static"
        m_both = make_crate(
            c_both,
            "ex-plus-static",
            lib_section='[lib]\nname = "real_ffi"\ncrate-type = ["staticlib"]',
            extra_toml='[[example]]\nname = "wrong_demo"\ncrate-type = ["staticlib"]',
            examples={"wrong_demo.rs": "pub fn demo() {}\n"},
        )
        meta_both = make_metadata_json(
            [pkg_entry("ex-plus-static", m_both, [
                {"name": "wrong_demo", "kind": ["example"], "crate_types": ["staticlib"]},
                {"name": "real_ffi", "kind": ["staticlib"], "crate_types": ["staticlib"]},
            ])],
            c_both / "target",
        )
        proc3, log3 = self.run_ios_lib(
            "--manifest-path", str(m_both),
            "--target", "sim",
            "--out", str(self.tmp / "out-both"),
            build_stem="real_ffi",
            metadata=meta_both,
        )
        self.assertEqual(proc3.returncode, 0, proc3.stderr)
        xc3 = [e for e in log3 if e["tool"] == "xcodebuild"][0]
        self.assertTrue(xc3["libraries"][0].endswith("/libreal_ffi.a"))

    def test_fail_fast_errors_before_cargo_build(self) -> None:
        # Bin-only package
        c_bin = self.tmp / "bin-only"
        m_bin = make_crate(c_bin, "bin-only", lib_section=None, has_lib_rs=False, has_main_rs=True)
        proc, log = self.run_ios_lib(
            "--manifest-path", str(m_bin),
            "--target", "sim",
            metadata=self._maybe_meta(
                [pkg_entry("bin-only", m_bin, [{"name": "bin-only", "kind": ["bin"], "crate_types": ["bin"]}])],
                c_bin / "target",
            ),
        )
        self.assertEqual(proc.returncode, 1)
        self.assertIn("has no [lib] target", proc.stderr)
        self.assertEqual([e for e in log if e["tool"] == "cargo" and e["subcmd"] == "build"], [])

        # rlib-only package
        c_rlib = self.tmp / "rlib-only"
        m_rlib = make_crate(c_rlib, "rlib-only", lib_section='[lib]\ncrate-type = ["rlib"]')
        proc, log = self.run_ios_lib(
            "--manifest-path", str(m_rlib),
            "--target", "sim",
            metadata=self._maybe_meta(
                [pkg_entry("rlib-only", m_rlib, [{"name": "rlib_only", "kind": ["rlib"], "crate_types": ["rlib"]}])],
                c_rlib / "target",
            ),
        )
        self.assertEqual(proc.returncode, 1)
        self.assertIn('does not include crate-type "staticlib"', proc.stderr)
        self.assertEqual([e for e in log if e["tool"] == "cargo" and e["subcmd"] == "build"], [])

        # Nonexistent package
        proc, log = self.run_ios_lib(
            "--manifest-path", str(m_rlib),
            "--package", "no-such-pkg",
            "--target", "sim",
            metadata=self._maybe_meta(
                [pkg_entry("rlib-only", m_rlib, [{"name": "rlib_only", "kind": ["rlib"], "crate_types": ["rlib"]}])],
                c_rlib / "target",
            ),
        )
        self.assertEqual(proc.returncode, 1)
        self.assertIn("package 'no-such-pkg' not found", proc.stderr)
        self.assertEqual([e for e in log if e["tool"] == "cargo" and e["subcmd"] == "build"], [])

        # Missing manifest
        missing = self.tmp / "nope" / "Cargo.toml"
        proc, log = self.run_ios_lib("--manifest-path", str(missing), "--target", "sim")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("manifest not found", proc.stderr)
        self.assertEqual(log, [])

        # Missing cargo binary
        proc, log = self.run_ios_lib(
            "--manifest-path", str(m_rlib),
            "--target", "sim",
            cargo_bin=str(self.tmp / "missing-cargo"),
        )
        self.assertEqual(proc.returncode, 1)
        self.assertIn("cargo not found", proc.stderr)

    def test_empty_missing_and_invalid_cli_flags(self) -> None:
        cases = [
            (["--package", ""], "--package must not be empty"),
            (["-p", ""], "--package must not be empty"),
            (["--package"], "--package requires a value"),
            (["--manifest-path", ""], "--manifest-path must not be empty"),
            (["--manifest-path"], "--manifest-path requires a value"),
            (["--target", "bogus"], "unsupported --target value"),
        ]
        for args, expected in cases:
            with self.subTest(args=args):
                proc, log = self.run_ios_lib(*args)
                self.assertEqual(proc.returncode, 1)
                self.assertIn(expected, proc.stderr)
                self.assertEqual(log, [])

    def test_non_darwin_fails_before_metadata(self) -> None:
        proc, log = self.run_ios_lib("--target", "sim", fake_uname="Linux")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("macOS with Xcode is required", proc.stderr)
        self.assertEqual(log, [])


if __name__ == "__main__":
    unittest.main()
