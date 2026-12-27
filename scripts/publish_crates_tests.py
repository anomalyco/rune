#!/usr/bin/env python3
"""Zero-cargo tests for scripts/publish-crates.sh manifest staging and closure checks."""

from __future__ import annotations

import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import tomllib
import unittest

REPO_ROOT = Path(__file__).resolve().parent.parent
PUBLISH_SCRIPT = REPO_ROOT / "scripts" / "publish-crates.sh"
TEST_VERSION = "0.0.0-dev.99"

EXPECTED_CRATES = [
    ("crates/rune-wgsl", "rune-wgsl", "rune-ui-wgsl", "rune_ui_wgsl", "MIT"),
    ("crates/rune-alloc", "rune-alloc", "rune-ui-alloc", "rune_ui_alloc", "MIT"),
    ("crates/rune-motion", "rune-motion", "rune-ui-motion", "rune_ui_motion", "MIT"),
    ("crates/rune-justify", "rune-justify", "rune-ui-justify", "rune_ui_justify", "MIT"),
    ("crates/rune-json", "rune-json", "rune-ui-json", "rune_ui_json", "MIT"),
    ("crates/procwatch", "procwatch", "rune-ui-procwatch", "rune_ui_procwatch", "MIT"),
    ("crates/rune-layout", "rune-layout", "rune-ui-layout", "rune_ui_layout", "MIT"),
    ("crates/rune-deflate", "rune-deflate", "rune-ui-deflate", "rune_ui_deflate", "MIT"),
    ("crates/rune-sha", "rune-sha", "rune-ui-sha", "rune_ui_sha", "MIT"),
    ("crates/rune-codecs", "rune-codecs", "rune-ui-codecs", "rune_ui_codecs", "MIT"),
    ("crates/rune-avif-parse", "rune-avif-parse", "rune-ui-avif-parse", "rune_ui_avif_parse", "MIT"),
    ("crates/rune-exr", "rune-exr", "rune-ui-exr", "rune_ui_exr", "MIT"),
    ("crates/rune-jpeg", "rune-jpeg", "rune-ui-jpeg", "rune_ui_jpeg", "MIT"),
    ("crates/rune-webp", "rune-webp", "rune-ui-webp", "rune_ui_webp", "MIT"),
    ("crates/rune-audio", "rune-audio", "rune-ui-audio", "rune_ui_audio", "MIT"),
    ("crates/rune-unicode", "rune-unicode", "rune-ui-unicode", "rune_ui_unicode", "MIT AND Unicode-3.0"),
    ("crates/rune-win32", "rune-win32", "rune-ui-win32", "rune_ui_win32", "MIT"),
    ("crates/rune-objc", "rune-objc", "rune-ui-objc", "rune_ui_objc", "MIT"),
    ("crates/rune-time", "rune-time", "rune-ui-time", "rune_ui_time", "MIT"),
    ("crates/rune-markdown", "rune-markdown", "rune-ui-markdown", "rune_ui_markdown", "MIT"),
    ("crates/rune-core", "rune-core", "rune-ui-core", "rune_ui_core", "MIT"),
    ("crates/rune-shape", "rune-shape", "rune-ui-shape", "rune_ui_shape", "MIT"),
    ("crates/rune-vector", "rune-vector", "rune-ui-vector", "rune_ui_vector", "MIT"),
    ("crates/rune-text-types", "rune-text-types", "rune-ui-text-types", "rune_ui_text_types", "MIT"),
    ("crates/rune-dbus", "rune-dbus", "rune-ui-dbus", "rune_ui_dbus", "MIT"),
    ("crates/rune-font", "rune-font", "rune-ui-font", "rune_ui_font", "MIT"),
    ("crates/rune-svg", "rune-svg", "rune-ui-svg", "rune_ui_svg", "MIT AND BSD-3-Clause"),
    ("crates/rune-unix", "rune-unix", "rune-ui-unix", "rune_ui_unix", "MIT"),
    ("crates/rune-xkb", "rune-xkb", "rune-ui-xkb", "rune_ui_xkb", "MIT"),
    ("crates/rune-wayland", "rune-wayland", "rune-ui-wayland", "rune_ui_wayland", "MIT"),
    ("crates/rune-x11", "rune-x11", "rune-ui-x11", "rune_ui_x11", "MIT"),
    ("crates/rune-window", "rune-window", "rune-ui-window", "rune_ui_window", "MIT"),
    ("crates/rune-a11y", "rune-a11y", "rune-ui-a11y", "rune_ui_a11y", "MIT"),
    ("crates/rune-paint", "rune-paint", "rune-ui-paint", "rune_ui_paint", "MIT"),
    ("crates/rune-present", "rune-present", "rune-ui-present", "rune_ui_present", "MIT"),
    ("crates/rune-vk-ffi", "rune-vk-ffi", "rune-ui-vk-ffi", "rune_ui_vk_ffi", "MIT"),
    ("crates/rune-win-com", "rune-win-com", "rune-ui-win-com", "rune_ui_win_com", "MIT"),
    ("crates/rune-gpu", "rune-gpu", "rune-ui-gpu", "rune_ui_gpu", "MIT"),
    ("crates/rune-wgsl-gpu", "rune-wgsl-gpu", "rune-ui-wgsl-gpu", "rune_ui_wgsl_gpu", "MIT"),
    ("crates/rune-staging", "rune-staging", "rune-ui-staging", "rune_ui_staging", "MIT"),
    ("crates/rune-image", "rune-image", "rune-ui-image", "rune_ui_image", "MIT"),
    ("crates/rune-hunspell", "rune-hunspell", "rune-ui-hunspell", "rune_ui_hunspell", "MIT"),
    ("crates/rune-spell", "rune-spell", "rune-ui-spell", "rune_ui_spell", "MIT"),
    ("crates/rune-speech", "rune-speech", "rune-ui-speech", "rune_ui_speech", "MIT"),
    ("crates/rune-brotli", "rune-brotli", "rune-ui-brotli", "rune_ui_brotli", "MIT"),
    ("crates/rune-text-fonts", "rune-text-fonts", "rune-ui-text-fonts", "rune_ui_text_fonts", "MIT AND OFL-1.1"),
    ("crates/rune-text-raster", "rune-text-raster", "rune-ui-text-raster", "rune_ui_text_raster", "MIT"),
    ("crates/rune-text", "rune-text", "rune-ui-text", "rune_ui_text", "MIT"),
    ("crates/rune-cpu-boot", "rune-cpu-boot", "rune-ui-cpu-boot", "rune_ui_cpu_boot", "MIT"),
    ("crates/rune-edit", "rune-edit", "rune-ui-edit", "rune_ui_edit", "MIT"),
    ("crates/rune-transfer", "rune-transfer", "rune-ui-transfer", "rune_ui_transfer", "MIT"),
    ("crates/rune-el", "rune-el", "rune-ui-el", "rune_ui_el", "MIT"),
    ("crates/rune-media-surface", "rune-media-surface", "rune-ui-media-surface", "rune_ui_media_surface", "MIT"),
    ("crates/rune-media-av", "rune-media-av", "rune-ui-media-av", "rune_ui_media_av", "MIT"),
    ("crates/rune-render-core", "rune-render-core", "rune-ui-render-core", "rune_ui_render_core", "MIT"),
    ("crates/rune-render-fx", "rune-render-fx", "rune-ui-render-fx", "rune_ui_render_fx", "MIT"),
    ("crates/rune-preview", "rune-preview", "rune-ui-preview", "rune_ui_preview", "MIT"),
    ("crates/rune-runtime", "rune-runtime", "rune-ui-runtime", "rune_ui_runtime", "MIT"),
    ("crates/rune-runtime-paint", "rune-runtime-paint", "rune-ui-runtime-paint", "rune_ui_runtime_paint", "MIT"),
    ("crates/rune-runtime-a11y", "rune-runtime-a11y", "rune-ui-runtime-a11y", "rune_ui_runtime_a11y", "MIT"),
    ("crates/rune-host", "rune-host", "rune-ui-host", "rune_ui_host", "MIT"),
    ("crates/rune-shell", "rune-shell", "rune-ui-shell", "rune_ui_shell", "MIT"),
    ("crates/rune-devtools", "rune-devtools", "rune-ui-devtools", "rune_ui_devtools", "MIT"),
    ("crates/rune-split-macro", "rune-split-macro", "rune-ui-split-macro", "rune_split_macro", "MIT"),
    ("crates/rune", "rune", "rune-ui", "rune", "MIT"),
    ("crates/rune-register", "rune-register", "rune-ui-register", "rune_register", "MIT"),
    ("crates/rune-highlights", "rune-highlights", "rune-ui-highlights", "rune_highlights", "MIT AND Apache-2.0"),
    ("crates/rune-headless", "rune-headless", "rune-ui-headless", "rune_headless", "MIT"),
    ("crates/rune-mermaid", "rune-mermaid", "rune-ui-mermaid", "rune_mermaid", "MIT"),
    (
        "crates/rune-kit-core",
        "rune-kit-core",
        "rune-ui-kit-core",
        "rune_kit_core",
        "MIT AND OFL-1.1 AND (MIT OR Apache-2.0) AND Unicode-3.0",
    ),
    ("crates/rune-kit", "rune-kit", "rune-ui-kit", "rune_kit", "MIT"),
    ("crates/rune-i18n", "rune-i18n", "rune-ui-i18n", "rune_i18n", "MIT AND Unicode-3.0"),
    ("crates/rune-notify", "rune-notify", "rune-ui-notify", "rune_notify", "MIT"),
]

