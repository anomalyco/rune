#!/usr/bin/env python3
"""Source-watch, external-crate and desk-relay regressions; no compiler, SSH, renderer or wall-clock waits."""
import importlib.machinery
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest.mock import Mock, patch

sys.dont_write_bytecode = True  # no __pycache__ beside the script
loader = importlib.machinery.SourceFileLoader("rune_dev", str(Path(__file__).with_name("rune-dev")))
spec = importlib.util.spec_from_loader(loader.name, loader)
dev = importlib.util.module_from_spec(spec)
loader.exec_module(dev)


class WatchTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.names = ["Cargo.toml", "examples/settings/src/main.rs", "examples/settings/assets/font.ttf"]
        for name in self.names:
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"original")
        for mock in [patch.object(dev, "ROOT", self.root), patch.object(dev, "files", lambda: self.names)]:
            mock.start()
            self.addCleanup(mock.stop)

    def fresh(self):
        return {p: (self.root / p).read_bytes() for p in self.names if (self.root / p).is_file()}

    def test_cache_matches_full_reads_through_saves_replacements_additions_and_deletions(self):
        cache = {}
        reads = []
        read = Path.read_bytes

        def counted(path):
            reads.append(path)
            return read(path)

        with patch.object(Path, "read_bytes", counted):
            first = dev.inputs(cache)
            self.assertEqual(len(reads), 3)
            self.assertEqual(dev.inputs(cache), first)
            self.assertEqual(len(reads), 3, "unchanged scans must not re-read assets or source")
            source = self.root / self.names[1]
            saved = source.stat()
            source.write_bytes(b"modified")
            os.utime(source, ns=(saved.st_atime_ns, saved.st_mtime_ns))
            changed = dev.inputs(cache)
            self.assertEqual(changed[self.names[1]], b"modified")
            self.assertEqual(reads[3:], [source], "same-size edits with restored mtime must be read")
            replacement = self.root / "replacement"
            replacement.write_bytes(b"replaced")
            os.utime(replacement, ns=(saved.st_atime_ns, saved.st_mtime_ns))
            replacement.replace(source)
            self.assertEqual(dev.inputs(cache)[self.names[1]], b"replaced")
        (self.root / self.names[0]).unlink()
        self.names.append("examples/settings/src/added.rs")
        (self.root / self.names[-1]).write_bytes(b"new")
        self.assertEqual(dev.inputs(cache), self.fresh())
        self.assertNotIn("Cargo.toml", cache)

    def test_partial_read_does_not_publish_a_new_cache(self):
        cache = {}
        original = dev.inputs(cache)
        source = self.root / self.names[1]
        source.write_bytes(b"edit")
        read = Path.read_bytes

        def racing(path):
            data = read(path)
            if path == source:
                path.write_bytes(b"finished edit")
            return data

        with patch.object(Path, "read_bytes", racing):
            with self.assertRaises(OSError):
                dev.inputs(cache)
        self.assertEqual({p: data for p, (_, data) in cache.items()}, original)
        self.assertEqual(dev.inputs(cache), self.fresh())

    def test_shared_watch_retries_read_races_and_reports_each_change_once(self):
        initial = {"view.rs": b"old"}
        edited = {"view.rs": b"new"}
        process = Mock()
        process.poll.side_effect = [None, None, None, None, None, 0]
        on_change, on_tick = Mock(), Mock()
        with patch.object(dev.select, "select"), patch.object(dev, "inputs", side_effect=[initial, OSError("save in progress"), edited, edited, {}]):
            dev.watch(on_change, process, initial, {}, on_tick)
        self.assertEqual([call.args[0] for call in on_change.call_args_list], [edited, {}])
        self.assertEqual(on_tick.call_count, 5)

    def test_inputs_skips_directory_entries(self):
        (self.root / "examples/settings/subdir").mkdir(parents=True, exist_ok=True)
        self.names.append("examples/settings/subdir")
        collected = dev.inputs({})
        self.assertNotIn("examples/settings/subdir", collected)
        self.assertEqual(collected, self.fresh())


class WorkspaceMemberCoverageTests(unittest.TestCase):
    def test_every_workspace_member_is_tracked_and_found_with_or_without_git(self):
        manifest = dev.read_toml(dev.ROOT / "Cargo.toml")
        members = manifest["workspace"]["members"]
        self.assertIn("www/app", members)

        git_files = set(dev.files())
        for member in members:
            cargo_toml = f"{member}/Cargo.toml"
            self.assertTrue(dev.tracked(cargo_toml), f"tracked() must include workspace member {cargo_toml}")
            self.assertIn(cargo_toml, git_files, f"files() must include workspace member {cargo_toml}")

        # Non-member web assets under www/ must stay untracked, and secrets under www/app/ stay excluded.
        for ignored in ("www/package.json", "www/index.html", "www/src/main.ts", "www/app/.env", "www/app/dev.key"):
            self.assertFalse(dev.tracked(ignored), f"tracked() must exclude {ignored}")

        # Non-Git fallback walk (used when a build queue syncs source without .git) must include www/app/
        # and every other workspace directory while skipping non-member www/ files.
        with tempfile.TemporaryDirectory() as temp:
            copy_root = Path(temp)
            for rel in (
                "Cargo.toml",
                "Cargo.lock",
                "rust-toolchain.toml",
                ".cargo/config.toml",
                "crates/rune/Cargo.toml",
                "examples/settings/Cargo.toml",
                "themes/opencode/Cargo.toml",
                "www/app/Cargo.toml",
                "www/app/src/main.rs",
                "www/package.json",
                "www/app/target/debug/rune-www",
                "tools/rune-dev-guard/Cargo.toml",
                "scripts/rune-dev",
            ):
                dest = copy_root / rel
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_text("x\n")
            with patch.object(dev, "ROOT", copy_root), patch.object(dev, "EXTERNAL", None):
                walked = set(dev.files())
                collected = dev.inputs({})
            for expected in (
                "Cargo.toml",
                "crates/rune/Cargo.toml",
                "examples/settings/Cargo.toml",
                "themes/opencode/Cargo.toml",
                "www/app/Cargo.toml",
                "www/app/src/main.rs",
            ):
                self.assertIn(expected, walked)
                self.assertIn(expected, collected)
            self.assertNotIn("www/package.json", walked)
            self.assertNotIn("www/package.json", collected)
            self.assertNotIn("www/app/target/debug/rune-www", walked)


class SubmoduleGitlinkTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()

    @staticmethod
    def git(directory, *args):
        dev.subprocess.run(
            ["git", "-c", "core.autocrlf=false", "-c", "user.name=Test", "-c", "user.email=test@example.com", *args],
            cwd=directory,
            capture_output=True,
            check=True,
        )

    def init_repo(self, directory, files):
        directory.mkdir(parents=True, exist_ok=True)
        self.git(directory, "init", "-q")
        for rel, content in files.items():
            path = directory / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content, newline="\n")
        self.git(directory, "add", ".")
        self.git(directory, "commit", "-q", "-m", "init")

    def test_nested_submodule_gitlinks_are_excluded_from_collection(self):
        leaf = self.root / "leaf_origin"
        self.init_repo(leaf, {
            "Cargo.toml": '[package]\nname = "leaf"\n',
            "src/lib.rs": "pub fn leaf() {}\n",
        })

        helper = self.root / "helper_origin"
        self.init_repo(helper, {
            "Cargo.toml": '[package]\nname = "helper"\n[dependencies]\nleaf = { path = "vendor/leaf" }\n',
            "src/lib.rs": "pub fn helper() {}\n",
        })
        self.git(helper, "-c", "protocol.file.allow=always", "submodule", "add", "-q", str(leaf), "vendor/leaf")
        self.git(helper, "commit", "-q", "-m", "add leaf")

        app = self.root / "app"
        self.init_repo(app, {
            "Cargo.toml": '[package]\nname = "app"\n[dependencies]\nhelper = { path = "deps/helper" }\n',
            "src/lib.rs": "pub fn app() {}\n",
        })
        self.git(app, "-c", "protocol.file.allow=always", "submodule", "add", "-q", str(helper), "deps/helper")
        self.git(app, "-c", "protocol.file.allow=always", "submodule", "update", "--init", "--recursive", "-q")
        self.git(app, "commit", "-q", "-m", "add helper")

        # Uninitialized / absent-on-disk 160000 gitlink in the index must also be excluded by mode.
        leaf_sha = dev.subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=leaf, text=True).strip()
        self.git(app, "update-index", "--add", "--cacheinfo", f"160000,{leaf_sha},deps/uninit")

        # Untracked file inside submodule should still be collected; untracked nested git repo must not poison scan.
        (app / "deps/helper/src/extra.rs").write_text("pub fn extra() {}\n", newline="\n")
        untracked_repo = app / "deps/untracked_repo"
        self.init_repo(untracked_repo, {"README.md": "nested\n"})

        layout = dev.external_layout(app / "Cargo.toml")
        with patch.object(dev, "EXTERNAL", layout):
            ext_keys = [p for p in dev.files() if p.startswith("external/")]
            self.assertNotIn("external/deps/helper", ext_keys)
            self.assertNotIn("external/deps/helper/vendor/leaf", ext_keys)
            self.assertNotIn("external/deps/uninit", ext_keys)
            self.assertNotIn("external/deps/untracked_repo", ext_keys)
            for expected in (
                "external/Cargo.toml",
                "external/src/lib.rs",
                "external/deps/helper/Cargo.toml",
                "external/deps/helper/src/lib.rs",
                "external/deps/helper/src/extra.rs",
                "external/deps/helper/vendor/leaf/Cargo.toml",
                "external/deps/helper/vendor/leaf/src/lib.rs",
            ):
                self.assertIn(expected, ext_keys)
            data = dev.inputs({})
            self.assertNotIn("external/deps/helper", data)
            self.assertNotIn("external/deps/helper/vendor/leaf", data)
            self.assertEqual(data["external/src/lib.rs"], b"pub fn app() {}\n")
            self.assertEqual(data["external/deps/helper/src/lib.rs"], b"pub fn helper() {}\n")
            self.assertEqual(data["external/deps/helper/src/extra.rs"], b"pub fn extra() {}\n")
            self.assertEqual(data["external/deps/helper/vendor/leaf/src/lib.rs"], b"pub fn leaf() {}\n")

        # Non-external ROOT listing must exclude 160000 gitlinks and nested repo dirs too.
        with patch.object(dev, "EXTERNAL", None), patch.object(dev, "ROOT", app):
            root_keys = dev.files()
            self.assertNotIn("deps/helper", root_keys)
            self.assertNotIn("deps/uninit", root_keys)
            self.assertNotIn("deps/untracked_repo", root_keys)
            self.assertNotIn("deps/untracked_repo/", root_keys)
            self.assertIn("Cargo.toml", root_keys)
            self.assertIn("src/lib.rs", root_keys)


