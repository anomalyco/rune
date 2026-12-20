"""Regressions for Cargo package version resolution in scripts/ios-app."""
import os
import plistlib
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.dont_write_bytecode = True

REPO_ROOT = Path(__file__).resolve().parent.parent
IOS_APP = REPO_ROOT / "scripts" / "ios-app"


def find_bash():
    if os.name == "nt":
        for candidate in (
            r"C:\Program Files\Git\bin\bash.exe",
            r"C:\Program Files\Git\usr\bin\bash.exe",
        ):
            if os.path.isfile(candidate):
                return candidate
    return shutil.which("bash")


def write_executable(path, content):
    path.write_text(content, encoding="utf-8", newline="\n")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def make_stub_bin(root, *, include_python=True, cargo_stub=None):
    stub_dir = root / "stub-bin"
    stub_dir.mkdir(parents=True, exist_ok=True)
    write_executable(stub_dir / "uname", "#!/bin/sh\necho Darwin\n")
    if cargo_stub is not None:
        write_executable(stub_dir / "cargo", cargo_stub)
    if not include_python:
        for tool in ("awk", "basename", "cat", "chmod", "cp", "dirname", "mkdir", "rm", "sed", "tr"):
            found = shutil.which(tool)
            if found:
                link = stub_dir / tool
                if not link.exists():
                    os.symlink(found, link)
    return stub_dir


def run_ios_app(args, *, tmp_root, env_overrides=None, include_python=True, cargo_stub=None):
    bash = find_bash()
    if bash is None:
        raise unittest.SkipTest("bash not available on this host")
    stub_dir = make_stub_bin(
        tmp_root,
        include_python=include_python,
        cargo_stub=cargo_stub,
    )
    env = os.environ.copy()
    if include_python:
        env["PATH"] = f"{stub_dir}{os.pathsep}{env.get('PATH', '')}"
    else:
        env["PATH"] = str(stub_dir)
    if cargo_stub is not None:
        env["CARGO"] = str(stub_dir / "cargo")
    elif not include_python:
        env["CARGO"] = str(tmp_root / "no-such-cargo")
    if env_overrides:
        env.update(env_overrides)
    return subprocess.run(
        [bash, str(IOS_APP), *args],
        cwd=str(REPO_ROOT),
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=False,
    )


def read_short_version(app_dir):
    with open(app_dir / "Info.plist", "rb") as fh:
        data = plistlib.load(fh)
    return data["CFBundleShortVersionString"]