COMPANIONS = EXPECTED_CRATES[65:]

FAKE_CARGO_PY = """\
import io
import os
from pathlib import Path
import sys
import tarfile
import tomllib

log_path = Path(os.environ["FAKE_CARGO_LOG"])
with log_path.open("a", encoding="utf-8") as fh:
    fh.write(" ".join(sys.argv[1:]) + "\\n")

args = sys.argv[1:]
if not args or args[0] != "package":
    sys.stderr.write(f"unexpected fake cargo invocation: {args}\\n")
    sys.exit(99)

manifest = Path(args[args.index("--manifest-path") + 1])
root = tomllib.loads(manifest.read_text(encoding="utf-8"))
pkg_out = Path(os.environ["CARGO_TARGET_DIR"]) / "package"
pkg_out.mkdir(parents=True, exist_ok=True)

for member in root["workspace"]["members"]:
    mdir = manifest.parent / member
    meta = tomllib.loads((mdir / "Cargo.toml").read_text(encoding="utf-8"))["package"]
    prefix = f"{meta['name']}-{meta['version']}"
    archive = pkg_out / f"{prefix}.crate"
    with tarfile.open(archive, "w:gz") as tf:
        for rel in ("Cargo.toml", "LICENSE"):
            src = mdir / rel
            if src.is_file():
                tf.add(src, arcname=f"{prefix}/{rel}")
        stub = b"// stub crate source\\n"
        info = tarfile.TarInfo(f"{prefix}/src/lib.rs")
        info.size = len(stub)
        tf.addfile(info, io.BytesIO(stub))
"""