class ArgumentTests(unittest.TestCase):
    def test_examples_keep_their_old_command_lines(self):
        opts = dev.parse(["settings", "--scene", "session", "--snap-on-patch", "a.png"])
        self.assertEqual((opts.example, opts.app_args), ("settings", ["--scene", "session", "--snap-on-patch", "a.png"]))
        self.assertEqual(dev.parse(["settings", "--", "--port", "1"]).port, 18744, "after -- every flag is the app's")

    def test_external_crates_name_their_patchable_files(self):
        opts = dev.parse(["--manifest-path", "../app/Cargo.toml", "--bin", "app", "--features", "fixture", "--patch", "src/ui/*.rs", "--desk", "--", "--hot-control", "c.json"])
        self.assertEqual((opts.manifest_path, opts.bin, opts.features, opts.patch, opts.desk), (Path("../app/Cargo.toml"), "app", "fixture", ["src/ui/*.rs"], True))
        self.assertEqual(opts.app_args, ["--hot-control", "c.json"])
        for bad in [[], ["settings", "--manifest-path", "x/Cargo.toml"], ["--manifest-path", "x/Cargo.toml"], ["settings", "--patch", "*.rs"]]:
            with self.subTest(bad=bad), self.assertRaises(SystemExit), patch("sys.stderr"):
                dev.parse(bad)

    def test_local_runs_take_the_flag_or_the_environment_but_not_desk(self):
        argv = ["--manifest-path", "app/Cargo.toml", "--patch", "src/view.rs"]
        with patch.dict(os.environ, {}, clear=False):
            os.environ.pop("RUNE_DEV_LOCAL", None)
            self.assertFalse(dev.parse(argv).local)
            self.assertTrue(dev.parse([*argv, "--local"]).local)
            os.environ["RUNE_DEV_LOCAL"] = "1"
            self.assertTrue(dev.parse(argv).local)
        with self.assertRaises(SystemExit), patch("sys.stderr"):
            dev.parse([*argv, "--local", "--desk"])

    def test_builds_leave_the_checkout_for_an_app_and_take_the_jobs_from_the_environment(self):
        app = dev.parse(["--manifest-path", "app/Cargo.toml", "--patch", "src/view.rs", "--local"])
        example = dev.parse(["settings", "--local"])
        with tempfile.TemporaryDirectory() as temp, patch.object(dev, "ROOT", Path(temp) / "rune"), patch.dict(os.environ, {"XDG_CACHE_HOME": temp}, clear=False):
            for name in ["RUNE_DEV_TARGET_DIR", "RUNE_DEV_JOBS", "CARGO_BUILD_JOBS"]:
                os.environ.pop(name, None)
            self.assertEqual(dev.build_env(example)["CARGO_TARGET_DIR"], str(Path(temp) / "rune/target/live-edit-build"))
            self.assertEqual(Path(dev.build_env(app)["CARGO_TARGET_DIR"]).parent, Path(temp) / "rune-dev")
            self.assertEqual(dev.build_env(app)["CARGO_BUILD_JOBS"], "2")
            os.environ.update(RUNE_DEV_TARGET_DIR=str(Path(temp) / "out"), CARGO_BUILD_JOBS="12")
            env = dev.build_env(app)
            self.assertEqual((env["CARGO_TARGET_DIR"], env["CARGO_BUILD_JOBS"]), (str(Path(temp) / "out"), "12"))
            os.environ["RUNE_DEV_JOBS"] = "6"
            self.assertEqual(dev.build_env(example)["CARGO_BUILD_JOBS"], "6")

    def test_a_local_run_rebuilds_after_a_restart_and_returns_the_apps_exit(self):
        with patch.dict(os.environ, {}, clear=False), patch.object(dev, "run", side_effect=[dev.Restart(), dev.Restart(), 3]) as run, patch("sys.stdout", io.StringIO()) as out:
            os.environ.pop("RUNE_DEV_WRAP", None)
            self.assertEqual(dev.local(["--local"]), 3)
        self.assertEqual(run.call_count, 3)
        self.assertEqual(out.getvalue().count("rune-dev: restarting with the new build"), 2)

    def test_a_refused_edit_relaunches_a_local_run_but_a_syntax_error_waits(self):
        def guard(code):
            return patch.object(dev.subprocess, "run", return_value=Mock(returncode=code))
        with guard(0), patch("sys.stdout", io.StringIO()) as out:
            self.assertTrue(dev.guarded("g", "a.rs", "b.rs", "src/view.rs", True))
            self.assertTrue(dev.guarded("g", "a.rs", "b.rs", "src/view.rs", False))
        self.assertEqual(out.getvalue(), "")
        with guard(2), patch("sys.stdout", io.StringIO()):
            self.assertFalse(dev.guarded("g", "a.rs", "b.rs", "src/view.rs", True))
        with guard(3), patch("sys.stdout", io.StringIO()) as out, self.assertRaises(dev.Restart):
            dev.guarded("g", "a.rs", "b.rs", "src/view.rs", True)
        self.assertIn("rune-dev: restart needed (guard): src/view.rs", out.getvalue())
        with guard(3), patch("sys.stdout", io.StringIO()) as out:
            self.assertFalse(dev.guarded("g", "a.rs", "b.rs", "src/view.rs", False))
        self.assertIn("rerun rune-dev", out.getvalue())

    def test_a_local_run_execs_itself_once_under_the_wrap_prefix(self):
        with patch.dict(os.environ, {"RUNE_DEV_WRAP": "lease --kind build --"}, clear=False), patch.object(dev.os, "execvp") as execvp:
            os.environ.pop("RUNE_DEV_WRAPPED", None)
            execvp.side_effect = SystemExit(0)
            with self.assertRaises(SystemExit):
                dev.local(["--local", "--", "a"])
            command = execvp.call_args.args[1]
            self.assertEqual(command[:5], ["lease", "--kind", "build", "--", "python3"])
            self.assertEqual(command[-3:], ["--local", "--", "a"])
            self.assertEqual(os.environ["RUNE_DEV_WRAPPED"], "1")

    def test_remote_arguments_name_the_staged_crate_and_park_the_build_copy(self):
        opts = dev.parse(["--manifest-path", "/w/app/Cargo.toml", "--patch", "src/ui/**/*.rs", "--port", "9", "--", "--fixture", "f.json"])
        with patch.object(dev, "EXTERNAL", dev.External(Path("/w"), "external/app", ["app"], [])):
            self.assertEqual(dev.remote_argv(opts, False), ["--manifest-path", "external/app/Cargo.toml", "--patch", "src/ui/**/*.rs", "--port", "9", "--", "--fixture", "f.json"])
            self.assertEqual(dev.remote_argv(opts, True)[-1], "--desk")
            self.assertNotIn("f.json", dev.remote_argv(opts, True))

    def test_dx_gets_the_app_target_and_an_adhoc_profile(self):
        command = dev.dx_command("dx", 7, "app", "fixture,", "app", dev.PROFILE, [])
        self.assertEqual(command[command.index("--features") + 1], "hot,fixture")
        self.assertEqual(command[command.index("--bin") + 1], "app")
        cargo_args = next(a for a in command if a.startswith("--cargo-args="))
        self.assertIn("--config 'profile.rune-hot.inherits=\"dev\"'", cargo_args)
        self.assertFalse(any(a.startswith("--args") for a in command), "no app arguments: RUNE_HOT enables Rune")
        self.assertFalse(any(a.startswith("--cargo-args") for a in dev.dx_command("dx", 7, "app", "", None, [], ["--hot"])))


class ExternalTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()

    def write(self, name, text=""):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def test_layout_mirrors_path_dependencies_and_their_workspace_files(self):
        self.write("work/Cargo.toml", '[workspace]\nmembers = ["app", "ui"]\n[workspace.dependencies]\nshared = { path = "../shared" }\n')
        self.write("work/Cargo.lock")
        self.write("work/.cargo/config.toml")
        self.write("work/app/Cargo.toml", '[package]\nname = "app"\n[features]\nhot = ["rune/hot"]\n[dependencies]\nui = { path = "../ui" }\nshared.workspace = true\nrune = { git = "https://example.com/rune" }\n[lib]\npath = "src/lib.rs"\n')
        self.write("work/ui/Cargo.toml", '[package]\nname = "ui"\n[target.\'cfg(unix)\'.dev-dependencies]\nleaf = { path = "../../leaf" }\n')
        self.write("shared/Cargo.toml", '[package]\nname = "shared"\n')
        self.write("leaf/Cargo.toml", '[package]\nname = "leaf"\n')
        layout = dev.external_layout(self.root / "work/app/Cargo.toml")
        self.assertEqual(layout.base, self.root)
        self.assertEqual(layout.crate, "external/work/app")
        self.assertEqual(layout.dirs, ["leaf", "shared", "work/app", "work/ui"])
        self.assertEqual(sorted(layout.tops), ["work/.cargo/config.toml", "work/Cargo.lock", "work/Cargo.toml"])
        self.assertEqual(dev.crate_settings(self.root / "work/app", self.root), ("app", False))
        self.write("work/Cargo.toml", '[workspace]\n[profile.rune-hot]\ninherits = "dev"\n')
        self.assertEqual(dev.crate_settings(self.root / "work/app", self.root), ("app", True))
        self.write("work/ui/Cargo.toml", '[package]\nname = "ui"\n')
        with self.assertRaisesRegex(SystemExit, "hot"):
            dev.crate_settings(self.root / "work/ui", self.root)

    def test_dx_names_the_app_by_version_when_a_dependency_shares_its_name(self):
        self.write("work/Cargo.toml", '[workspace]\n[workspace.package]\nversion = "2.0.0"\n')
        self.write("work/app/Cargo.toml", '[package]\nname = "codec"\nversion.workspace = true\n')
        self.write("solo/Cargo.toml", '[package]\nname = "solo"\n')
        self.assertEqual(dev.package_spec(self.root / "work/app", self.root), "codec@2.0.0")
        self.assertEqual(dev.package_spec(self.root / "solo", self.root), "solo")
        self.write("real/cargo", "#!/bin/sh\nprintf '%s\\n' \"$@\"\n")
        (self.root / "real/cargo").chmod(0o755)
        path = dev.cargo_shim(self.root / "bin", "codec", "codec@2.0.0", str(self.root / "real"))
        self.assertEqual(path.split(os.pathsep)[0], str(self.root / "bin"))
        run = lambda *args: dev.subprocess.run(["cargo", *args], env={"PATH": path + os.pathsep + os.defpath}, capture_output=True, text=True, check=True).stdout.split()
        self.assertEqual(run("build", "-p", "codec", "--bin", "codec"), ["build", "-p", "codec@2.0.0", "--bin", "codec"])
        self.assertEqual(run("rustc", "--package=codec", "-pcodec"), ["rustc", "--package=codec@2.0.0", "-pcodec@2.0.0"])
        self.assertEqual(dev.cargo_shim(self.root / "none", "solo", "solo", str(self.root / "real")), str(self.root / "real"))

    def test_external_keys_read_the_original_files(self):
        self.write("app/Cargo.toml", '[package]\nname = "app"\n')
        self.write("app/src/ui/list.rs", "fn view() {}")
        self.write("app/target/debug/app", "binary")
        layout = dev.external_layout(self.root / "app/Cargo.toml")
        self.assertEqual(layout.crate, "external")
        with patch.object(dev, "EXTERNAL", layout):
            keys = dev.files()
            self.assertIn("external/src/ui/list.rs", keys)
            self.assertIn("scripts/rune-dev", keys)
            self.assertFalse(any("target/" in k for k in keys))
            self.assertEqual(dev.source("external/src/ui/list.rs").read_text(), "fn view() {}")
            self.assertEqual(dev.source("scripts/rune-dev"), dev.ROOT / "scripts/rune-dev")
            self.assertEqual(set(dev.inputs({})), {"external/Cargo.toml", "external/src/ui/list.rs"})

    def test_the_mirrored_workspace_lists_only_staged_members(self):
        manifest = ('[workspace]\nresolver = "2"\n# members below\nmembers = [\n  "app",  # the app\n  "crates/*",\n  "tools/[x]",\n]\n'
                    'default-members = ["app", "tools/cli"]\nexclude = ["crates/old"]\n\n[workspace.dependencies]\nui = { path = "crates/ui" }\n')
        self.write("ws/Cargo.toml", manifest)
        self.write("ws/app/Cargo.toml", '[package]\nname = "app"\n[features]\nhot = ["rune/hot"]\n[dependencies]\nui.workspace = true\n')
        self.write("ws/crates/ui/Cargo.toml", '[package]\nname = "ui"\n')
        self.write("ws/crates/old/Cargo.toml", '[package]\nname = "old"\n')
        self.write("ws/crates/other/Cargo.toml", '[package]\nname = "other"\n')
        self.write("ws/tools/cli/Cargo.toml", '[package]\nname = "cli"\n')
        layout = dev.external_layout(self.root / "ws/app/Cargo.toml")
        self.assertEqual(layout.dirs, ["app", "crates/ui"], "unrelated members aren't staged")
        with patch.object(dev, "EXTERNAL", layout):
            data = dev.inputs({})
        # The build Mac has only these: a workspace naming crates/other or tools/cli fails to load.
        self.assertNotIn("external/crates/other/Cargo.toml", data)
        overrides = dev.mirror_overrides(layout.crate, data)
        self.assertEqual(list(overrides), ["external/Cargo.toml"])
        staged = dev.tomllib.loads(overrides["external/Cargo.toml"].decode())
        self.assertEqual(staged["workspace"]["members"], ["app", "crates/ui"])
        self.assertEqual(staged["workspace"]["default-members"], ["app"])
        self.assertEqual(staged["workspace"]["dependencies"], {"ui": {"path": "crates/ui"}})
        self.assertIn("# members below", overrides["external/Cargo.toml"].decode(), "the rest of the file is kept")
        self.write("ws/Cargo.toml", '[workspace]\n')
        self.write("ws/app/Cargo.toml", '[package]\nname = "app"\nworkspace = ".."\n')
        self.assertEqual(dev.workspace_key("external/app", {"external/Cargo.toml": b"[workspace]\n", "external/app/Cargo.toml": b'[package]\nworkspace = ".."\n'}), "external/Cargo.toml")
        self.assertEqual(dev.mirror_overrides("external/app", {"external/app/Cargo.toml": b'[package]\nname = "app"\n'}), {}, "a lone crate is mirrored as is")

    def test_staged_workspace_prunes_members_with_crlf_headers(self):
        for header in ("[workspace]", "  [workspace]  ", "[workspace] # comment"):
            lf = (
                f'{header}\n'
                'resolver = "2"\n'
                'members = [\n'
                '  "app",  # staged\n'
                '  "crates/*",\n'
                '  "other",\n'
                ']\n'
                'default-members = ["app", "other"]\n'
                'exclude = ["crates/old"]\n'
                '\n'
                '[workspace.dependencies]\n'
                'ui = { path = "crates/ui" }\n'
            )
            crlf = lf.replace("\n", "\r\n")
            with self.subTest(header=header):
                lf_out = dev.staged_workspace(lf, ["app", "crates/ui", "crates/old"])
                crlf_out = dev.staged_workspace(crlf, ["app", "crates/ui", "crates/old"])
                self.assertEqual(crlf_out.replace("\r\n", "\n"), lf_out)
                self.assertIn("\r\n", crlf_out)
                parsed = dev.tomllib.loads(crlf_out)
                self.assertEqual(parsed["workspace"]["members"], ["app", "crates/ui"])
                self.assertEqual(parsed["workspace"]["default-members"], ["app"])
                self.assertEqual(parsed["workspace"]["dependencies"], {"ui": {"path": "crates/ui"}})
        # Production mirror_overrides() path decodes raw CRLF bytes without universal-newline translation.
        data = {
            "external/Cargo.toml": b'[workspace]\r\nmembers = ["app", "other"]\r\ndefault-members = ["app", "other"]\r\n',
            "external/app/Cargo.toml": b'[package]\r\nname = "app"\r\n',
        }
        overrides = dev.mirror_overrides("external/app", data)
        self.assertEqual(list(overrides), ["external/Cargo.toml"])
        self.assertEqual(
            overrides["external/Cargo.toml"],
            b'[workspace]\r\nmembers = ["app"]\r\ndefault-members = ["app"]\r\n',
        )

    def test_only_globbed_rust_files_in_the_app_crate_patch(self):
        allowed = dev.patchable("external/work/app", ["src/ui/*.rs", "src/views/**/*.rs"])
        self.assertTrue(allowed("external/work/app/src/ui/list.rs"))
        self.assertTrue(allowed("external/work/app/src/views/a/b/c.rs"))
        for key in ["external/work/app/src/ui/nested/list.rs", "external/work/app/src/ui/icon.svg", "external/work/app/src/main.rs",
                    "external/work/app/Cargo.toml", "external/work/ui/src/ui/list.rs", "external/work/application/src/ui/list.rs",
                    "external/rune/crates/rune/src/runtime.rs"]:
            self.assertFalse(allowed(key), key)

    def test_glob_fallback_matches_full_match_before_python_3_13(self):
        globs = ["src/ui/*.rs", "src/views/**/*.rs", "src/**", "**", "**/*.rs", "*", "crates/*", "a?c", "[ab]*/x", "[!a]*",
                 "src/**/mod.rs", "x.rs", "[!]", "[!]a]", "[]]", "[]a]x", "**/**", "[!a]/x"]
        paths = ["src/ui/list.rs", "src/ui/nested/list.rs", "src/views/c.rs", "src/views/a/b/c.rs", "src", "src/a", "src/a/b",
                 "main.rs", "crates/rune", "crates/rune/src", "abc", "a/c", "b/x", "c/x", "bin", "src/mod.rs", "src/a/mod.rs",
                 "x.rs", "xyrs", "a/x.rs", "[!]", "!", "]", "a", "b", "]x", "ax", "."]
        has_full_match = hasattr(dev.PurePosixPath, "full_match")
        for glob in globs:
            for path in paths:
                fallback = dev.glob_regex(glob).match(dev.posix_str(path)) is not None
                self.assertEqual(fallback, dev.full_match(path, glob), (glob, path))
                if has_full_match:
                    self.assertEqual(fallback, dev.PurePosixPath(path).full_match(glob), (glob, path))
        # Fixed answers from Python 3.13's full_match, so the fallback is checked where it runs.
        for glob, path, expected in [("src/views/**/*.rs", "src/views/c.rs", True), ("src/ui/*.rs", "src/ui/nested/list.rs", False),
                                     ("**", "src", True), ("**", "src/a", True), ("src/**", "src", False), ("src/**", "src/a/b", True),
                                     ("a/**/b", "a/b", True), ("[!a]*", "abc", False), ("[!a]*", "bin", True), ("[!]", "!", False),
                                     ("[!]", "[!]", True), ("[!]a]", "b", True), ("[!]a]", "]", False), ("[]]", "]", True),
                                     ("**", ".", True), ("*", ".", False), ("**/**", ".", True)]:
            self.assertEqual(dev.glob_regex(glob).match(dev.posix_str(path)) is not None, expected, (glob, path))

    def test_mirror_dir_isolates_external_apps_and_packages(self):
        for rel, body in (
            ("alpha/Cargo.toml", '[package]\nname = "alpha"\n'),
            ("beta/Cargo.toml", '[package]\nname = "beta"\n'),
            ("same_a/Cargo.toml", '[package]\nname = "app"\n'),
            ("same_b/Cargo.toml", '[package]\nname = "app"\n'),
            ("ws_a/Cargo.toml", '[workspace]\nmembers = ["app"]\n'),
            ("ws_a/app/Cargo.toml", '[package]\nname = "app"\n'),
            ("ws_b/Cargo.toml", '[workspace]\nmembers = ["app"]\n'),
            ("ws_b/app/Cargo.toml", '[package]\nname = "app"\n'),
            ("virtual/Cargo.toml", '[workspace]\nmembers = ["a", "b"]\n'),
        ):
            self.write(rel, body)
        elsewhere = self.root / "elsewhere"
        elsewhere.mkdir()
        fake_root = self.root / "rune"
        cache = self.root / "cache"
        with patch.object(dev, "ROOT", fake_root), patch.dict(os.environ, {"XDG_CACHE_HOME": str(cache)}, clear=False):
            alpha = dev.external_layout(self.root / "alpha/Cargo.toml")
            beta = dev.external_layout(self.root / "beta/Cargo.toml")
            self.assertEqual((alpha.crate, beta.crate), ("external", "external"))
            alpha_mirror = dev.mirror_dir(alpha.crate, alpha, "alpha", "alpha")
            self.assertNotEqual(alpha_mirror, dev.mirror_dir(beta.crate, beta, "beta", "beta"))

            same_a = dev.external_layout(self.root / "same_a/Cargo.toml")
            same_b = dev.external_layout(self.root / "same_b/Cargo.toml")
            self.assertNotEqual(
                dev.mirror_dir(same_a.crate, same_a, "app", "app"),
                dev.mirror_dir(same_b.crate, same_b, "app", "app"),
            )

            ws_a = dev.external_layout(self.root / "ws_a/app/Cargo.toml")
            ws_b = dev.external_layout(self.root / "ws_b/app/Cargo.toml")
            self.assertEqual((ws_a.crate, ws_b.crate), ("external/app", "external/app"))
            self.assertNotEqual(
                dev.mirror_dir(ws_a.crate, ws_a, "app", "app"),
                dev.mirror_dir(ws_b.crate, ws_b, "app", "app"),
            )

            prev_cwd = os.getcwd()
            try:
                os.chdir(elsewhere)
                alpha_rel = dev.external_layout(Path("../alpha/Cargo.toml"))
            finally:
                os.chdir(prev_cwd)
            self.assertEqual(dev.mirror_dir(alpha_rel.crate, alpha_rel, "alpha", "alpha"), alpha_mirror)

            link = self.root / "alpha-link"
            try:
                os.symlink(self.root / "alpha", link, target_is_directory=True)
            except OSError:
                pass
            else:
                alpha_link = dev.external_layout(link / "Cargo.toml")
                self.assertEqual(dev.mirror_dir(alpha_link.crate, alpha_link, "alpha", "alpha"), alpha_mirror)

            self.assertEqual(dev.mirror_dir(alpha.crate, alpha, None, "alpha"), alpha_mirror)
            self.assertNotEqual(dev.mirror_dir(alpha.crate, alpha, "other", "alpha"), alpha_mirror)

            virt = dev.external_layout(self.root / "virtual/Cargo.toml")
            self.assertNotEqual(
                dev.mirror_dir(virt.crate, virt, "pkg-a", None),
                dev.mirror_dir(virt.crate, virt, "pkg-b", None),
            )

            expected_staged = cache / "rune-dev" / dev.hashlib.sha256(f"{fake_root}\0external/app".encode()).hexdigest()[:12]
            self.assertEqual(dev.mirror_dir("external/app", None, "app", "app"), expected_staged)
            self.assertEqual(dev.mirror_dir("external/app", None, None, "app"), expected_staged)

    def test_local_run_isolates_and_reuses_external_mirrors(self):
        self.write("alpha/Cargo.toml", '[package]\nname = "alpha"\nversion = "0.1.0"\n[features]\nhot = []\n')
        self.write("alpha/src/main.rs", "fn main() {} // alpha\n")
        self.write("alpha/src/alpha_only.rs", "pub fn only() {}\n")
        self.write("beta/Cargo.toml", '[package]\nname = "beta"\nversion = "0.1.0"\n[features]\nhot = []\n')
        self.write("beta/src/main.rs", "fn main() {} // beta\n")
        self.write("dx", "")
        cache = self.root / "cache"
        dx = self.root / "dx"
        fake_root = self.root / "rune"
        launched = []

        def fake_run(cmd, **kwargs):
            if cmd[:2] == ["cargo", "build"]:
                return Mock(returncode=0)
            if cmd[:2] == ["git", "ls-files"]:
                raise dev.subprocess.CalledProcessError(128, cmd)
            raise AssertionError(f"unexpected subprocess.run: {cmd!r}")

        def fake_popen(cmd, **kwargs):
            launched.append((cmd, kwargs))
            return Mock(poll=Mock(return_value=0), returncode=0)

        with patch.object(dev, "ROOT", fake_root), patch.object(dev, "EXTERNAL", None), \
             patch.dict(os.environ, {"XDG_CACHE_HOME": str(cache), "RUNE_DX": str(dx), "PATH": ""}, clear=False), \
             patch.object(dev.subprocess, "run", side_effect=fake_run), \
             patch.object(dev.subprocess, "Popen", side_effect=fake_popen):
            for key in ("RUNE_DEV_TARGET_DIR", "RUNE_DEV_WRAP", "RUNE_DEV_STATE_FILE", "RUNE_DEV_LOCAL"):
                os.environ.pop(key, None)
            self.assertEqual(dev.run(["--local", "--manifest-path", str(self.root / "alpha/Cargo.toml"), "--patch", "src/main.rs", "--port", "18744"]), 0)
            self.assertIsNone(dev.EXTERNAL)
            self.assertEqual(dev.run(["--local", "--manifest-path", str(self.root / "beta/Cargo.toml"), "--patch", "src/main.rs", "--port", "18745"]), 0)
            self.assertIsNone(dev.EXTERNAL)

            alpha_cwd = Path(launched[0][1]["cwd"])
            beta_cwd = Path(launched[1][1]["cwd"])
            self.assertNotEqual(alpha_cwd, beta_cwd)
            self.assertEqual(alpha_cwd.parent.parent, cache / "rune-dev")
            self.assertEqual(beta_cwd.parent.parent, cache / "rune-dev")
            self.assertEqual((alpha_cwd / "src/main.rs").read_text(), "fn main() {} // alpha\n")
            self.assertEqual((alpha_cwd / "src/alpha_only.rs").read_text(), "pub fn only() {}\n")
            self.assertEqual((beta_cwd / "src/main.rs").read_text(), "fn main() {} // beta\n")

            (self.root / "alpha/src/alpha_only.rs").unlink()
            self.assertEqual(dev.run(["--local", "--manifest-path", str(self.root / "alpha/Cargo.toml"), "--patch", "src/main.rs", "--port", "18746"]), 0)
            self.assertEqual(Path(launched[2][1]["cwd"]), alpha_cwd)
            self.assertFalse((alpha_cwd / "src/alpha_only.rs").exists())
            self.assertEqual((alpha_cwd / "src/main.rs").read_text(), "fn main() {} // alpha\n")
            self.assertEqual((beta_cwd / "src/main.rs").read_text(), "fn main() {} // beta\n")

        # Staged run ignores and restores any pre-existing EXTERNAL state.
        staged_root = self.root / "staged"
        self.write("staged/.rune-dev-files.json", json.dumps(["external/Cargo.toml", "external/src/main.rs"]))
        self.write("staged/external/Cargo.toml", '[package]\nname = "staged"\n[features]\nhot = []\n')
        self.write("staged/external/src/main.rs", "fn main() {} // staged\n")
        stale = dev.external_layout(self.root / "alpha/Cargo.toml")
        with patch.object(dev, "ROOT", staged_root), patch.object(dev, "EXTERNAL", stale), \
             patch.dict(os.environ, {"XDG_CACHE_HOME": str(cache), "RUNE_DX": str(dx), "PATH": ""}, clear=False), \
             patch.object(dev.subprocess, "run", side_effect=fake_run), \
             patch.object(dev.subprocess, "Popen", side_effect=fake_popen):
            for key in ("RUNE_DEV_TARGET_DIR", "RUNE_DEV_WRAP", "RUNE_DEV_STATE_FILE", "RUNE_DEV_LOCAL"):
                os.environ.pop(key, None)
            self.assertEqual(dev.run(["--local", "--manifest-path", "external/Cargo.toml", "--patch", "src/main.rs"]), 0)
            self.assertIs(dev.EXTERNAL, stale)
        staged_cwd = Path(launched[3][1]["cwd"])
        expected_staged = cache / "rune-dev" / dev.hashlib.sha256(f"{staged_root}\0external".encode()).hexdigest()[:12]
        self.assertEqual(staged_cwd, expected_staged / "external")
        self.assertEqual((staged_cwd / "src/main.rs").read_text(), "fn main() {} // staged\n")


