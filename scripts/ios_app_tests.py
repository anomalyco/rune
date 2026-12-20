#!/usr/bin/env python3
"""Tests for scripts/ios-app Cargo metadata and version resolution."""

from __future__ import annotations

import json
import os
from pathlib import Path
import plistlib
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True

REPO_ROOT = Path(__file__).resolve().parent.parent
IOS_APP = REPO_ROOT / "scripts" / "ios-app"
BASH = shutil.which("bash")
USE_STUB_METADATA = (
    os.environ.get("RUNE_IOS_APP_TEST_STUB_CARGO") == "1"
    or shutil.which("cargo") is None
)
REAL_CARGO = None if USE_STUB_METADATA else shutil.which("cargo")

CUSTOM_INFO_PLIST = """<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key>
    <string>com.example.custom</string>
    <key>CFBundleShortVersionString</key>
    <string>8.8.8</string>
</dict>
</plist>
"""

STUB_CARGO_PY = r"""import json
import os
import subprocess
import sys
from pathlib import Path

args = sys.argv[1:]
log_path = os.environ.get("FAKE_CARGO_LOG")
if log_path:
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(args) + "\n")

if not args:
    sys.stderr.write("stub-cargo: missing subcommand\n")
    sys.exit(2)

subcmd = args[0]
if subcmd == "metadata":
    if "--no-deps" not in args[1:]:
        sys.stderr.write("stub-cargo: expected --no-deps in metadata invocation\n")
        sys.exit(98)
    real_cargo = os.environ.get("FAKE_REAL_CARGO")
    if real_cargo:
        proc = subprocess.run([real_cargo, *args], check=False)
        sys.exit(proc.returncode)
    manifest = None
    i = 1
    while i < len(args):
        if args[i] == "--manifest-path" and i + 1 < len(args):
            manifest = os.path.realpath(args[i + 1])
            break
        i += 1
    map_path = os.environ["FAKE_CARGO_METADATA_MAP"]
    with open(map_path, "r", encoding="utf-8") as fh:
        mapping = json.load(fh)
    entry = mapping.get(manifest)
    if entry is None:
        sys.stderr.write(f"error: failed to parse manifest at `{manifest}`\n")
        sys.exit(101)
    payload = dict(entry)
    env_target = os.environ.get("CARGO_TARGET_DIR")
    if env_target:
        payload["target_directory"] = os.path.abspath(env_target)
    sys.stdout.write(json.dumps(payload) + "\n")
    sys.exit(0)

if subcmd == "build":
    target = "aarch64-apple-ios-sim"
    bin_name = None
    pkg_name = None
    profile = "debug"
    i = 1
    while i < len(args):
        tok = args[i]
        if tok == "--target" and i + 1 < len(args):
            target = args[i + 1]
            i += 2
        elif tok == "--bin" and i + 1 < len(args):
            bin_name = args[i + 1]
            i += 2
        elif tok in ("-p", "--package") and i + 1 < len(args):
            pkg_name = args[i + 1]
            i += 2
        elif tok == "--release":
            profile = "release"
            i += 1
        else:
            i += 1
    out_name = bin_name or pkg_name or "app"
    target_dir = os.environ.get("CARGO_TARGET_DIR") or os.environ["FAKE_CARGO_DEFAULT_TARGET_DIR"]
    bin_path = Path(target_dir) / target / profile / out_name
    bin_path.parent.mkdir(parents=True, exist_ok=True)
    bin_path.write_bytes(b"#!/bin/sh\n")
    sys.exit(0)

sys.stderr.write(f"stub-cargo: unexpected subcommand {subcmd!r}\n")
sys.exit(99)
"""


def write_text(path: Path, content: str, executable: bool = False) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8", newline="\n") as fh:
        fh.write(content)
    if executable:
        path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def write_crate(
    crate_dir: Path,
    name: str,
    version: str | None = "0.1.0",
    *,
    standalone: bool = True,
    workspace_version: bool = False,
) -> Path:
    lines = [
        "[package]",
        f'name = "{name}"',
        "version.workspace = true" if workspace_version else f'version = "{version}"',
        'edition = "2021"',
        "",
    ]
    if standalone:
        lines.extend(["[workspace]", ""])
    manifest = crate_dir / "Cargo.toml"
    write_text(manifest, "\n".join(lines))
    write_text(crate_dir / "src" / "main.rs", "fn main() {}\n")
    return manifest


