#!/usr/bin/env python3
"""Isolated tests for scripts/android-run.sh target-directory resolution."""

from __future__ import annotations

import os
from pathlib import Path
import platform
import shutil
import stat
import subprocess
import tempfile
import unittest

REPO_ROOT = Path(__file__).resolve().parent.parent
ANDROID_RUN_SCRIPT = REPO_ROOT / "scripts" / "android-run.sh"


def write_executable(path: Path, body: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(body, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


@unittest.skipUnless(
    platform.system() in ("Linux", "Darwin"),
    "scripts/android-run.sh supports Linux and macOS hosts only",
)
class AndroidRunTargetDirTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.root = self.tmp / "repo"
        self.sdk = self.tmp / "android sdk"
        self.ndk = self.tmp / "android ndk"
        self.fake_bin = self.tmp / "fake bin"
        self.log_file = self.tmp / "tool.log"

        # Minimal workspace fixture mirroring the paths scripts/android-run.sh expects.
        script_dst = self.root / "scripts" / "android-run.sh"
        script_dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ANDROID_RUN_SCRIPT, script_dst)

        (self.root / "Cargo.toml").write_text("[workspace]\n", encoding="utf-8")
        example_dir = self.root / "examples" / "android-hello"
        example_dir.mkdir(parents=True, exist_ok=True)
        (example_dir / "Cargo.toml").write_text(
            '[package]\nname = "android-hello"\nversion = "0.1.0"\n',
            encoding="utf-8",
        )
        (example_dir / "AndroidManifest.xml").write_text(
            '<manifest package="dev.rune.hello"><application/></manifest>\n',
            encoding="utf-8",
        )
        kt_dir = self.root / "crates" / "rune" / "android" / "src" / "main" / "java" / "dev" / "rune"
        kt_dir.mkdir(parents=True, exist_ok=True)
        (kt_dir / "RuneActivity.kt").write_text("package dev.rune\n", encoding="utf-8")

        # Record the exact --so path passed to check_android_so.py and verify it exists.
        write_executable(
            self.root / "scripts" / "check_android_so.py",
            f"""#!/usr/bin/env python3
import pathlib, sys
args = sys.argv[1:]
so = args[args.index("--so") + 1]
if not pathlib.Path(so).is_file():
    sys.stderr.write(f"missing so: {{so}}\\n")
    sys.exit(1)
with open({str(self.log_file)!r}, "a", encoding="utf-8") as f:
    f.write(f"check_so={{so}}\\n")
""",
        )

        # Fake Android SDK & build-tools.
        platform_dir = self.sdk / "platforms" / "android-35"
        platform_dir.mkdir(parents=True, exist_ok=True)
        (platform_dir / "android.jar").write_bytes(b"PK\x05\x06" + b"\x00" * 18)

        build_tools = self.sdk / "build-tools" / "35.0.0"
        write_executable(
            build_tools / "aapt2",
            """#!/usr/bin/env bash
set -euo pipefail
out=""
while [ "$#" -gt 0 ]; do
  if [ "$1" = "-o" ]; then
    out="$2"
    shift 2
    continue
  fi
  shift
done
mkdir -p "$(dirname "$out")"
printf 'unaligned-apk' > "$out"
""",
        )
        write_executable(
            build_tools / "d8",
            """#!/usr/bin/env bash
set -euo pipefail
out=""
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--output" ]; then
    out="$2"
    shift 2
    continue
  fi
  shift
done
mkdir -p "$out"
printf 'dex' > "$out/classes.dex"
""",
        )
        write_executable(
            build_tools / "zipalign",
            """#!/usr/bin/env bash
set -euo pipefail
if [ "$#" -eq 0 ]; then
  echo "  -P <pagesize_in_KiB>  align uncompressed .so files"
  exit 2
fi
if [ "$1" = "-c" ]; then
  [ -f "${@: -1}" ]
  exit 0
fi
src="${@: -2:1}"
dst="${@: -1}"
cp "$src" "$dst"
""",
        )
        write_executable(
            build_tools / "apksigner",
            """#!/usr/bin/env bash
set -euo pipefail
out=""
src="${@: -1}"
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--out" ]; then
    out="$2"
    shift 2
    continue
  fi
  shift
done
cp "$src" "$out"
""",
        )

        # Fake Android NDK LLVM tools.
        prebuilt_host = "darwin-x86_64" if platform.system() == "Darwin" else "linux-x86_64"
        ndk_bin = self.ndk / "toolchains" / "llvm" / "prebuilt" / prebuilt_host / "bin"
        write_executable(ndk_bin / "x86_64-linux-android26-clang", "#!/usr/bin/env bash\nexit 0\n")
        write_executable(ndk_bin / "llvm-ar", "#!/usr/bin/env bash\nexit 0\n")
        write_executable(ndk_bin / "llvm-nm", "#!/usr/bin/env bash\nexit 0\n")
        write_executable(ndk_bin / "llvm-readelf", "#!/usr/bin/env bash\nexit 0\n")
        write_executable(
            ndk_bin / "llvm-strip",
            """#!/usr/bin/env bash
set -euo pipefail
out=""
src=""
while [ "$#" -gt 0 ]; do
  if [ "$1" = "-o" ]; then
    out="$2"
    shift 2
    continue
  fi
  src="$1"
  shift
done
cp "$src" "$out"
""",
        )

        # Fake cargo that mirrors real Cargo target-dir resolution:
        # CARGO_TARGET_DIR > CARGO_BUILD_TARGET_DIR > <manifest-dir>/target.
        write_executable(
            self.fake_bin / "cargo",
            """#!/usr/bin/env bash
set -euo pipefail
manifest=""
target=""
profile="debug"
pkg=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --manifest-path) manifest="$2"; shift 2 ;;
    --target) target="$2"; shift 2 ;;
    --release) profile="release"; shift ;;
    -p) pkg="$2"; shift 2 ;;
    *) shift ;;
  esac
done
if [ -n "${CARGO_TARGET_DIR:-}" ]; then
  tdir="$CARGO_TARGET_DIR"
elif [ -n "${CARGO_BUILD_TARGET_DIR:-}" ]; then
  tdir="$CARGO_BUILD_TARGET_DIR"
else
  tdir="$(dirname "$manifest")/target"
fi
lib_stem="${pkg//-/_}"
so="$tdir/$target/$profile/lib${lib_stem}.so"
mkdir -p "$(dirname "$so")"
printf '\\x7fELFstub' > "$so"
""",
        )
        write_executable(
            self.fake_bin / "kotlinc",
            """#!/usr/bin/env bash
set -euo pipefail
out=""
while [ "$#" -gt 0 ]; do
  if [ "$1" = "-d" ]; then
    out="$2"
    shift 2
    continue
  fi
  shift
done
mkdir -p "$(dirname "$out")"
printf 'jar' > "$out"
""",
        )
        write_executable(
            self.fake_bin / "zip",
            """#!/usr/bin/env bash
set -euo pipefail
while [ "$#" -gt 0 ]; do
  case "$1" in
    -*) shift ;;
    *) break ;;
  esac
done
archive="$1"
shift
if [ ! -f "$archive" ]; then
  echo "zip stub: archive not found from $(pwd): $archive" >&2
  exit 1
fi
for entry in "$@"; do
  if [ ! -f "$entry" ]; then
    echo "zip stub: input not found from $(pwd): $entry" >&2
    exit 1
  fi
done
""",
        )
        write_executable(
            self.fake_bin / "keytool",
            """#!/usr/bin/env bash
set -euo pipefail
ks=""
while [ "$#" -gt 0 ]; do
  if [ "$1" = "-keystore" ]; then
    ks="$2"
    shift 2
    continue
  fi
  shift
done
mkdir -p "$(dirname "$ks")"
printf 'keystore' > "$ks"
""",
        )

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def run_script(
        self,
        args: list[str],
        *,
        extra_env: dict[str, str] | None = None,
        cwd: Path | None = None,
    ) -> subprocess.CompletedProcess[str]:
        env = {
            k: v
            for k, v in os.environ.items()
            if k not in ("CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO")
        }
        env["ANDROID_HOME"] = str(self.sdk)
        env["ANDROID_NDK_HOME"] = str(self.ndk)
        env["PATH"] = f"{self.fake_bin}:{env.get('PATH', '')}"
        if extra_env:
            env.update(extra_env)
        return subprocess.run(
            ["bash", str(self.root / "scripts" / "android-run.sh"), *args],
            cwd=str(cwd or self.root),
            env=env,
            text=True,
            capture_output=True,
            check=False,
        )

    def test_default_target_dir_uses_repo_target(self) -> None:
        proc = self.run_script(["--build-only", "--abi", "x86_64"])
        self.assertEqual(proc.returncode, 0, msg=proc.stderr + proc.stdout)

        expected_so = self.root / "target" / "x86_64-linux-android" / "debug" / "libandroid_hello.so"
        expected_apk = self.root / "target" / "android" / "android-hello" / "x86_64" / "android-hello-x86_64.apk"
        self.assertIn(f"check_so={expected_so}", self.log_file.read_text(encoding="utf-8"))
        self.assertTrue(expected_apk.is_file(), msg=f"missing APK: {expected_apk}")
        self.assertIn(f"Built APK: {expected_apk}", proc.stdout)

    def test_absolute_cargo_target_dir_with_spaces_and_trailing_slash(self) -> None:
        custom = self.tmp / "custom target dir"
        proc = self.run_script(
            ["--build-only", "--abi", "x86_64"],
            extra_env={"CARGO_TARGET_DIR": f"{custom}/"},
        )
        self.assertEqual(proc.returncode, 0, msg=proc.stderr + proc.stdout)

        expected_so = custom / "x86_64-linux-android" / "debug" / "libandroid_hello.so"
        expected_apk = custom / "android" / "android-hello" / "x86_64" / "android-hello-x86_64.apk"
        self.assertIn(f"check_so={expected_so}", self.log_file.read_text(encoding="utf-8"))
        self.assertTrue(expected_apk.is_file(), msg=f"missing APK: {expected_apk}")
        self.assertIn(f"Built APK: {expected_apk}", proc.stdout)
        self.assertFalse((self.root / "target").exists())

    def test_relative_cargo_target_dir_from_different_cwd(self) -> None:
        run_cwd = self.tmp / "caller dir"
        run_cwd.mkdir()
        for extra_flags in ([], ["--compress-native-libs"]):
            with self.subTest(extra_flags=extra_flags):
                if self.log_file.exists():
                    self.log_file.unlink()
                proc = self.run_script(
                    ["--build-only", "--abi", "x86_64", "--release", *extra_flags],
                    extra_env={"CARGO_TARGET_DIR": "rel target"},
                    cwd=run_cwd,
                )
                self.assertEqual(proc.returncode, 0, msg=proc.stderr + proc.stdout)

                resolved = run_cwd / "rel target"
                expected_so = resolved / "x86_64-linux-android" / "release" / "libandroid_hello.so"
                expected_apk = resolved / "android" / "android-hello" / "x86_64" / "android-hello-x86_64.apk"
                self.assertIn(f"check_so={expected_so}", self.log_file.read_text(encoding="utf-8"))
                self.assertTrue(expected_apk.is_file(), msg=f"missing APK: {expected_apk}")
                self.assertFalse((self.root / "target").exists())

    def test_cargo_build_target_dir_fallback_and_precedence(self) -> None:
        build_dir = self.tmp / "from build target dir"
        proc = self.run_script(
            ["--build-only", "--abi", "x86_64"],
            extra_env={"CARGO_BUILD_TARGET_DIR": str(build_dir)},
        )
        self.assertEqual(proc.returncode, 0, msg=proc.stderr + proc.stdout)
        expected_so = build_dir / "x86_64-linux-android" / "debug" / "libandroid_hello.so"
        expected_apk = build_dir / "android" / "android-hello" / "x86_64" / "android-hello-x86_64.apk"
        self.assertIn(f"check_so={expected_so}", self.log_file.read_text(encoding="utf-8"))
        self.assertTrue(expected_apk.is_file())

        override_dir = self.tmp / "from cargo target dir"
        self.log_file.unlink()
        proc2 = self.run_script(
            ["--build-only", "--abi", "x86_64"],
            extra_env={
                "CARGO_TARGET_DIR": str(override_dir),
                "CARGO_BUILD_TARGET_DIR": str(build_dir),
            },
        )
        self.assertEqual(proc2.returncode, 0, msg=proc2.stderr + proc2.stdout)
        override_so = override_dir / "x86_64-linux-android" / "debug" / "libandroid_hello.so"
        self.assertIn(f"check_so={override_so}", self.log_file.read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