def ws_frame(opcode, payload, fin=True):
    return dev.frame(opcode, payload, fin)


class DeskTests(unittest.TestCase):
    def test_only_this_process_patch_is_fetched_and_rewritten(self):
        message = {"HotReload": {"jump_table": {"lib": "/build/libserver-patch-1.dylib", "map": {"4294983856": 4295000000}, "aslr_reference": 1, "new_base_address": 2},
                                 "templates": [], "assets": [], "ms_elapsed": 1, "for_pid": 42, "for_build_id": 0}}
        fetched = []
        def fetch(lib):
            fetched.append(lib)
            return Path("/desk/patches/libserver-patch-1.dylib")
        rewritten = json.loads(dev.rewrite_patch(json.dumps(message), 42, fetch))
        self.assertEqual(rewritten["HotReload"]["jump_table"]["lib"], "/desk/patches/libserver-patch-1.dylib")
        self.assertEqual(rewritten["HotReload"]["jump_table"]["map"], message["HotReload"]["jump_table"]["map"])
        self.assertEqual(fetched, ["/build/libserver-patch-1.dylib"])
        for other in [json.dumps(message).replace('"for_pid": 42', '"for_pid": 7'), '"HotPatchStart"', "not json", '{"HotReload": {"jump_table": null, "for_pid": 42}}']:
            self.assertEqual(dev.rewrite_patch(other, 42, fetch), other)
        self.assertEqual(len(fetched), 1)

    def test_a_patch_for_another_base_binary_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            desk = dev.Desk("build", Path(tmp), [], tmp, {})
            desk.remote_exe, desk.sha = "/build/server", "a" * 64
            result = Mock(returncode=0, stdout=b"b" * 64 + b"\nPATCH", stderr=b"")
            with patch.object(dev.subprocess, "run", return_value=result), self.assertRaisesRegex(RuntimeError, "not applying"):
                desk.fetch_patch("/build/libserver-patch-2.dylib")
            result.stdout = b"a" * 64 + b"\nPATCH"
            with patch.object(dev.subprocess, "run", return_value=result) as run:
                local = desk.fetch_patch("/build/libserver-patch-2.dylib")
            self.assertEqual(local.read_bytes(), b"PATCH")
            self.assertEqual(local.name, "libserver-patch-2.dylib")
            self.assertIn("shasum -a 256 /build/server", run.call_args.args[0][-1])

    def test_a_base_for_another_platform_fails_before_copying(self):
        local = {"system": "Darwin", "machine": "arm64"}
        self.assertIsNone(dev.check_base({"system": "Darwin", "machine": "arm64"}, local))
        self.assertIn("x86_64", dev.check_base({"system": "Darwin", "machine": "x86_64"}, local))
        with tempfile.TemporaryDirectory() as tmp, patch.object(dev, "platform_info", return_value=local), patch.object(dev.subprocess, "run") as run, patch("sys.stderr"):
            desk = dev.Desk("build", Path(tmp), [], tmp, {})
            desk.base({"exe": "/build/server", "sha256": "a" * 64, "system": "Linux", "machine": "arm64"})
        self.assertIn("Linux", desk.failed)
        run.assert_not_called()

    def test_a_base_report_behind_pty_bytes_still_starts_the_desk_app(self):
        info = {"exe": "/build/server", "sha256": "a" * 64, "system": "Darwin", "machine": "arm64"}
        for line in [dev.BASE + json.dumps(info) + "\n", "\r\x1b[K" + dev.BASE + json.dumps(info) + "\r\n"]:
            self.assertEqual(dev.base_message(line), info)
        self.assertIsNone(dev.base_message("Compiling app\n"))

    def forwarded(self, behaviour):
        """A stand-in for an `ssh -L` port: accepts, then answers or closes like a missing remote."""
        server = socket.create_server(("127.0.0.1", 0))
        self.addCleanup(server.close)
        def serve():
            while True:
                try:
                    conn, _ = server.accept()
                except OSError:
                    return
                with conn:
                    behaviour(conn)
        threading.Thread(target=serve, daemon=True).start()
        return server.getsockname()[1]

    def test_the_desk_app_waits_for_dx_through_the_tunnel_and_a_dead_tunnel_fails_loudly(self):
        silent = self.forwarded(lambda conn: None)
        self.assertFalse(dev.answers(silent), "ssh accepting a forward isn't dx answering")
        tunnel = Mock(returncode=255)
        tunnel.poll.side_effect = [None, None, 255]
        with self.assertRaisesRegex(RuntimeError, "tunnel to dx exited"):
            dev.wait_forward(silent, tunnel, timeout=30, interval=.01)
        with self.assertRaisesRegex(RuntimeError, "did not answer"):
            dev.wait_forward(silent, Mock(poll=Mock(return_value=None)), timeout=.05, interval=.01)
        calls = []
        def dx(conn):
            calls.append(1)
            if len(calls) > 2:
                conn.recv(1024)
                conn.sendall(b"HTTP/1.1 404 Not Found\r\n\r\n")
        dev.wait_forward(self.forwarded(dx), Mock(poll=Mock(return_value=None)), timeout=30, interval=.01)
        self.assertEqual(len(calls), 3, "the app starts once dx answers, not before")
        self.assertIsNone(dev.tunnel_failure(Mock(poll=Mock(return_value=None))))
        self.assertIn("Rerun", dev.tunnel_failure(Mock(poll=Mock(return_value=1), returncode=1)))

    def test_the_relay_retries_dx_while_the_forward_comes_up(self):
        calls = []
        def dx(conn):
            calls.append(1)
            if len(calls) < 3:
                return  # ssh closing a forward whose remote end isn't listening yet
            dev.read_head(conn)
            conn.sendall(b"HTTP/1.1 101 Switching Protocols\r\n\r\n")
            conn.recv(1)
        relay = dev.PatchRelay(("127.0.0.1", self.forwarded(dx)), lambda lib: lib, interval=.01)
        self.addCleanup(relay.close)
        with socket.create_connection(("127.0.0.1", relay.port), timeout=10) as app:
            app.sendall(b"GET /_dioxus?pid=7 HTTP/1.1\r\nHost: x\r\n\r\n")
            response, _ = dev.read_head(app)
        self.assertIn(b"101", response)
        self.assertEqual(len(calls), 3)

    def test_relay_rewrites_fragmented_patches_and_passes_other_frames(self):
        upstream = socket.create_server(("127.0.0.1", 0))
        self.addCleanup(upstream.close)
        patch_message = json.dumps({"HotReload": {"jump_table": {"lib": "/build/p.dylib", "map": {}}, "for_pid": 42}}).encode()
        long = json.dumps({"FullReloadStart": "x" * 70000}).encode()
        seen = {}
        def dx():
            conn, _ = upstream.accept()
            head, _ = dev.read_head(conn)
            seen["head"] = head
            conn.sendall(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n")
            conn.sendall(ws_frame(9, b"ping") + ws_frame(1, patch_message[:10], False) + ws_frame(0, patch_message[10:]) + ws_frame(1, long))
            fin, op, payload = dev.read_frame(conn.makefile("rb"))
            seen["client"] = (fin, op, payload)
            conn.close()
        server = threading.Thread(target=dx, daemon=True)
        server.start()
        relay = dev.PatchRelay(upstream.getsockname(), lambda lib: Path("/desk/p.dylib"))
        self.addCleanup(relay.close)
        with socket.create_connection(("127.0.0.1", relay.port)) as app:
            app.sendall(b"GET /_dioxus?aslr_reference=1&build_id=0&pid=42 HTTP/1.1\r\nHost: x\r\nSec-WebSocket-Extensions: permessage-deflate\r\n\r\n")
            response, rest = dev.read_head(app)
            self.assertIn(b"101", response)
            data = rest
            def next_frame():
                nonlocal data
                while True:
                    try:
                        frame = dev.read_frame(io.BytesIO(data))
                        size = len(dev.frame(frame[1], frame[2], frame[0]))
                        data = data[size:]
                        return frame
                    except EOFError:
                        chunk = app.recv(65536)
                        if not chunk: raise
                        data += chunk
            frames = [next_frame() for _ in range(3)]
            mask = b"\x01\x02\x03\x04"
            payload = b"pong"
            app.sendall(bytes([0x8a, 0x80 | len(payload)]) + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(payload)))
            server.join(5)
        self.assertNotIn(b"permessage-deflate", seen["head"].lower())
        self.assertEqual(frames[0], (True, 9, b"ping"))
        self.assertEqual(json.loads(frames[1][2])["HotReload"]["jump_table"]["lib"], "/desk/p.dylib")
        self.assertEqual(frames[2], (True, 1, long))
        self.assertEqual(seen["client"], (True, 10, b"pong"), "the app's frames reach dx unchanged")