def pkg_entry(name: str, version: str, manifest: Path) -> dict[str, object]:
    real_manifest = os.path.realpath(manifest)
    pkg_dir = os.path.dirname(real_manifest)
    return {
        "name": name,
        "version": version,
        "id": f"path+file://{pkg_dir}#{name}@{version}",
        "manifest_path": real_manifest,
    }


def make_metadata(
    packages: list[dict[str, object]],
    target_dir: Path,
    default_members: list[str] | None = None,
) -> dict[str, object]:
    ids = [str(p["id"]) for p in packages]
    return {
        "version": 1,
        "packages": packages,
        "workspace_members": ids,
        "workspace_default_members": ids if default_members is None else default_members,
        "target_directory": os.path.realpath(target_dir),
    }


def read_plist(app_dir: Path) -> dict[str, object]:
    with (app_dir / "Info.plist").open("rb") as fh:
        return plistlib.load(fh)


def run_ios_app(
    tmp_dir: Path,
    *args: str,
    script: Path = IOS_APP,
    cwd: Path | None = None,
    uname_s: str = "Darwin",
    metadata_map: dict[Path, dict[str, object]] | None = None,
    default_build_target_dir: Path | None = None,
    extra_env: dict[str, str | None] | None = None,
) -> tuple[subprocess.CompletedProcess[str], list[list[str]]]:
    assert BASH is not None
    stub_bin = tmp_dir / "stub-bin"
    stub_bin.mkdir(parents=True, exist_ok=True)
    write_text(
        stub_bin / "uname",
        f'#!/bin/sh\nif [ "${{1:-}}" = "-s" ]; then printf \'%s\\n\' "{uname_s}"; else printf \'%s\\n\' "{uname_s}"; fi\n',
        executable=True,
    )
    write_text(
        stub_bin / "rustup",
        "#!/bin/sh\nprintf 'aarch64-apple-ios-sim\\nx86_64-apple-ios-sim\\naarch64-apple-ios\\n'\n",
        executable=True,
    )
    stub_cargo_py = tmp_dir / "stub_cargo.py"
    write_text(stub_cargo_py, STUB_CARGO_PY)
    stub_cargo = stub_bin / "cargo"
    write_text(
        stub_cargo,
        f'#!/bin/sh\nexec "{sys.executable}" "{stub_cargo_py}" "$@"\n',
        executable=True,
    )
    log_path = tmp_dir / "cargo.log"
    if log_path.exists():
        log_path.unlink()

    map_path = tmp_dir / "metadata_map.json"
    serialized = {
        os.path.realpath(k): v for k, v in (metadata_map or {}).items()
    }
    write_text(map_path, json.dumps(serialized))

    env = os.environ.copy()
    for key in (
        "CARGO",
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_TARGET_DIR",
        "IPHONEOS_DEPLOYMENT_TARGET",
        "RUSTC_WRAPPER",
        "FAKE_REAL_CARGO",
    ):
        env.pop(key, None)
    env["PATH"] = f"{stub_bin}{os.pathsep}{env.get('PATH', '')}"
    env["CARGO"] = str(stub_cargo)
    env["FAKE_CARGO_LOG"] = str(log_path)
    env["FAKE_CARGO_METADATA_MAP"] = str(map_path)
    env["FAKE_CARGO_DEFAULT_TARGET_DIR"] = str(default_build_target_dir or (tmp_dir / "target"))
    if REAL_CARGO is not None:
        env["FAKE_REAL_CARGO"] = REAL_CARGO
    if extra_env:
        for key, value in extra_env.items():
            if value is None:
                env.pop(key, None)
            else:
                env[key] = value

    proc = subprocess.run(
        [BASH, str(script), *args],
        cwd=str(cwd or tmp_dir),
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=False,
        timeout=30,
    )
    calls = (
        [json.loads(line) for line in log_path.read_text(encoding="utf-8").splitlines() if line.strip()]
        if log_path.exists()
        else []
    )
    return proc, calls


def make_prebuilt(tmp_dir: Path) -> Path:
    binary = tmp_dir / "prebuilt-bin"
    binary.write_bytes(b"#!/bin/sh\n")
    return binary