def find_bash() -> str:
    env_bash = os.environ.get("BASH")
    if env_bash and Path(env_bash).is_file():
        return env_bash
    bash = shutil.which("bash")
    if bash and (os.name != "nt" or "system32" not in Path(bash).resolve().as_posix().lower()):
        return bash
    git_exe = shutil.which("git")
    if git_exe:
        exec_path = subprocess.run(
            [git_exe, "--exec-path"],
            text=True,
            capture_output=True,
            check=False,
        ).stdout.strip()
        roots = list(Path(exec_path).resolve().parents) if exec_path else []
        roots.extend(Path(git_exe).resolve().parents)
        exe_names = ("bash.exe", "bash") if os.name == "nt" else ("bash",)
        for root in roots:
            for sub in ("bin", "usr/bin"):
                for name in exe_names:
                    candidate = root / sub / name
                    if candidate.is_file():
                        return str(candidate)
    if bash:
        return bash
    raise RuntimeError("bash executable not found via BASH, PATH, or git --exec-path")


def install_fake_cargo(bin_dir: Path) -> Path:
    bin_dir.mkdir(parents=True, exist_ok=True)
    helper = bin_dir / "fake_cargo.py"
    helper.write_text(FAKE_CARGO_PY, encoding="utf-8")
    py_posix = Path(sys.executable).as_posix()
    helper_posix = helper.as_posix()
    shim = bin_dir / "cargo"
    shim.write_text(f'#!/usr/bin/env bash\nexec "{py_posix}" "{helper_posix}" "$@"\n', encoding="utf-8", newline="\n")
    shim.chmod(shim.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return bin_dir / "cargo.log"


def run_publish(script: Path, stage_dir: Path, bin_dir: Path, log_path: Path) -> subprocess.CompletedProcess[str]:
    env = os.environ.copy()
    env["PATH"] = f"{bin_dir}{os.pathsep}{env.get('PATH', '')}"
    env["FAKE_CARGO_LOG"] = str(log_path)
    return subprocess.run(
        [
            find_bash(),
            script.as_posix(),
            "--version",
            TEST_VERSION,
            "--rev",
            "HEAD",
            "--stage-dir",
            stage_dir.as_posix(),
            "--skip-verify",
        ],
        cwd=REPO_ROOT,
        env=env,
        text=True,
        capture_output=True,
        check=False,
    )


class PublishCratesTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls._tmp = tempfile.TemporaryDirectory(prefix="rune-publish-test-")
        cls.addClassCleanup(cls._tmp.cleanup)
        cls.tmp_dir = Path(cls._tmp.name)
        cls.bin_dir = cls.tmp_dir / "stub-bin"
        cls.log_path = install_fake_cargo(cls.bin_dir)
        cls.stage_dir = cls.tmp_dir / "stage"
        cls.result = run_publish(PUBLISH_SCRIPT, cls.stage_dir, cls.bin_dir, cls.log_path)
        if cls.result.returncode != 0:
            raise AssertionError(
                f"publish-crates.sh failed (rc={cls.result.returncode}):\n"
                f"STDOUT:\n{cls.result.stdout}\nSTDERR:\n{cls.result.stderr}"
            )

    def test_staged_workspace_has_73_members_and_rewritten_deps(self) -> None:
        root = tomllib.loads((self.stage_dir / "src" / "Cargo.toml").read_text(encoding="utf-8"))
        expected_dirs = [row[0] for row in EXPECTED_CRATES]
        self.assertEqual(len(expected_dirs), 73)
        self.assertEqual(root["workspace"]["members"], expected_dirs)
        self.assertEqual(root["workspace"]["default-members"], expected_dirs)

        ws_deps = root["workspace"]["dependencies"]
        for folder, repo_pkg, pub_name, _lib_name, _lic in EXPECTED_CRATES:
            if not folder.startswith("crates/"):
                continue
            self.assertIn(repo_pkg, ws_deps, f"missing [workspace.dependencies] entry for {repo_pkg}")
            self.assertEqual(ws_deps[repo_pkg]["package"], pub_name)
            self.assertEqual(ws_deps[repo_pkg]["version"], f"={TEST_VERSION}")

        cargo_calls = self.log_path.read_text(encoding="utf-8").strip().splitlines()
        self.assertEqual(len(cargo_calls), 1)
        self.assertTrue(cargo_calls[0].startswith("package --manifest-path "))

        for _folder, _repo_pkg, pub_name, _lib_name, _lic in EXPECTED_CRATES:
            crate_file = self.stage_dir / "crates" / f"{pub_name}-{TEST_VERSION}.crate"
            self.assertTrue(crate_file.is_file(), f"missing archive {crate_file}")

    def test_companion_and_core_manifests(self) -> None:
        for folder, _repo_pkg, pub_name, lib_name, lic in COMPANIONS:
            staged = tomllib.loads((self.stage_dir / "src" / folder / "Cargo.toml").read_text(encoding="utf-8"))
            orig = tomllib.loads((REPO_ROOT / folder / "Cargo.toml").read_text(encoding="utf-8"))
            pkg = staged["package"]
            self.assertEqual(pkg["name"], pub_name)
            self.assertEqual(pkg["version"], TEST_VERSION)
            self.assertEqual(staged["lib"]["name"], lib_name)
            self.assertEqual(pkg["license"], lic)
            self.assertIs(pkg["readme"], False)
            self.assertNotIn("publish", pkg)
            self.assertEqual(pkg["description"], orig["package"]["description"])
            self.assertFalse(pkg["description"].startswith("Internal crate of rune-ui:"))
            expected_exclude = (
                ["tests/*", "examples/*", "benches/*", "fixtures/*"]
                if pub_name == "rune-ui-mermaid"
                else ["tests/*", "examples/*", "benches/*"]
            )
            self.assertEqual(pkg["exclude"], expected_exclude)

        split_macro = tomllib.loads(
            (self.stage_dir / "src" / "crates" / "rune-split-macro" / "Cargo.toml").read_text(encoding="utf-8")
        )
        self.assertEqual(split_macro["package"]["name"], "rune-ui-split-macro")
        self.assertEqual(split_macro["lib"]["name"], "rune_split_macro")
        self.assertIs(split_macro["lib"]["proc-macro"], True)

        rune_ui = tomllib.loads((self.stage_dir / "src" / "crates" / "rune" / "Cargo.toml").read_text(encoding="utf-8"))
        self.assertEqual(rune_ui["package"]["readme"], "README.crates-io.md")
        self.assertEqual(rune_ui["lib"]["name"], "rune")
        self.assertEqual(rune_ui["package"]["license"], "MIT")

        core = tomllib.loads((self.stage_dir / "src" / "crates" / "rune-core" / "Cargo.toml").read_text(encoding="utf-8"))
        self.assertNotIn("lib", core)
        self.assertTrue(core["package"]["description"].startswith("Internal crate of rune-ui: "))
        self.assertEqual(core["package"]["license"], "MIT")

        text_pkg = tomllib.loads((self.stage_dir / "src" / "crates" / "rune-text" / "Cargo.toml").read_text(encoding="utf-8"))
        self.assertEqual(text_pkg["package"]["license"], "MIT")

        text_fonts_pkg = tomllib.loads((self.stage_dir / "src" / "crates" / "rune-text-fonts" / "Cargo.toml").read_text(encoding="utf-8"))
        self.assertEqual(text_fonts_pkg["package"]["license"], "MIT AND OFL-1.1")
        orig_text_fonts_pkg = tomllib.loads((REPO_ROOT / "crates" / "rune-text-fonts" / "Cargo.toml").read_text(encoding="utf-8"))
        self.assertEqual(orig_text_fonts_pkg["package"]["license"], "MIT AND OFL-1.1")

    def test_staged_rune_text_fonts_has_crate_local_font_assets_and_paths(self) -> None:
        expected_font_files = (
            "Inter-Regular.ttf",
            "Inter-Medium.ttf",
            "Inter-SemiBold.ttf",
            "IBMPlexMono-Regular.ttf",
            "Inter-LICENSE.txt",
            "IBMPlexMono-LICENSE.txt",
            "web/Inter-Regular.ttf",
            "web/Inter-Medium.ttf",
            "web/Inter-SemiBold.ttf",
            "web/first/Inter-Regular.ttf",
            "web/first/Inter-Medium.ttf",
            "web/first/Inter-SemiBold.ttf",
        )
        staged_assets = self.stage_dir / "src" / "crates" / "rune-text-fonts" / "assets"
        repo_text_assets = REPO_ROOT / "crates" / "rune-text-fonts" / "assets"
        repo_rune_assets = REPO_ROOT / "crates" / "rune" / "assets"
        for rel in expected_font_files:
            staged_file = staged_assets / rel
            self.assertTrue(staged_file.is_file(), f"missing staged rune-text-fonts font asset: {rel}")
            staged_bytes = staged_file.read_bytes()
            self.assertEqual(staged_bytes, (repo_text_assets / rel).read_bytes(), f"staged mismatch vs rune-text-fonts: {rel}")
            self.assertEqual(staged_bytes, (repo_rune_assets / rel).read_bytes(), f"staged mismatch vs rune: {rel}")

        default_fonts_rs = (
            self.stage_dir / "src" / "crates" / "rune-text-fonts" / "src" / "fonts" / "default_fonts.rs"
        ).read_text(encoding="utf-8")
        self.assertEqual(default_fonts_rs.count('include_bytes!("../../assets/'), 10)
        self.assertEqual(default_fonts_rs.count("../../../rune/assets/"), 0)

    def test_consumer_smoke_manifest_and_source(self) -> None:
        consumer_toml = tomllib.loads(
            (self.stage_dir / "verify" / "consumer" / "Cargo.toml").read_text(encoding="utf-8")
        )
        deps = consumer_toml["dependencies"]
        self.assertEqual(deps["rune-ui"]["version"], f"={TEST_VERSION}")
        self.assertEqual(deps["rune-ui-headless"], f"={TEST_VERSION}")
        self.assertEqual(deps["rune-ui-kit-core"]["version"], f"={TEST_VERSION}")
        self.assertEqual(deps["rune-ui-kit-core"]["features"], ["markdown", "mermaid", "math"])
        self.assertEqual(deps["rune-ui-kit"], f"={TEST_VERSION}")
        self.assertEqual(deps["rune-ui-register"], f"={TEST_VERSION}")
        self.assertEqual(deps["rune-ui-i18n"]["version"], f"={TEST_VERSION}")
        self.assertEqual(deps["rune-ui-i18n"]["features"], ["codegen"])
        self.assertEqual(deps["rune-ui-notify"], f"={TEST_VERSION}")

        patches = consumer_toml["patch"]["crates-io"]
        for _folder, _repo_pkg, pub_name, _lib_name, _lic in EXPECTED_CRATES:
            self.assertEqual(patches[pub_name]["path"], f"../unpacked/{pub_name}-{TEST_VERSION}")

        root_patches = tomllib.loads((REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8")).get("patch", {}).get("crates-io", {})
        for crate_name, spec in root_patches.items():
            self.assertEqual(patches[crate_name]["path"], f"../../src/{spec['path']}")

        main_rs = (self.stage_dir / "verify" / "consumer" / "src" / "main.rs").read_text(encoding="utf-8")
        for needle in (
            "rune_headless::Placement",
            "rune_kit::Kit",
            "rune_kit_core::Kit",
            "TypeId::of::<rune_kit::Kit>()",
            'Button::new("Hello").build(',
            "rune_register::",
            "slice!(SMOKE_ITEMS: &'static str);",
        ):
            self.assertIn(needle, main_rs)

    def test_negative_topological_closure_rejects_bad_order_and_missing_dep(self) -> None:
        original = PUBLISH_SCRIPT.read_text(encoding="utf-8")

        kit_core_line = '  "crates/rune-kit-core|rune-kit-core|rune-ui-kit-core|rune_kit_core|MIT AND OFL-1.1 AND (MIT OR Apache-2.0) AND Unicode-3.0"\n'
        kit_line = '  "crates/rune-kit|rune-kit|rune-ui-kit|rune_kit|MIT"\n'
        self.assertIn(kit_core_line + kit_line, original)

        swapped_script = self.tmp_dir / "publish-swapped.sh"
        swapped_script.write_text(
            original.replace(kit_core_line + kit_line, kit_line + kit_core_line, 1),
            encoding="utf-8",
            newline="\n",
        )
        res_swap = run_publish(swapped_script, self.tmp_dir / "stage-swap", self.bin_dir, self.log_path)
        self.assertNotEqual(res_swap.returncode, 0)
        self.assertIn("must appear earlier in CRATES", res_swap.stderr)

        headless_line = '  "crates/rune-headless|rune-headless|rune-ui-headless|rune_headless|MIT"\n'
        self.assertIn(headless_line, original)
        missing_script = self.tmp_dir / "publish-missing.sh"
        missing_script.write_text(original.replace(headless_line, "", 1), encoding="utf-8", newline="\n")
        res_miss = run_publish(missing_script, self.tmp_dir / "stage-missing", self.bin_dir, self.log_path)
        self.assertNotEqual(res_miss.returncode, 0)
        self.assertIn("unlisted workspace crate `rune-headless`", res_miss.stderr)


class PublishCratesShellCompatTests(unittest.TestCase):
    def test_patched_vendor_crates_loop_guards_empty_array(self) -> None:
        text = PUBLISH_SCRIPT.read_text(encoding="utf-8")
        # Under bash < 4.4 (macOS /bin/bash 3.2) with `set -u`, expanding an empty
        # array via bare `"${arr[@]}"` aborts with "unbound variable".
        self.assertIsNone(
            re.search(r'(?<!\+)\"\$\{PATCHED_VENDOR_CRATES\[@\]\}\"', text),
            'found unguarded "${PATCHED_VENDOR_CRATES[@]}" expansion in scripts/publish-crates.sh',
        )

        match = re.search(
            r"(?ms)^  for v in [^\n]*PATCHED_VENDOR_CRATES[^\n]*; do\n.*?^  done$",
            text,
        )
        self.assertIsNotNone(match, "missing PATCHED_VENDOR_CRATES loop in scripts/publish-crates.sh")
        loop_snippet = match.group(0)

        bash = find_bash()
        empty_run = subprocess.run(
            [bash, "-c", f"set -euo pipefail\nPATCHED_VENDOR_CRATES=()\n{loop_snippet}\n"],
            text=True,
            capture_output=True,
            check=False,
        )
        self.assertEqual(empty_run.returncode, 0, empty_run.stderr)
        self.assertEqual(empty_run.stdout, "")

        populated_run = subprocess.run(
            [
                bash,
                "-c",
                (
                    "set -euo pipefail\n"
                    'PATCHED_VENDOR_CRATES=("foo|vendor/foo" "bar|vendor/bar dir")\n'
                    f"{loop_snippet}\n"
                ),
            ],
            text=True,
            capture_output=True,
            check=False,
        )
        self.assertEqual(populated_run.returncode, 0, populated_run.stderr)
        self.assertEqual(
            populated_run.stdout,
            'foo = { path = "../../src/vendor/foo" }\nbar = { path = "../../src/vendor/bar dir" }\n',
        )


if __name__ == "__main__":
    unittest.main()