class BinEntryTouchTests(unittest.TestCase):
    def test_bin_entry_keys_handles_default_custom_and_named_bins(self):
        data = {
            "external/app/Cargo.toml": b'[package]\nname = "app"\ndefault-run = "tool"\n[[bin]]\nname = "custom"\npath = "src/entry.rs"\n',
            "external/app/src/main.rs": b"fn main() {}",
            "external/app/src/entry.rs": b"fn main() {}",
            "external/app/src/bin/tool.rs": b"fn main() {}",
            "external/app/src/bin/worker/main.rs": b"fn main() {}",
        }
        self.assertEqual(dev.bin_entry_keys("external/app", data), ["external/app/src/bin/tool.rs"])
        self.assertEqual(dev.bin_entry_keys("external/app", data, bin_name="custom"), ["external/app/src/entry.rs"])
        self.assertEqual(dev.bin_entry_keys("external/app", data, bin_name="worker"), ["external/app/src/bin/worker/main.rs"])

    def test_touch_bin_entries_preserves_bytes_and_advances_mtime(self):
        with tempfile.TemporaryDirectory() as temp:
            mirror = Path(temp)
            entry = mirror / "external/app/src/main.rs"
            entry.parent.mkdir(parents=True, exist_ok=True)
            entry.write_bytes(b"fn main() {}")
            before_ns = entry.stat().st_mtime_ns
            data = {
                "external/app/Cargo.toml": b'[package]\nname = "app"\n',
                "external/app/src/main.rs": b"fn main() {}",
            }
            touched = dev.touch_bin_entries(mirror, "external/app", data)
            self.assertEqual(touched, [entry])
            self.assertEqual(entry.read_bytes(), b"fn main() {}")
            self.assertGreater(entry.stat().st_mtime_ns, before_ns)


