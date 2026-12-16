"""Regressions for check_rune_pins.py on small in-memory manifests and workspaces."""
import contextlib
import io
import re
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

_SCRIPTS_DIR = str(Path(__file__).resolve().parent)
if _SCRIPTS_DIR not in sys.path:
    sys.path.insert(0, _SCRIPTS_DIR)

from check_rune_pins import check, main

CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
SPARSE_CRATES_IO = "sparse+https://index.crates.io/"

URL = "https://github.com/anomalyco/rune"
MIRROR = "https://ghe.example.com/mirrors/rune"
REV = "60680797eff360a9ddbf68e72b45c85cfa8e35da"
RUNE = tomllib.loads("""
[patch.crates-io]
winit = { path = "vendor/winit" }
naga = { path = "vendor/naga" }
""")


def app(rune_url=URL, rev=REV, patches=("winit", "naga"), patch_url=None, patch_rev=None):
    lines = [f'[dependencies]\nrune = {{ git = "{rune_url}", rev = "{rev}" }}\n[patch.crates-io]']
    for name in patches:
        lines.append(f'{name} = {{ git = "{patch_url or rune_url}", rev = "{patch_rev or rev}" }}')
    return tomllib.loads("\n".join(lines))


def lock(*sources, unused=()):
    blocks = [
        f'[[package]]\nname = "{name}"\nversion = "{version}"\n' + (f'source = "{source}"\n' if source else "")
        for name, version, source in sources
    ]
    blocks.extend(
        f'[[patch.unused]]\nname = "{name}"\nversion = "{version}"\n' + (f'source = "{source}"\n' if source else "")
        for name, version, source in unused
    )
    return tomllib.loads("\n".join(blocks))


def git(url=URL, commit=REV):
    return f"git+{url}?rev={commit}#{commit}"