class IosAppVersionTests(unittest.TestCase):
    def setUp(self):
        if os.name == "nt":
            self.skipTest("Unix executable stubs required")

    def _make_dummy_bin(self, root):
        binary = root / "my-app-binary"
        write_executable(binary, "#!/bin/sh\nexit 0\n")
        return binary

    def test_package_and_manifest_path_standalone_with_cargo_metadata(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            crate = root / "my-app"
            (crate / "src").mkdir(parents=True)
            (crate / "Cargo.toml").write_text(
                '[package]\nname = "my-app"\nversion = "2.3.4"\nedition = "2021"\n',
                encoding="utf-8",
            )
            (crate / "src" / "main.rs").write_text("fn main() {}\n", encoding="utf-8")
            binary = self._make_dummy_bin(root)
            out = root / "out"

            proc = run_ios_app(
                [
                    "--package", "my-app",
                    "--manifest-path", str(crate / "Cargo.toml"),
                    "--binary", str(binary),
                    "--no-sign",
                    "--out", str(out),
                ],
                tmp_root=root,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(read_short_version(out / "my-app.app"), "2.3.4")

    def test_package_and_manifest_path_without_sources_falls_back_to_awk_reader(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            crate = root / "my-app"
            crate.mkdir()
            (crate / "Cargo.toml").write_text(
                '[package]\nname = "my-app"\nversion = "2.3.4"\nedition = "2021"\n',
                encoding="utf-8",
            )
            binary = self._make_dummy_bin(root)
            out = root / "out"

            proc = run_ios_app(
                [
                    "--package", "my-app",
                    "--manifest-path", str(crate / "Cargo.toml"),
                    "--binary", str(binary),
                    "--no-sign",
                    "--out", str(out),
                ],
                tmp_root=root,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(read_short_version(out / "my-app.app"), "2.3.4")

    def test_workspace_member_explicit_and_inherited_versions(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            ws = root / "my workspace"
            app_explicit = ws / "apps" / "explicit-app"
            app_dotted = ws / "apps" / "dotted-app"
            app_inline = ws / "apps" / "inline-app"
            for d in (app_explicit, app_dotted, app_inline):
                (d / "src").mkdir(parents=True)
                (d / "src" / "main.rs").write_text("fn main() {}\n", encoding="utf-8")

            (ws / "Cargo.toml").write_text(
                '[workspace]\nresolver = "2"\nmembers = [\n  "apps/*",\n]\n\n'
                '[workspace.package]\nversion = "5.6.7"\n',
                encoding="utf-8",
            )
            (app_explicit / "Cargo.toml").write_text(
                '[package]\nname = "explicit-app"\nversion = "1.2.3-rc.1"\nedition = "2021"\n',
                encoding="utf-8",
            )
            (app_dotted / "Cargo.toml").write_text(
                '[package]\nname = "dotted-app"\nversion.workspace = true\nedition = "2021"\n',
                encoding="utf-8",
            )
            (app_inline / "Cargo.toml").write_text(
                '[package]\nname = "inline-app"\nversion = { workspace = true }\nedition = "2021"\n',
                encoding="utf-8",
            )

            binary = self._make_dummy_bin(root)
            cases = [
                ("explicit-app", ["--package", "explicit-app", "--manifest-path", str(ws / "Cargo.toml")], "1.2.3-rc.1"),
                ("dotted-app", ["--package", "dotted-app", "--manifest-path", str(ws / "Cargo.toml")], "5.6.7"),
                ("inline-app", ["--package", "inline-app", "--manifest-path", str(ws / "Cargo.toml")], "5.6.7"),
                ("dotted-app", [str(app_dotted)], "5.6.7"),
                ("inline-app", [str(app_inline)], "5.6.7"),
            ]
            for idx, (pkg, sel_args, expected) in enumerate(cases):
                with self.subTest(case=idx, pkg=pkg):
                    out = root / f"out-{idx}"
                    proc = run_ios_app(
                        [*sel_args, "--binary", str(binary), "--no-sign", "--out", str(out)],
                        tmp_root=root,
                    )
                    self.assertEqual(proc.returncode, 0, proc.stderr)
                    self.assertEqual(read_short_version(out / f"{pkg}.app"), expected)

    def test_custom_manifest_ios_hello_does_not_leak_repo_example_version(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            crate = root / "custom-ios-hello"
            (crate / "src").mkdir(parents=True)
            (crate / "Cargo.toml").write_text(
                '[package]\nname = "ios-hello"\nversion = "9.8.7"\nedition = "2021"\n',
                encoding="utf-8",
            )
            (crate / "src" / "main.rs").write_text("fn main() {}\n", encoding="utf-8")
            binary = self._make_dummy_bin(root)
            out = root / "out"

            proc = run_ios_app(
                [
                    "--package", "ios-hello",
                    "--manifest-path", str(crate / "Cargo.toml"),
                    "--binary", str(binary),
                    "--no-sign",
                    "--out", str(out),
                ],
                tmp_root=root,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(read_short_version(out / "ios-hello.app"), "9.8.7")

    def test_repo_defaults_and_workspace_member_without_manifest_path(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            binary = self._make_dummy_bin(root)

            out_default = root / "out-default"
            proc = run_ios_app(
                ["--binary", str(binary), "--no-sign", "--out", str(out_default)],
                tmp_root=root,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(read_short_version(out_default / "ios-hello.app"), "0.0.1")

            out_hello = root / "out-hello"
            proc = run_ios_app(
                ["--package", "hello", "--binary", str(binary), "--no-sign", "--out", str(out_hello)],
                tmp_root=root,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(read_short_version(out_hello / "hello.app"), "0.0.1")

    def test_explicit_version_and_custom_plist_skip_cargo(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            crate = root / "my-app"
            crate.mkdir()
            (crate / "Cargo.toml").write_text(
                '[package]\nname = "my-app"\nversion = "2.3.4"\nedition = "2021"\n',
                encoding="utf-8",
            )
            binary = self._make_dummy_bin(root)
            marker = root / "cargo-called"
            guard_cargo = f'#!/usr/bin/env bash\ntouch "{marker}"\nexit 99\n'

            out_ver = root / "out-ver"
            proc = run_ios_app(
                [
                    "--package", "my-app",
                    "--manifest-path", str(crate / "Cargo.toml"),
                    "--version", "3.4.5",
                    "--binary", str(binary),
                    "--no-sign",
                    "--out", str(out_ver),
                ],
                tmp_root=root,
                cargo_stub=guard_cargo,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(read_short_version(out_ver / "my-app.app"), "3.4.5")
            self.assertFalse(marker.exists(), "--version should not invoke cargo")

            custom_plist = root / "CustomInfo.plist"
            custom_plist.write_text(
                '<?xml version="1.0" encoding="UTF-8"?>\n'
                '<plist version="1.0"><dict>'
                '<key>CFBundleIdentifier</key><string>com.example.custom</string>'
                '<key>CFBundleShortVersionString</key><string>8.8.8</string>'
                '</dict></plist>\n',
                encoding="utf-8",
            )
            out_plist = root / "out-plist"
            proc = run_ios_app(
                [
                    "--package", "my-app",
                    "--manifest-path", str(crate / "Cargo.toml"),
                    "--info-plist", str(custom_plist),
                    "--binary", str(binary),
                    "--no-sign",
                    "--out", str(out_plist),
                ],
                tmp_root=root,
                cargo_stub=guard_cargo,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(read_short_version(out_plist / "my-app.app"), "8.8.8")
            self.assertFalse(marker.exists(), "--info-plist should not invoke cargo")

    def test_mismatched_package_and_missing_manifest_fall_back_to_0_1_0(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            crate = root / "my-app"
            (crate / "src").mkdir(parents=True)
            (crate / "Cargo.toml").write_text(
                '[package]\nname = "my-app"\nversion = "2.3.4"\nedition = "2021"\n',
                encoding="utf-8",
            )
            (crate / "src" / "main.rs").write_text("fn main() {}\n", encoding="utf-8")
            binary = self._make_dummy_bin(root)

            out_mismatch = root / "out-mismatch"
            proc = run_ios_app(
                [
                    "--package", "other-app",
                    "--manifest-path", str(crate / "Cargo.toml"),
                    "--binary", str(binary),
                    "--no-sign",
                    "--out", str(out_mismatch),
                ],
                tmp_root=root,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(read_short_version(out_mismatch / "other-app.app"), "0.1.0")

            out_missing = root / "out-missing"
            proc = run_ios_app(
                [
                    "--package", "my-app",
                    "--manifest-path", str(root / "does-not-exist" / "Cargo.toml"),
                    "--binary", str(binary),
                    "--no-sign",
                    "--out", str(out_missing),
                ],
                tmp_root=root,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(read_short_version(out_missing / "my-app.app"), "0.1.0")

    def test_awk_only_fallback_ignores_non_package_sections(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            crate = root / "my-app"
            crate.mkdir()
            (crate / "Cargo.toml").write_text(
                '[[bin]]\nname = "wrong-bin"\n\n'
                '[dependencies]\nversion = "9.9.9"\n\n'
                '[package]\nname = "my-app"\nversion = "2.3.4"\nedition = "2021"\n',
                encoding="utf-8",
            )
            binary = self._make_dummy_bin(root)

            out_pkg = root / "out-pkg"
            proc = run_ios_app(
                [
                    "--package", "my-app",
                    "--manifest-path", str(crate / "Cargo.toml"),
                    "--binary", str(binary),
                    "--no-sign",
                    "--out", str(out_pkg),
                ],
                tmp_root=root,
                include_python=False,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(read_short_version(out_pkg / "my-app.app"), "2.3.4")

            out_dir = root / "out-dir"
            proc = run_ios_app(
                [str(crate), "--binary", str(binary), "--no-sign", "--out", str(out_dir)],
                tmp_root=root,
                include_python=False,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(read_short_version(out_dir / "my-app.app"), "2.3.4")


if __name__ == "__main__":
    unittest.main()