class DevStateHandoffTests(unittest.TestCase):
    def test_handoff_env_request_save_and_cleanup(self):
        with dev.DevStateHandoff(timeout=1.0) as handoff:
            env = handoff.env()
            state_file = Path(env["RUNE_DEV_STATE_FILE"])
            host, port = env["RUNE_DEV_STATE_CONTROL"].rsplit(":", 1)
            self.assertEqual(host, "127.0.0.1")
            self.assertEqual(int(port), handoff.port)
            self.assertTrue(state_file.parent.is_dir())
            # No connected app returns immediately without blocking.
            self.assertFalse(handoff.request_save(timeout=0.5))

            # Connected app receives SAVE\n, writes state_file, and replies OK\n.
            seen = []
            connected = threading.Event()

            def fake_app():
                with socket.create_connection(("127.0.0.1", handoff.port), timeout=2) as sock:
                    connected.set()
                    data = sock.recv(64)
                    seen.append(data)
                    state_file.write_bytes(b"snapshot-bytes")
                    sock.sendall(b"OK\n")

            t = threading.Thread(target=fake_app, daemon=True)
            t.start()
            self.assertTrue(connected.wait(timeout=2))
            # Wait briefly for accept() thread to register the client.
            for _ in range(100):
                with handoff._lock:
                    if handoff._clients:
                        break
                threading.Event().wait(0.01)
            self.assertTrue(handoff.request_save(timeout=2.0))
            t.join(timeout=2)
            self.assertEqual(seen, [b"SAVE\n"])
            self.assertEqual(state_file.read_bytes(), b"snapshot-bytes")
        self.assertFalse(state_file.parent.exists(), "session temp dir must be cleaned up on close")

    def test_handoff_times_out_cleanly_when_client_hangs(self):
        with dev.DevStateHandoff(timeout=0.1) as handoff:
            with socket.create_connection(("127.0.0.1", handoff.port), timeout=2) as sock:
                for _ in range(100):
                    with handoff._lock:
                        if handoff._clients:
                            break
                    threading.Event().wait(0.01)
                # Client never replies; request_save must return False after timeout.
                self.assertFalse(handoff.request_save(timeout=0.05))
                sock.close()

    def test_desk_requests_save_before_stopping_previous_app(self):
        with tempfile.TemporaryDirectory() as temp:
            cache = Path(temp)
            sha1 = dev.hashlib.sha256(b"v1").hexdigest()
            sha2 = dev.hashlib.sha256(b"v2").hexdigest()
            exe1 = cache / sha1[:16] / "app"
            exe2 = cache / sha2[:16] / "app"
            for exe, body in ((exe1, b"v1"), (exe2, b"v2")):
                exe.parent.mkdir(parents=True, exist_ok=True)
                exe.write_bytes(body)
            events = []
            handoff = Mock()
            handoff.request_save.side_effect = lambda: events.append("save")
            desk = dev.Desk("pro", cache, [], cache, {}, handoff=handoff)
            first_proc, second_proc = Mock(pid=101), Mock(pid=102)
            first_proc.poll.return_value = None
            second_proc.poll.return_value = None
            with patch.object(dev, "stop", side_effect=lambda p: events.append(("stop", p.pid))), \
                 patch.object(dev.subprocess, "Popen", side_effect=[first_proc, second_proc]):
                desk.base({"exe": "/remote/app", "sha256": dev.sha256(exe1), **dev.platform_info()})
                desk.base({"exe": "/remote/app", "sha256": dev.sha256(exe2), **dev.platform_info()})
            self.assertEqual(events, ["save", ("stop", 101)])

    def test_local_shares_one_handoff_across_restarts(self):
        seen_handoffs = []
        def fake_run(argv, handoff=None):
            seen_handoffs.append(handoff)
            if len(seen_handoffs) == 1:
                raise dev.Restart()
            return 0
        with patch.dict(os.environ, {}, clear=False):
            os.environ.pop("RUNE_DEV_WRAP", None)
            os.environ.pop("RUNE_DEV_STATE_FILE", None)
            with patch.object(dev, "run", side_effect=fake_run):
                code = dev.local(["settings"])
        self.assertEqual(code, 0)
        self.assertEqual(len(seen_handoffs), 2)
        self.assertIsNotNone(seen_handoffs[0])
        self.assertIs(seen_handoffs[0], seen_handoffs[1])
        self.assertFalse(seen_handoffs[0].state_file.parent.exists())