def copy_temp_repo(tmp_dir: Path) -> tuple[Path, Path, dict[Path, dict[str, object]]]:
    repo = tmp_dir / "repo"
    script = repo / "scripts" / "ios-app"
    script.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(IOS_APP, script)
    script.chmod(script.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    root_manifest = repo / "Cargo.toml"
    write_text(
        root_manifest,
        '[workspace]\nresolver = "2"\nmembers = ["examples/ios-hello", "examples/other"]\n',
    )
    hello_manifest = write_crate(repo / "examples" / "ios-hello", "ios-hello", "0.0.1", standalone=False)
    other_manifest = write_crate(repo / "examples" / "other", "other", "9.9.9", standalone=False)
    meta = make_metadata(
        [pkg_entry("ios-hello", "0.0.1", hello_manifest), pkg_entry("other", "9.9.9", other_manifest)],
        repo / "target",
    )
    return repo, script, {root_manifest: meta, hello_manifest: meta, other_manifest: meta}


@unittest.skipUnless(BASH is not None, "bash is required to run scripts/ios-app")
class IosAppTests(unittest.TestCase):
    def test_single_crate_manifest_path_without_package(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rune-ios-app-") as tmp:
            root = Path(tmp)
            crate = root / "my-app"
            manifest = write_crate(crate, "my-app", "2.3.4")
            meta = make_metadata([pkg_entry("my-app", "2.3.4", manifest)], crate / "target")
            out = root / "out"
            proc, calls = run_ios_app(
                root,
                "--manifest-path",
                str(manifest),
                "--binary",
                str(make_prebuilt(root)),
                "--no-sign",
                "--out",
                str(out),
                metadata_map={manifest: meta},
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual([c[0] for c in calls], ["metadata"])
            plist = read_plist(out / "my-app.app")
            self.assertEqual(plist["CFBundleShortVersionString"], "2.3.4")
            self.assertEqual(plist["CFBundleExecutable"], "my-app")
            self.assertEqual(plist["CFBundleIdentifier"], "dev.rune.my-app")
            self.assertEqual(plist["CFBundleName"], "my-app")
            self.assertEqual(plist["CFBundleDisplayName"], "my-app")

    def test_single_crate_package_and_manifest_path(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rune-ios-app-") as tmp:
            root = Path(tmp)
            crate = root / "my-app"
            manifest = write_crate(crate, "my-app", "2.3.4")
            meta = make_metadata([pkg_entry("my-app", "2.3.4", manifest)], crate / "target")
            out = root / "out"
            proc, _ = run_ios_app(
                root,
                "--package",
                "my-app",
                "--manifest-path",
                str(manifest),
                "--binary",
                str(make_prebuilt(root)),
                "--no-sign",
                "--out",
                str(out),
                metadata_map={manifest: meta},
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            plist = read_plist(out / "my-app.app")
            self.assertEqual(plist["CFBundleShortVersionString"], "2.3.4")
            self.assertEqual(plist["CFBundleIdentifier"], "dev.rune.my-app")

    def test_underscore_package_bundle_id_sanitization(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rune-ios-app-") as tmp:
            root = Path(tmp)
            crate = root / "my_cool_app"
            manifest = write_crate(crate, "my_cool_app", "1.2.0")
            meta = make_metadata([pkg_entry("my_cool_app", "1.2.0", manifest)], crate / "target")
            out = root / "out"
            proc, _ = run_ios_app(
                root,
                "--manifest-path",
                str(manifest),
                "--binary",
                str(make_prebuilt(root)),
                "--no-sign",
                "--out",
                str(out),
                metadata_map={manifest: meta},
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            plist = read_plist(out / "my_cool_app.app")
            self.assertEqual(plist["CFBundleShortVersionString"], "1.2.0")
            self.assertEqual(plist["CFBundleIdentifier"], "dev.rune.my-cool-app")

    def test_positional_crate_dir_without_manifest_path(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rune-ios-app-") as tmp:
            root = Path(tmp)
            crate = root / "my-app"
            manifest = write_crate(crate, "my-app", "2.3.4")
            meta = make_metadata([pkg_entry("my-app", "2.3.4", manifest)], crate / "target")
            binary = make_prebuilt(root)
            for arg in (str(crate), "my-app"):
                with self.subTest(arg=arg):
                    out = root / f"out-{Path(arg).name}"
                    proc, _ = run_ios_app(
                        root,
                        "--binary",
                        str(binary),
                        "--no-sign",
                        "--out",
                        str(out),
                        arg,
                        cwd=root,
                        metadata_map={manifest: meta},
                    )
                    self.assertEqual(proc.returncode, 0, proc.stderr)
                    plist = read_plist(out / "my-app.app")
                    self.assertEqual(plist["CFBundleShortVersionString"], "2.3.4")
                    self.assertEqual(plist["CFBundleExecutable"], "my-app")
                    self.assertEqual(plist["CFBundleIdentifier"], "dev.rune.my-app")

    def test_workspace_members_distinct_versions(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rune-ios-app-") as tmp:
            root = Path(tmp)
            ws = root / "ws"
            ws_manifest = ws / "Cargo.toml"
            write_text(ws_manifest, '[workspace]\nresolver = "2"\nmembers = ["member-a", "member-b"]\n')
            ma = write_crate(ws / "member-a", "member-a", "1.2.3", standalone=False)
            mb = write_crate(ws / "member-b", "member-b", "4.5.6", standalone=False)
            meta = make_metadata(
                [pkg_entry("member-a", "1.2.3", ma), pkg_entry("member-b", "4.5.6", mb)],
                ws / "target",
            )
            mmap = {ws_manifest: meta, ma: meta, mb: meta}
            binary = make_prebuilt(root)
            cases = [
                ("pkg-b", ["--manifest-path", str(ws_manifest), "--package", "member-b"], "member-b", "4.5.6"),
                ("pkg-a", ["--manifest-path", str(ws_manifest), "-p", "member-a"], "member-a", "1.2.3"),
                ("pos-name", ["--manifest-path", str(ws_manifest), "member-b"], "member-b", "4.5.6"),
                ("member-manifest", ["--manifest-path", str(mb)], "member-b", "4.5.6"),
                ("pos-dir-with-ws", ["--manifest-path", str(ws_manifest), str(ws / "member-a")], "member-a", "1.2.3"),
            ]
            for label, extra_args, expected_name, expected_ver in cases:
                with self.subTest(label=label):
                    out = root / f"out-{label}"
                    proc, _ = run_ios_app(
                        root,
                        *extra_args,
                        "--binary",
                        str(binary),
                        "--no-sign",
                        "--out",
                        str(out),
                        metadata_map=mmap,
                    )
                    self.assertEqual(proc.returncode, 0, proc.stderr)
                    plist = read_plist(out / f"{expected_name}.app")
                    self.assertEqual(plist["CFBundleShortVersionString"], expected_ver)
                    self.assertEqual(plist["CFBundleIdentifier"], f"dev.rune.{expected_name}")

    def test_workspace_inherited_version(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rune-ios-app-") as tmp:
            root = Path(tmp)
            ws = root / "ws"
            ws_manifest = ws / "Cargo.toml"
            write_text(
                ws_manifest,
                '[workspace]\nresolver = "2"\nmembers = ["inherited-app", "other"]\n\n'
                '[workspace.package]\nversion = "7.8.9"\n',
            )
            mi = write_crate(ws / "inherited-app", "inherited-app", standalone=False, workspace_version=True)
            mo = write_crate(ws / "other", "other", "0.2.0", standalone=False)
            meta = make_metadata(
                [pkg_entry("inherited-app", "7.8.9", mi), pkg_entry("other", "0.2.0", mo)],
                ws / "target",
            )
            mmap = {ws_manifest: meta, mi: meta, mo: meta}
            binary = make_prebuilt(root)
            for label, extra_args in (
                ("package", ["--manifest-path", str(ws_manifest), "--package", "inherited-app"]),
                ("positional", [str(ws / "inherited-app")]),
            ):
                with self.subTest(label=label):
                    out = root / f"out-{label}"
                    proc, _ = run_ios_app(
                        root,
                        *extra_args,
                        "--binary",
                        str(binary),
                        "--no-sign",
                        "--out",
                        str(out),
                        metadata_map=mmap,
                    )
                    self.assertEqual(proc.returncode, 0, proc.stderr)
                    plist = read_plist(out / "inherited-app.app")
                    self.assertEqual(plist["CFBundleShortVersionString"], "7.8.9")

    def test_workspace_single_default_member_and_root_package(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rune-ios-app-") as tmp:
            root = Path(tmp)
            binary = make_prebuilt(root)

            ws = root / "ws-default"
            ws_manifest = ws / "Cargo.toml"
            write_text(
                ws_manifest,
                '[workspace]\nresolver = "2"\nmembers = ["a", "b"]\ndefault-members = ["b"]\n',
            )
            ma = write_crate(ws / "a", "a", "1.0.0", standalone=False)
            mb = write_crate(ws / "b", "b", "4.5.6", standalone=False)
            pa, pb = pkg_entry("a", "1.0.0", ma), pkg_entry("b", "4.5.6", mb)
            meta = make_metadata([pa, pb], ws / "target", default_members=[str(pb["id"])])
            out1 = root / "out1"
            proc1, _ = run_ios_app(
                root, "--manifest-path", str(ws_manifest), "--binary", str(binary), "--no-sign", "--out", str(out1),
                metadata_map={ws_manifest: meta},
            )
            self.assertEqual(proc1.returncode, 0, proc1.stderr)
            self.assertEqual(read_plist(out1 / "b.app")["CFBundleShortVersionString"], "4.5.6")

            rws = root / "ws-root"
            rws_manifest = rws / "Cargo.toml"
            write_text(
                rws_manifest,
                '[package]\nname = "root-app"\nversion = "2.0.0"\nedition = "2021"\n\n'
                '[workspace]\nresolver = "2"\nmembers = ["sub"]\n',
            )
            write_text(rws / "src" / "main.rs", "fn main() {}\n")
            ms = write_crate(rws / "sub", "sub", "3.0.0", standalone=False)
            rmeta = make_metadata(
                [pkg_entry("root-app", "2.0.0", rws_manifest), pkg_entry("sub", "3.0.0", ms)],
                rws / "target",
            )
            out2 = root / "out2"
            proc2, _ = run_ios_app(
                root, "--manifest-path", str(rws_manifest), "--binary", str(binary), "--no-sign", "--out", str(out2),
                metadata_map={rws_manifest: rmeta},
            )
            self.assertEqual(proc2.returncode, 0, proc2.stderr)
            self.assertEqual(read_plist(out2 / "root-app.app")["CFBundleShortVersionString"], "2.0.0")

    def test_explicit_version_override_and_empty_version_fallback(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rune-ios-app-") as tmp:
            root = Path(tmp)
            crate = root / "my-app"
            manifest = write_crate(crate, "my-app", "2.3.4")
            meta = make_metadata([pkg_entry("my-app", "2.3.4", manifest)], crate / "target")
            binary = make_prebuilt(root)
            cases = [
                ("override", ["--version", "3.4.5"], "3.4.5"),
                ("empty", ["--version", ""], "2.3.4"),
                ("override-then-empty", ["--version", "3.4.5", "--version", ""], "2.3.4"),
            ]
            for label, vargs, expected in cases:
                with self.subTest(label=label):
                    out = root / f"out-{label}"
                    proc, _ = run_ios_app(
                        root,
                        "--package",
                        "my-app",
                        "--manifest-path",
                        str(manifest),
                        *vargs,
                        "--binary",
                        str(binary),
                        "--no-sign",
                        "--out",
                        str(out),
                        metadata_map={manifest: meta},
                    )
                    self.assertEqual(proc.returncode, 0, proc.stderr)
                    self.assertEqual(read_plist(out / "my-app.app")["CFBundleShortVersionString"], expected)

    def test_missing_package_and_manifest_and_ambiguous_workspace_fail(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rune-ios-app-") as tmp:
            root = Path(tmp)
            ws = root / "ws"
            ws_manifest = ws / "Cargo.toml"
            write_text(ws_manifest, '[workspace]\nresolver = "2"\nmembers = ["a", "b"]\n')
            ma = write_crate(ws / "a", "a", "1.0.0", standalone=False)
            mb = write_crate(ws / "b", "b", "2.0.0", standalone=False)
            meta = make_metadata([pkg_entry("a", "1.0.0", ma), pkg_entry("b", "2.0.0", mb)], ws / "target")
            binary = make_prebuilt(root)
            out = root / "out"

            p_missing, _ = run_ios_app(
                root, "--manifest-path", str(ws_manifest), "--package", "missing",
                "--binary", str(binary), "--no-sign", "--out", str(out),
                metadata_map={ws_manifest: meta},
            )
            self.assertEqual(p_missing.returncode, 1)
            self.assertIn("package 'missing' not found", p_missing.stderr)
            self.assertFalse(out.exists())

            p_ambig, _ = run_ios_app(
                root, "--manifest-path", str(ws_manifest),
                "--binary", str(binary), "--no-sign", "--out", str(out),
                metadata_map={ws_manifest: meta},
            )
            self.assertEqual(p_ambig.returncode, 1)
            self.assertIn("--package is required", p_ambig.stderr)
            self.assertFalse(out.exists())

            p_nomani, _ = run_ios_app(
                root, "--manifest-path", str(root / "nope" / "Cargo.toml"),
                "--binary", str(binary), "--no-sign", "--out", str(out),
            )
            self.assertEqual(p_nomani.returncode, 1)
            self.assertIn("manifest not found", p_nomani.stderr)

    def test_default_ios_hello_and_prebuilt_zero_cargo_shortcut(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rune-ios-app-") as tmp:
            root = Path(tmp)
            repo, script, mmap = copy_temp_repo(root)
            binary = make_prebuilt(root)

            for label, extra_args in (
                ("implicit", []),
                ("explicit-root-manifest", ["--manifest-path", str(repo / "Cargo.toml")]),
            ):
                with self.subTest(label=label):
                    out = root / f"out-{label}"
                    proc, calls = run_ios_app(
                        root, *extra_args, "--binary", str(binary), "--no-sign", "--out", str(out),
                        script=script, metadata_map=mmap,
                    )
                    self.assertEqual(proc.returncode, 0, proc.stderr)
                    self.assertEqual([c[0] for c in calls], ["metadata"])
                    plist = read_plist(out / "ios-hello.app")
                    self.assertEqual(plist["CFBundleShortVersionString"], "0.0.1")
                    self.assertEqual(plist["CFBundleIdentifier"], "dev.rune.ios-hello")

            # Prebuilt zero-cargo shortcut with --version (and default TARGET_DIR via CARGO_TARGET_DIR)
            custom_target = root / "custom-target"
            proc_ver, calls_ver = run_ios_app(
                root, "--binary", str(binary), "--version", "5.6.7", "--no-sign",
                script=script, extra_env={"CARGO": "/nonexistent/cargo", "CARGO_TARGET_DIR": str(custom_target)},
            )
            self.assertEqual(proc_ver.returncode, 0, proc_ver.stderr)
            self.assertEqual(calls_ver, [])
            app_dir = custom_target / "ios" / "ios-hello" / "aarch64-apple-ios-sim" / "debug" / "ios-hello.app"
            plist_ver = read_plist(app_dir)
            self.assertEqual(plist_ver["CFBundleShortVersionString"], "5.6.7")
            self.assertEqual(plist_ver["CFBundleIdentifier"], "dev.rune.ios-hello")

            # Prebuilt zero-cargo shortcut with --info-plist
            plist_file = root / "Custom.plist"
            write_text(plist_file, CUSTOM_INFO_PLIST)
            out_plist = root / "out-plist"
            proc_pl, calls_pl = run_ios_app(
                root, "--binary", str(binary), "--info-plist", str(plist_file), "--no-sign", "--out", str(out_plist),
                script=script, extra_env={"CARGO": "/nonexistent/cargo"},
            )
            self.assertEqual(proc_pl.returncode, 0, proc_pl.stderr)
            self.assertEqual(calls_pl, [])
            self.assertEqual(read_plist(out_plist / "ios-hello.app")["CFBundleIdentifier"], "com.example.custom")

    def test_empty_flags_and_missing_cargo_and_early_validation(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rune-ios-app-") as tmp:
            root = Path(tmp)
            crate = root / "my-app"
            manifest = write_crate(crate, "my-app", "2.3.4")

            for argv, expected in (
                (["--package", ""], "--package must not be empty"),
                (["-p", ""], "--package must not be empty"),
                (["--manifest-path", ""], "--manifest-path must not be empty"),
                (["--target", "bogus"], "unsupported --target value"),
                (["--target", "device", "--install"], "--install is only supported for simulator targets"),
            ):
                with self.subTest(argv=argv):
                    proc, calls = run_ios_app(root, *argv, extra_env={"CARGO": "/nonexistent/cargo"})
                    self.assertEqual(proc.returncode, 1)
                    self.assertIn(expected, proc.stderr)
                    self.assertEqual(calls, [])

            proc_linux, calls_linux = run_ios_app(
                root, "--manifest-path", str(manifest), uname_s="Linux", extra_env={"CARGO": "/nonexistent/cargo"}
            )
            self.assertEqual(proc_linux.returncode, 1)
            self.assertIn("macOS with Xcode is required", proc_linux.stderr)
            self.assertEqual(calls_linux, [])

            proc_nocargo, _ = run_ios_app(
                root, "--package", "my-app", "--manifest-path", str(manifest),
                extra_env={"CARGO": "/nonexistent/cargo"},
            )
            self.assertEqual(proc_nocargo.returncode, 1)
            self.assertIn("ios-app: cargo not found: /nonexistent/cargo", proc_nocargo.stderr)
            self.assertNotIn("Traceback", proc_nocargo.stderr)

    def test_empty_cargo_target_dir_and_external_build_and_spaces(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rune-ios-app-") as tmp:
            root = Path(tmp)
            crate = root / "my spaced app"
            manifest = write_crate(crate, "spaced-app", "1.9.0")
            crate_target = crate / "target"
            meta = make_metadata([pkg_entry("spaced-app", "1.9.0", manifest)], crate_target)

            # Empty CARGO_TARGET_DIR is ignored; stubbed cargo build writes into crate_target
            proc, calls = run_ios_app(
                root, "--manifest-path", str(manifest), "--no-sign",
                metadata_map={manifest: meta},
                default_build_target_dir=crate_target,
                extra_env={"CARGO_TARGET_DIR": ""},
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual([c[0] for c in calls], ["metadata", "build"])
            app_dir = crate_target / "ios" / "spaced-app" / "aarch64-apple-ios-sim" / "debug" / "spaced-app.app"
            self.assertEqual(read_plist(app_dir)["CFBundleShortVersionString"], "1.9.0")

            # Explicit CARGO_TARGET_DIR overrides metadata target_directory
            override_target = root / "override target"
            proc2, calls2 = run_ios_app(
                root, "--manifest-path", str(manifest), "--no-sign", "--release",
                metadata_map={manifest: meta},
                default_build_target_dir=crate_target,
                extra_env={"CARGO_TARGET_DIR": str(override_target)},
            )
            self.assertEqual(proc2.returncode, 0, proc2.stderr)
            self.assertEqual([c[0] for c in calls2], ["metadata", "build"])
            app_dir2 = override_target / "ios" / "spaced-app" / "aarch64-apple-ios-sim" / "release" / "spaced-app.app"
            self.assertEqual(read_plist(app_dir2)["CFBundleShortVersionString"], "1.9.0")


    def test_rejects_crlf_in_positional_and_manifest_paths(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rune-ios-app-") as tmp:
            root = Path(tmp)
            sibling = root / "app"
            sibling_manifest = write_crate(sibling, "app", "1.0.0")
            binary = make_prebuilt(root)
            out = root / "out"

            newline_dir = root / "app\n"
            created_newline_dir = False
            try:
                write_crate(newline_dir, "evil", "9.9.9")
                created_newline_dir = True
            except OSError:
                pass

            cases: list[tuple[str, list[str], Path]] = [
                ("pos-cr", ["app\r"], root),
                ("manifest-lf", ["--manifest-path", f"{sibling_manifest}\n"], root),
                ("manifest-cr", ["--manifest-path", f"{sibling_manifest}\r"], root),
            ]
            if created_newline_dir:
                cases.extend([
                    ("pos-abs-lf", [str(newline_dir)], root),
                    ("pos-rel-lf", ["app\n"], root),
                    ("pos-dot-in-lf-cwd", ["."], newline_dir),
                ])

            for label, extra_args, cwd in cases:
                with self.subTest(label=label):
                    proc, calls = run_ios_app(
                        root,
                        *extra_args,
                        "--binary",
                        str(binary),
                        "--no-sign",
                        "--out",
                        str(out),
                        cwd=cwd,
                        extra_env={"CARGO": "/nonexistent/cargo"},
                    )
                    self.assertEqual(proc.returncode, 1, proc.stderr)
                    self.assertIn("CR or LF", proc.stderr)
                    self.assertEqual(calls, [])
                    self.assertFalse(out.exists())

            if not created_newline_dir:
                self.skipTest("filesystem does not allow newline characters in directory names")

    def test_implicit_root_selection_priority(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rune-ios-app-") as tmp:
            root = Path(tmp)
            binary = make_prebuilt(root)

            def install_script(repo_dir: Path) -> Path:
                script = repo_dir / "scripts" / "ios-app"
                script.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(IOS_APP, script)
                script.chmod(script.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
                return script

            # 1. Single-package root manifest (no ios-hello) selects that package.
            r1 = root / "single-root"
            s1 = install_script(r1)
            m1 = write_crate(r1, "solo-app", "3.2.1")
            meta1 = make_metadata([pkg_entry("solo-app", "3.2.1", m1)], r1 / "target")
            out1 = root / "out1"
            p1, _ = run_ios_app(
                root, "--binary", str(binary), "--no-sign", "--out", str(out1),
                script=s1, metadata_map={m1: meta1},
            )
            self.assertEqual(p1.returncode, 0, p1.stderr)
            pl1 = read_plist(out1 / "solo-app.app")
            self.assertEqual(pl1["CFBundleShortVersionString"], "3.2.1")
            self.assertEqual(pl1["CFBundleIdentifier"], "dev.rune.solo-app")

            # 2. Single workspace_default_members entry wins over ios-hello fallback.
            r2 = root / "single-default"
            s2 = install_script(r2)
            m2 = r2 / "Cargo.toml"
            write_text(
                m2,
                '[workspace]\nresolver = "2"\n'
                'members = ["examples/ios-hello", "examples/primary"]\n'
                'default-members = ["examples/primary"]\n',
            )
            mh2 = write_crate(r2 / "examples" / "ios-hello", "ios-hello", "0.0.1", standalone=False)
            mp2 = write_crate(r2 / "examples" / "primary", "primary", "4.4.4", standalone=False)
            ph2, pp2 = pkg_entry("ios-hello", "0.0.1", mh2), pkg_entry("primary", "4.4.4", mp2)
            meta2 = make_metadata([ph2, pp2], r2 / "target", default_members=[str(pp2["id"])])
            out2 = root / "out2"
            p2, _ = run_ios_app(
                root, "--binary", str(binary), "--no-sign", "--out", str(out2),
                script=s2, metadata_map={m2: meta2},
            )
            self.assertEqual(p2.returncode, 0, p2.stderr)
            pl2 = read_plist(out2 / "primary.app")
            self.assertEqual(pl2["CFBundleShortVersionString"], "4.4.4")
            self.assertEqual(pl2["CFBundleIdentifier"], "dev.rune.primary")

            # 3. Multiple default-members excluding ios-hello still falls back to ios-hello.
            r3 = root / "multi-default"
            s3 = install_script(r3)
            m3 = r3 / "Cargo.toml"
            write_text(
                m3,
                '[workspace]\nresolver = "2"\n'
                'members = ["examples/a", "examples/b", "examples/ios-hello"]\n'
                'default-members = ["examples/a", "examples/b"]\n',
            )
            ma3 = write_crate(r3 / "examples" / "a", "a", "1.0.0", standalone=False)
            mb3 = write_crate(r3 / "examples" / "b", "b", "2.0.0", standalone=False)
            mh3 = write_crate(r3 / "examples" / "ios-hello", "ios-hello", "0.0.1", standalone=False)
            pa3 = pkg_entry("a", "1.0.0", ma3)
            pb3 = pkg_entry("b", "2.0.0", mb3)
            ph3 = pkg_entry("ios-hello", "0.0.1", mh3)
            meta3 = make_metadata([pa3, pb3, ph3], r3 / "target", default_members=[str(pa3["id"]), str(pb3["id"])])
            out3 = root / "out3"
            p3, _ = run_ios_app(
                root, "--binary", str(binary), "--no-sign", "--out", str(out3),
                script=s3, metadata_map={m3: meta3},
            )
            self.assertEqual(p3.returncode, 0, p3.stderr)
            pl3 = read_plist(out3 / "ios-hello.app")
            self.assertEqual(pl3["CFBundleShortVersionString"], "0.0.1")
            self.assertEqual(pl3["CFBundleIdentifier"], "dev.rune.ios-hello")


if __name__ == "__main__":
    unittest.main()