class CheckRunePins(unittest.TestCase):
    def test_consistent_pins_pass(self):
        locked = lock(("rune", "0.0.0", git()), ("winit", "0.30.0", git()), ("wasm-bindgen", "0.2.129", None))
        self.assertEqual(check(app(), RUNE, locked, "0.2.129"), [])

    def test_mirror_url_on_every_line_passes(self):
        self.assertEqual(check(app(rune_url=MIRROR), RUNE, lock(("rune", "0.0.0", git(MIRROR)))), [])

    def test_patch_on_another_url_fails(self):
        problems = check(app(patch_url=MIRROR), RUNE)
        self.assertTrue(any("differ" in p for p in problems), problems)

    def test_patch_on_another_rev_fails(self):
        problems = check(app(patch_rev="f9882cf1c1664081cef8e5a5d6fa678fed800b97"), RUNE)
        self.assertTrue(any("differ" in p for p in problems), problems)

    def test_patch_list_drift_fails_both_ways(self):
        problems = check(app(patches=("winit", "sctk-adwaita")), RUNE)
        self.assertTrue(any("naga: missing" in p for p in problems), problems)
        self.assertTrue(any("sctk-adwaita: Rune no longer patches" in p for p in problems), problems)

    def test_two_locked_commits_fail(self):
        other = "f9882cf1c1664081cef8e5a5d6fa678fed800b97"
        problems = check(app(), RUNE, lock(("rune", "0.0.0", git()), ("winit", "0.30.0", git(commit=other))))
        self.assertTrue(any("more than one commit" in p for p in problems), problems)

    def test_wasm_bindgen_cli_mismatch_fails(self):
        problems = check(app(), RUNE, lock(("rune", "0.0.0", git()), ("wasm-bindgen", "0.2.129", None)), "0.2.128")
        self.assertTrue(any("wasm-bindgen" in p for p in problems), problems)

    def test_renamed_patch_key_passes(self):
        manifest = tomllib.loads(f"""
[dependencies]
rune = {{ git = "{URL}", rev = "{REV}" }}

[patch.crates-io]
rune-winit = {{ package = "winit", git = "{URL}", rev = "{REV}" }}
naga = {{ git = "{URL}", rev = "{REV}" }}
""")
        self.assertEqual(check(manifest, RUNE), [])

    def test_renamed_stale_patch_key_reports_package_name(self):
        manifest = tomllib.loads(f"""
[dependencies]
rune = {{ git = "{URL}", rev = "{REV}" }}

[patch.crates-io]
rune-winit = {{ package = "winit", git = "{URL}", rev = "{REV}" }}
naga = {{ git = "{URL}", rev = "{REV}" }}
rune-old = {{ package = "sctk-adwaita", git = "{URL}", rev = "{REV}" }}
""")
        problems = check(manifest, RUNE)
        self.assertTrue(any("sctk-adwaita: Rune no longer patches" in p for p in problems), problems)
        self.assertFalse(any("rune-winit" in p or "rune-old" in p for p in problems), problems)

    def test_split_url_same_commit_in_lock_fails(self):
        locked = lock(("rune", "0.0.0", git(URL, REV)), ("winit", "0.30.0", git(MIRROR, REV)))
        problems = check(app(rune_url=MIRROR), RUNE, locked)
        self.assertTrue(any("two copies of Rune" in p for p in problems), problems)
        self.assertTrue(any("more than one git URL" in p for p in problems), problems)

    def test_split_url_same_commit_rune_crates_in_lock_fails(self):
        locked = lock(("rune", "0.0.0", git(URL, REV)), ("rune-core", "0.0.0", git(MIRROR, REV)))
        problems = check(app(), RUNE, locked)
        self.assertTrue(any("two copies of Rune" in p for p in problems), problems)

    def test_split_url_same_commit_both_urls_in_manifest_lock_fails(self):
        locked = lock(("rune", "0.0.0", git(URL, REV)), ("winit", "0.30.0", git(MIRROR, REV)))
        problems = check(app(patch_url=MIRROR), RUNE, locked)
        self.assertTrue(any("more than one git URL" in p for p in problems), problems)

    def test_wrong_url_same_commit_in_lock_fails(self):
        locked = lock(("rune", "0.0.0", git(URL, REV)))
        problems = check(app(rune_url=MIRROR), RUNE, locked)
        self.assertTrue(any(URL in p and "git URL" in p for p in problems), problems)

    def test_unrelated_git_crate_in_lock_is_ignored(self):
        other_url = "https://github.com/example/other-crate"
        other_rev = "f9882cf1c1664081cef8e5a5d6fa678fed800b97"
        locked = lock(("rune", "0.0.0", git()), ("other-crate", "0.1.0", git(other_url, other_rev)))
        self.assertEqual(check(app(), RUNE, locked), [])

    def test_workspace_member_url_mismatch_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "rune-Cargo.toml").write_text(
                '[patch.crates-io]\nwinit = { path = "vendor/winit" }\nnaga = { path = "vendor/naga" }\n',
                encoding="utf-8",
            )
            (root / "Cargo.toml").write_text(
                f"""[workspace]
members = ["crates/*"]
exclude = ["crates/ignored"]

[patch.crates-io]
winit = {{ git = "{MIRROR}", rev = "{REV}" }}
naga = {{ git = "{MIRROR}", rev = "{REV}" }}
""",
                encoding="utf-8",
            )
            (root / "crates" / "app").mkdir(parents=True)
            (root / "crates" / "app" / "Cargo.toml").write_text(
                f'[package]\nname = "app"\nversion = "0.1.0"\n[dependencies]\nrune = {{ git = "{URL}", rev = "{REV}" }}\n',
                encoding="utf-8",
            )
            (root / "crates" / "ignored").mkdir(parents=True)
            (root / "crates" / "ignored" / "Cargo.toml").write_text(
                '[package]\nname = "ignored"\nversion = "0.1.0"\n[dependencies]\nrune = { git = "https://example.com/ignored/rune" }\n',
                encoding="utf-8",
            )
            (root / "Cargo.lock").write_text(
                f"""[[package]]
name = "rune"
version = "0.0.0"
source = "{git(URL, REV)}"

[[package]]
name = "winit"
version = "0.30.0"
source = "{git(MIRROR, REV)}"
""",
                encoding="utf-8",
            )
            err = io.StringIO()
            out = io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                code = main([
                    "--rune-manifest", str(root / "rune-Cargo.toml"),
                    "--manifest", str(root / "Cargo.toml"),
                    "--lock", str(root / "Cargo.lock"),
                ])
            self.assertEqual(code, 1, f"stdout={out.getvalue()!r} stderr={err.getvalue()!r}")
            stderr = err.getvalue()
            self.assertIn("crates/app/Cargo.toml:dependencies.rune", stderr)
            self.assertIn("two copies of Rune", stderr)
            self.assertNotIn("crates/ignored", stderr)

    def test_workspace_members_globs_and_exclude_pass(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "rune-Cargo.toml").write_text(
                '[patch.crates-io]\nwinit = { path = "vendor/winit" }\nnaga = { path = "vendor/naga" }\n',
                encoding="utf-8",
            )
            (root / "Cargo.toml").write_text(
                f"""[workspace]
members = [".", "crates/**"]
exclude = ["crates/ignored", "crates/skip-*"]

[patch.crates-io]
winit = {{ git = "{MIRROR}", rev = "{REV}" }}
naga = {{ git = "{MIRROR}", rev = "{REV}" }}
""",
                encoding="utf-8",
            )
            (root / "crates" / "app").mkdir(parents=True)
            (root / "crates" / "app" / "Cargo.toml").write_text(
                f'[package]\nname = "app"\nversion = "0.1.0"\n[dependencies]\nrune = {{ git = "{MIRROR}", rev = "{REV}" }}\n',
                encoding="utf-8",
            )
            # Nested inside excluded dir: must be excluded
            (root / "crates" / "ignored" / "nested").mkdir(parents=True)
            (root / "crates" / "ignored" / "nested" / "Cargo.toml").write_text(
                f'[package]\nname = "ignored"\nversion = "0.1.0"\n[dependencies]\nrune = {{ git = "{URL}" }}\n',
                encoding="utf-8",
            )
            # Excluded via glob: must be excluded
            (root / "crates" / "skip-fixture").mkdir(parents=True)
            (root / "crates" / "skip-fixture" / "Cargo.toml").write_text(
                f'[package]\nname = "skip"\nversion = "0.1.0"\n[dependencies]\nrune = {{ git = "{URL}" }}\n',
                encoding="utf-8",
            )
            (root / "Cargo.lock").write_text(
                f"""[[package]]
name = "rune"
version = "0.0.0"
source = "{git(MIRROR, REV)}"

[[package]]
name = "winit"
version = "0.30.0"
source = "{git(MIRROR, REV)}"
""",
                encoding="utf-8",
            )
            err = io.StringIO()
            out = io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                code = main([
                    "--rune-manifest", str(root / "rune-Cargo.toml"),
                    "--manifest", str(root / "Cargo.toml"),
                    "--lock", str(root / "Cargo.lock"),
                ])
            self.assertEqual(code, 0, f"stdout={out.getvalue()!r} stderr={err.getvalue()!r}")

    def test_unused_patch_with_active_registry_version_fails(self):
        locked = lock(
            ("rune", "0.0.0", git()),
            ("winit", "0.30.13", git()),
            ("naga", "27.0.2", CRATES_IO),
            unused=[("naga", "27.0.1", git())],
        )
        problems = check(app(), RUNE, locked)
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("naga 27.0.2 resolves from crates.io", problems[0])
        self.assertIn("cargo update -p naga --precise 27.0.1", problems[0])

    def test_registry_only_required_patch_without_unused_entry_fails(self):
        for source in (CRATES_IO, SPARSE_CRATES_IO):
            with self.subTest(source=source):
                locked = lock(("rune", "0.0.0", git()), ("naga", "27.0.3", source))
                problems = check(app(), RUNE, locked)
                self.assertEqual(len(problems), 1, problems)
                self.assertIn("naga 27.0.3 resolves from crates.io", problems[0])
                self.assertNotIn("--precise", problems[0])

    def test_compatible_registry_copy_beside_patched_copy_fails(self):
        locked = lock(
            ("rune", "0.0.0", git()),
            ("winit", "0.30.13", git()),
            ("winit", "0.30.5", CRATES_IO),
        )
        problems = check(app(), RUNE, locked)
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("winit 0.30.5 resolves from crates.io", problems[0])

    def test_incompatible_major_registry_copy_passes(self):
        active_locked = lock(
            ("rune", "0.0.0", git()),
            ("winit", "0.30.13", git()),
            ("winit", "0.29.15", CRATES_IO),
        )
        self.assertEqual(check(app(), RUNE, active_locked), [])

        unused_locked = lock(
            ("rune", "0.0.0", git()),
            ("winit", "0.30.13", git()),
            ("naga", "26.0.0", CRATES_IO),
            unused=[("naga", "27.0.1", git())],
        )
        self.assertEqual(check(app(), RUNE, unused_locked), [])

    def test_unused_patch_without_registry_package_passes(self):
        locked = lock(
            ("rune", "0.0.0", git()),
            ("winit", "0.30.13", git()),
            unused=[("naga", "27.0.1", git())],
        )
        self.assertEqual(check(app(), RUNE, locked), [])

    def test_malformed_semver_fails_closed(self):
        for malformed in ("1.bad.0", "1.2.3.4", "1.2", "01.2.3", "18446744073709551616.0.0"):
            with self.subTest(version=malformed):
                locked = lock(
                    ("rune", "0.0.0", git()),
                    ("winit", "0.30.13", git()),
                    ("winit", malformed, CRATES_IO),
                )
                problems = check(app(), RUNE, locked)
                self.assertEqual(len(problems), 1, problems)
                self.assertIn(f"winit {malformed} resolves from crates.io", problems[0])

    def test_lookalike_crates_io_registry_not_misclassified_or_trusted(self):
        lookalike = "sparse+https://index.crates.io.example.org/"
        only_lookalike = lock(
            ("rune", "0.0.0", git()),
            ("winit", "0.30.13", git()),
            ("naga", "27.0.1", lookalike),
        )
        self.assertEqual(check(app(), RUNE, only_lookalike), [])

        masked_attempt = lock(
            ("rune", "0.0.0", git()),
            ("winit", "0.30.13", git()),
            ("naga", "27.0.1", lookalike),
            ("naga", "26.0.0", CRATES_IO),
        )
        problems = check(app(), RUNE, masked_attempt)
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("naga 26.0.0 resolves from crates.io", problems[0])

    def test_unrelated_git_and_private_registry_not_trusted_as_rune_patch(self):
        other_git = git("https://github.com/example/other-naga", "f9882cf1c1664081cef8e5a5d6fa678fed800b97")
        private_reg = "registry+https://registry.example.org/index"
        for source in (other_git, private_reg):
            with self.subTest(kind="active", source=source):
                locked = lock(
                    ("rune", "0.0.0", git()),
                    ("winit", "0.30.13", git()),
                    ("naga", "27.0.1", source),
                    ("naga", "26.0.0", CRATES_IO),
                )
                problems = check(app(), RUNE, locked)
                self.assertEqual(len(problems), 1, problems)
                self.assertIn("naga 26.0.0 resolves from crates.io", problems[0])
            with self.subTest(kind="unused", source=source):
                locked = lock(
                    ("rune", "0.0.0", git()),
                    ("winit", "0.30.13", git()),
                    ("naga", "27.0.2", CRATES_IO),
                    unused=[("naga", "27.0.1", source)],
                )
                problems = check(app(), RUNE, locked)
                self.assertEqual(len(problems), 1, problems)
                self.assertIn("naga 27.0.2 resolves from crates.io", problems[0])
                self.assertNotIn("--precise", problems[0])

        # Local path patches (absent source) still count as valid Rune patches.
        path_unused = lock(
            ("rune", "0.0.0", git()),
            ("winit", "0.30.13", git()),
            ("naga", "27.0.2", CRATES_IO),
            unused=[("naga", "27.0.1", None)],
        )
        problems = check(app(), RUNE, path_unused)
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("cargo update -p naga --precise 27.0.1", problems[0])

    def test_readme_patch_lists_match_root_cargo_toml(self):
        repo_root = Path(__file__).resolve().parent.parent
        root_manifest = tomllib.loads((repo_root / "Cargo.toml").read_text(encoding="utf-8"))
        expected = {
            spec.get("package", key) if isinstance(spec, dict) else key
            for key, spec in root_manifest.get("patch", {}).get("crates-io", {}).items()
        }
        toml_block_re = re.compile(r"```toml\r?\n(.*?)\r?\n```", re.DOTALL)
        for rel in ("README.md", "crates/rune/README.md", "scripts/publish-crates-readme.md"):
            text = (repo_root / rel).read_text(encoding="utf-8")
            patch_blocks = [
                tomllib.loads(match.group(1))
                for match in toml_block_re.finditer(text)
                if "[patch.crates-io]" in match.group(1)
            ]
            if not expected:
                self.assertFalse(patch_blocks, f"{rel} still documents [patch.crates-io] after zero-vendor retirement")
                continue
            self.assertTrue(patch_blocks, f"{rel} has no ```toml block with [patch.crates-io]")
            for parsed in patch_blocks:
                actual = {
                    spec.get("package", key) if isinstance(spec, dict) else key
                    for key, spec in parsed.get("patch", {}).get("crates-io", {}).items()
                }
                self.assertEqual(actual, expected, f"{rel} [patch.crates-io] drifted from Cargo.toml")

if __name__ == "__main__":
    unittest.main()