@unittest.skipUnless(shutil.which("bash"), "bash is required to invoke scripts/rune-hot")
class RuneHotTests(unittest.TestCase):
    SCRIPT = str(Path(__file__).with_name("rune-hot"))

    def run_hot(self, *args):
        return subprocess.run(
            ["bash", self.SCRIPT, *args],
            capture_output=True,
            text=True,
        )

    def test_missing_option_value_exits_two_without_unbound_variable(self):
        cases = [
            ("--manifest", ("--manifest",)),
            ("--patch", ("--patch",)),
            ("--port", ("--port",)),
            ("--patch", ("--manifest", "app/Cargo.toml", "--patch")),
            ("--port", ("--manifest", "app/Cargo.toml", "--port")),
        ]
        for flag, args in cases:
            with self.subTest(args=args):
                res = self.run_hot(*args)
                self.assertEqual(res.returncode, 2)
                self.assertEqual(res.stdout, "")
                self.assertEqual(res.stderr.strip(), f"rune-hot: {flag} requires a value")
                self.assertNotIn("unbound variable", res.stderr)

    def test_empty_manifest_still_reports_required(self):
        res = self.run_hot("--manifest", "")
        self.assertEqual(res.returncode, 2)
        self.assertEqual(res.stdout, "")
        self.assertEqual(res.stderr.strip(), "rune-hot: --manifest is required")
        self.assertNotIn("unbound variable", res.stderr)


if __name__ == "__main__":
    unittest.main()
