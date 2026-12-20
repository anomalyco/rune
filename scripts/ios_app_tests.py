#!/usr/bin/env python3
"""Regression tests for scripts/ios-app bundle identifier resolution with mocked macOS tools."""
import json
import os
from pathlib import Path
import plistlib
import stat
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True

REPO_ROOT = Path(__file__).resolve().parent.parent
IOS_APP = REPO_ROOT / "scripts" / "ios-app"


def write_executable(path: Path, content: str) -> None:
    path.write_text(content, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


class IosAppInstallTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.fake_bin = self.root / "bin"
        self.fake_bin.mkdir()
        self.log_path = self.root / "xcrun.log"
        self.prebuilt = self.root / "ios-hello"
        self.prebuilt.write_bytes(b"fake-macho")

        write_executable(
            self.fake_bin / "uname",
            "#!/usr/bin/env bash\n"
            'if [ "${1:-}" = "-s" ]; then echo Darwin; else command -p uname "$@"; fi\n',
        )
        write_executable(
            self.fake_bin / "codesign",
            "#!/usr/bin/env bash\nexit 0\n",
        )
        write_executable(
            self.fake_bin / "xcrun",
            f"#!{sys.executable}\n"
            "import json, os, sys\n"
            "with open(os.environ['IOS_APP_TEST_LOG'], 'a', encoding='utf-8') as f:\n"
            "    f.write(json.dumps(sys.argv[1:]) + '\\n')\n",
        )
        write_executable(
            self.fake_bin / "plutil",
            f"#!{sys.executable}\n"
            "import plistlib, sys\n"
            "args = sys.argv[1:]\n"
            "if len(args) == 2 and args[0] == '-lint':\n"
            "    with open(args[1], 'rb') as f:\n"
            "        plistlib.load(f)\n"
            "    sys.exit(0)\n"
            "if len(args) == 6 and args[0] == '-extract' and args[2] == 'raw' and args[3] == '-o' and args[4] == '-':\n"
            "    key = args[1]\n"
            "    with open(args[5], 'rb') as f:\n"
            "        data = plistlib.load(f)\n"
            "    if not isinstance(data, dict) or key not in data:\n"
            "        sys.stderr.write(f'Could not extract value, error: No value at that key path: {key}\\n')\n"
            "        sys.exit(1)\n"
            "    val = data[key]\n"
            "    if isinstance(val, bool):\n"
            "        print('true' if val else 'false')\n"
            "    elif isinstance(val, (dict, list)):\n"
            "        print(len(val))\n"
            "    else:\n"
            "        print(val)\n"
            "    sys.exit(0)\n"
            "sys.stderr.write(f'unsupported mock plutil args: {args!r}\\n')\n"
            "sys.exit(2)\n",
        )

    def write_plist(self, name: str, payload: dict, fmt=plistlib.FMT_XML) -> Path:
        path = self.root / name
        with path.open("wb") as f:
            plistlib.dump(payload, f, fmt=fmt)
        return path

    def run_ios_app(self, *extra_args: str, out_name: str = "out") -> tuple[subprocess.CompletedProcess, list[list[str]], Path]:
        if self.log_path.exists():
            self.log_path.unlink()
        out_dir = self.root / out_name
        env = os.environ.copy()
        env["PATH"] = f"{self.fake_bin}:{env.get('PATH', '/usr/bin:/bin')}"
        env["IOS_APP_TEST_LOG"] = str(self.log_path)
        proc = subprocess.run(
            [
                "bash",
                str(IOS_APP),
                "--target",
                "sim",
                "--binary",
                str(self.prebuilt),
                "--out",
                str(out_dir),
                *extra_args,
            ],
            cwd=REPO_ROOT,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        calls = []
        if self.log_path.exists():
            for line in self.log_path.read_text(encoding="utf-8").splitlines():
                if line.strip():
                    calls.append(json.loads(line))
        return proc, calls, out_dir

    def test_custom_info_plist_uses_plist_bundle_id_on_install(self):
        plist = self.write_plist(
            "custom.plist",
            {"CFBundleIdentifier": "com.example.custom", "CFBundleExecutable": "ios-hello"},
        )
        proc, calls, out_dir = self.run_ios_app("--info-plist", str(plist), "--install")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(
            calls,
            [
                ["simctl", "install", "booted", str(out_dir / "ios-hello.app")],
                ["simctl", "launch", "booted", "com.example.custom"],
            ],
        )

    def test_custom_info_plist_overrides_explicit_bundle_id_flag_on_install(self):
        plist = self.write_plist(
            "custom-override.plist",
            {"CFBundleIdentifier": "com.example.from-plist", "CFBundleExecutable": "ios-hello"},
        )
        proc, calls, out_dir = self.run_ios_app(
            "--bundle-id",
            "com.example.from-flag",
            "--info-plist",
            str(plist),
            "--install",
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(
            calls,
            [
                ["simctl", "install", "booted", str(out_dir / "ios-hello.app")],
                ["simctl", "launch", "booted", "com.example.from-plist"],
            ],
        )

    def test_custom_binary_info_plist_uses_plist_bundle_id_on_install(self):
        plist = self.write_plist(
            "custom-binary.plist",
            {"CFBundleIdentifier": "com.example.binary", "CFBundleExecutable": "ios-hello"},
            fmt=plistlib.FMT_BINARY,
        )
        proc, calls, out_dir = self.run_ios_app("--info-plist", str(plist), "--install")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(
            calls,
            [
                ["simctl", "install", "booted", str(out_dir / "ios-hello.app")],
                ["simctl", "launch", "booted", "com.example.binary"],
            ],
        )

    def test_custom_info_plist_matching_explicit_bundle_id(self):
        plist = self.write_plist(
            "custom-matching.plist",
            {"CFBundleIdentifier": "com.example.same", "CFBundleExecutable": "ios-hello"},
        )
        proc, calls, out_dir = self.run_ios_app(
            "--bundle-id",
            "com.example.same",
            "--info-plist",
            str(plist),
            "--install",
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(
            calls,
            [
                ["simctl", "install", "booted", str(out_dir / "ios-hello.app")],
                ["simctl", "launch", "booted", "com.example.same"],
            ],
        )

    def test_generated_info_plist_keeps_default_bundle_id(self):
        proc, calls, out_dir = self.run_ios_app("--install")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(
            calls,
            [
                ["simctl", "install", "booted", str(out_dir / "ios-hello.app")],
                ["simctl", "launch", "booted", "dev.rune.ios-hello"],
            ],
        )

    def test_generated_info_plist_keeps_explicit_bundle_id(self):
        proc, calls, out_dir = self.run_ios_app("--bundle-id", "com.example.explicit", "--install")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(
            calls,
            [
                ["simctl", "install", "booted", str(out_dir / "ios-hello.app")],
                ["simctl", "launch", "booted", "com.example.explicit"],
            ],
        )

    def test_custom_info_plist_missing_bundle_id_fails_before_install(self):
        plist = self.write_plist("missing-id.plist", {"CFBundleExecutable": "ios-hello"})
        proc, calls, _ = self.run_ios_app("--info-plist", str(plist), "--install")
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("CFBundleIdentifier", proc.stderr)
        self.assertEqual(calls, [])

    def test_custom_info_plist_empty_bundle_id_fails_before_install(self):
        for name, value in [("empty-id.plist", ""), ("blank-id.plist", "   ")]:
            with self.subTest(value=value):
                plist = self.write_plist(name, {"CFBundleIdentifier": value, "CFBundleExecutable": "ios-hello"})
                proc, calls, _ = self.run_ios_app("--info-plist", str(plist), "--install")
                self.assertNotEqual(proc.returncode, 0)
                self.assertIn("CFBundleIdentifier", proc.stderr)
                self.assertEqual(calls, [])

    def test_custom_info_plist_missing_bundle_id_still_bundles_without_install(self):
        plist = self.write_plist("no-install.plist", {"CFBundleExecutable": "ios-hello"})
        proc, calls, out_dir = self.run_ios_app("--info-plist", str(plist))
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertTrue((out_dir / "ios-hello.app" / "Info.plist").is_file())
        self.assertEqual(calls, [])


if __name__ == "__main__":
    unittest.main()
