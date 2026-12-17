#!/usr/bin/env python3
"""Unit and live-repo verification tests for scripts/gen-api-index.py."""

from __future__ import annotations

import contextlib
import importlib.util
import io
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPTS_DIR.parent
SPEC = importlib.util.spec_from_file_location("gen_api_index", SCRIPTS_DIR / "gen-api-index.py")
assert SPEC is not None and SPEC.loader is not None
gen_api_index = importlib.util.module_from_spec(SPEC)
sys.modules["gen_api_index"] = gen_api_index
SPEC.loader.exec_module(gen_api_index)


class GenApiIndexTests(unittest.TestCase):
    def test_repo_check_passes_and_includes_key_methods_and_cfg_markers(self) -> None:
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = gen_api_index.main(["--check", "--repo", str(REPO_ROOT)])
        self.assertEqual(code, 0, f"stderr={err.getvalue()!r}")
        self.assertEqual(err.getvalue(), "")

        doc = (REPO_ROOT / "docs" / "api-index.md").read_text(encoding="utf-8")
        for expected in (
            "`El::on_input_change<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self`",
            "`Cx::press_cursor(&mut self, cursor: Cursor)`",
            "`El::anchored(self, key: impl Into<String>, side: Side, align: Align, gap: f32) -> Self`",
            "`El::box_shadow(self, s: Shadow) -> Self`",
            "`El::shadow(self, y: f32, blur: f32, color: Color) -> Self`",
            "`El::live_opacity(self, value: impl Into<Binding<f32>>) -> Self`",
            "`El::on_wheel<S: 'static>(self, f: impl Fn(&mut S, WheelEvent, &mut Tx) -> bool + 'static) -> Self`",
            "`El::on_hover_handler(self, handler: TxHandler) -> Self`",
            "`El::w(self, w: f32) -> Self`",
            "`El::set_w(&mut self, w: f32) -> &mut Self`",
            "`App::new_with(spec: AppSpec<S>, init: impl FnOnce() -> S + 'static) -> Self`",
            "`AppSpec::new(",
            "`AppSpec.title: &'static str`",
            "`Tx::live_only(&mut self)`",
            '`Tx::requested(&self) -> Requested<\'_>` `[cfg(feature = "test-support")]`',
            '`Tx::at(clock: f64) -> Tx` `[cfg(feature = "test-support")]`',
            '`El::video(self, video: &(impl rune_core::hosted_surface::AsHostedVideo + ? Sized), fit: SurfaceFit) -> Self` `[cfg(feature = "media")]`',
            '`El::native_surface(self, surface: &(impl rune_core::hosted_surface::AsHostedSurface + ? Sized), fit: SurfaceFit) -> Self` `[cfg(feature = "media")]`',
            "`App::try_run(self) -> Result<(), String>` —",
            "`App::try_run_report(self) -> Result<Option<&'static HeadlessRun>, String>` —",
        ):
            self.assertIn(expected, doc)

        # Every entry line must have balanced backticks and zero pub(crate) leaks.
        for line in doc.splitlines():
            if line.startswith("- `"):
                self.assertEqual(line.count("`") % 2, 0, f"unbalanced backticks: {line}")
                self.assertNotIn("pub(", line)

    def test_synthetic_repo_parses_explicit_macros_and_cfg_gates(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            src = root / "crates" / "rune" / "src"
            (src / "tx").mkdir(parents=True)
            (src / "tx.rs").write_text(
                """
                #[cfg(any(test, feature = "test-support"))]
                mod test_support;

                impl Tx {
                    /// Request a live-only update.
                    pub fn live_only(&mut self) {}
                }
                """,
                encoding="utf-8",
            )
            (src / "tx" / "test_support.rs").write_text(
                """
                impl Tx {
                    /// Inspect requests.
                    pub fn requested(&self) -> bool { false }
                }
                """,
                encoding="utf-8",
            )
            (src / "sample.rs").write_text(
                """
                pub struct AppSpec<S: 'static> {
                    /// Window title.
                    pub title: &'static str,
                    pub(crate) internal: u32,
                }

                impl<S: 'static> AppSpec<S> {
                    /// Build a default spec.
                    pub fn new(title: &'static str) -> Self { todo!() }
                }

                impl El {
                    /// Explicit method with [`text`](crate::text()) link.
                    pub fn alpha(mut self, x: f32) -> Self { self }
                    pub(crate) fn hidden_crate(self) -> Self { self }
                    #[doc(hidden)]
                    pub fn doc_hidden(self) -> Self { self }

                    /// Feature-gated method.
                    #[cfg(feature = "media")]
                    pub fn media_only(self) -> Self { self }

                    el_setter_pairs! {
                        /// Width in points.
                        [style(set_width)] w / set_w(w: f32) => w;
                    }
                    el_cold_setters! {
                        /// Input change callback.
                        [input_cb0(change)] on_input_change<S>(f: impl Fn(&mut S, &mut Tx) + 'static);
                    }
                    #[cfg(feature = "extra")]
                    el_handler_setters! {
                        /// Pre-erased hover handler.
                        [handlers] on_hover_handler(handler: TxHandler) => on_hover;
                    }
                    live_binding_setters! {
                        /// Live opacity binding.
                        live_opacity(f32 => Opacity);
                    }
                    canvas_handlers! {
                        /// Wheel events.
                        state on_wheel -> on_wheel: WheelEvent;
                        any on_wheel_any -> on_wheel: WheelEvent;
                    }
                }

                #[cfg(target_arch = "wasm32")]
                impl El {
                    /// Web-only helper.
                    pub fn wasm_only(self) -> Self { self }
                }

                #[cfg(feature = "hot")]
                mod inline_hot {
                    impl El {
                        /// Hot-reload helper.
                        pub fn hot_helper(self) -> Self { self }
                    }
                }

                impl<S> Cx<S> {
                    cx_core_forwarders! { @mut
                        pub(crate) fn set_env(env: Env);
                        /// Default cursor for pressable elements, e.g. `Cursor::Pointer`.
                        pub fn press_cursor(cursor: crate::el::Cursor);
                    }
                    cx_core_forwarders! { @ref
                        /// Current dark mode.
                        pub fn system_dark() -> bool;
                    }
                }

                impl<S: 'static> App<S> {
                    /// Cross-platform entry point split across exhaustive cfg arms.
                    #[cfg(target_arch = "wasm32")]
                    pub fn try_run(self) -> Result<(), String> { Ok(()) }
                    #[cfg(not(target_arch = "wasm32"))]
                    pub fn try_run(self) -> Result<(), String> { Ok(()) }

                    app_setters! { @flag
                        /// Float on open.
                        float_on_open => float_on_open;
                    }
                    app_setters! { @set
                        /// Blend in sRGB.
                        srgb_blend(enabled: bool) => runtime.srgb_blend;
                    }
                }

                #[cfg(test)]
                mod tests {
                    impl El {
                        pub fn test_only_should_not_appear(self) -> Self { self }
                    }
                }
                """,
                encoding="utf-8",
            )

            out_path = root / "docs" / "api-index.md"
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                self.assertEqual(gen_api_index.main(["--check", "--repo", str(root)]), 1)
            self.assertIn("python3 scripts/gen-api-index.py", err.getvalue())

            self.assertEqual(gen_api_index.main(["--repo", str(root)]), 0)
            self.assertEqual(gen_api_index.main(["--check", "--repo", str(root)]), 0)

            content = out_path.read_text(encoding="utf-8")
            self.assertIn("`AppSpec.title: &'static str` — Window title.", content)
            self.assertIn("`AppSpec::new(title: &'static str) -> Self` — Build a default spec.", content)
            self.assertIn("`El::alpha(self, x: f32) -> Self` — Explicit method with `text` link.", content)
            self.assertIn("`El::w(self, w: f32) -> Self` — Width in points.", content)
            self.assertIn("`El::set_w(&mut self, w: f32) -> &mut Self` — `El::w` in place.", content)
            self.assertIn("`El::on_input_change<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self`", content)
            self.assertIn('`El::on_hover_handler(self, handler: TxHandler) -> Self` `[cfg(feature = "extra")]`', content)
            self.assertIn('`El::media_only(self) -> Self` `[cfg(feature = "media")]`', content)
            self.assertIn('`El::wasm_only(self) -> Self` `[cfg(target_arch = "wasm32")]`', content)
            self.assertIn('`El::hot_helper(self) -> Self` `[cfg(feature = "hot")]`', content)
            self.assertIn("`El::live_opacity(self, value: impl Into<Binding<f32>>) -> Self`", content)
            self.assertIn("`El::on_wheel<S: 'static>(self, f: impl Fn(&mut S, WheelEvent, &mut Tx) -> bool + 'static) -> Self`", content)
            self.assertIn("`El::on_wheel_any(self, f: impl Fn(WheelEvent, &mut Tx) -> bool + 'static) -> Self`", content)
            self.assertIn("`Cx::press_cursor(&mut self, cursor: Cursor)` — Default cursor for pressable elements, e.g. `Cursor::Pointer`.", content)
            self.assertIn("`Cx::system_dark(&self) -> bool` — Current dark mode.", content)
            self.assertIn("`App::try_run(self) -> Result<(), String>` — Cross-platform entry point split across exhaustive cfg arms.", content)
            self.assertIn("`App::float_on_open(self) -> Self` — Float on open.", content)
            self.assertIn("`App::srgb_blend(self, enabled: bool) -> Self` — Blend in sRGB.", content)
            self.assertIn("`Tx::live_only(&mut self)` — Request a live-only update.", content)
            self.assertIn('`Tx::requested(&self) -> bool` `[cfg(feature = "test-support")]` — Inspect requests.', content)

            for absent in ("hidden_crate", "doc_hidden", "set_env", "internal", "test_only_should_not_appear"):
                self.assertNotIn(absent, content)

            out_path.write_text(content + "\nstale\n", encoding="utf-8")
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(gen_api_index.main(["--check", "--repo", str(root)]), 1)


    def test_synthetic_repo_scans_rune_el_when_present(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            rune_src = root / "crates" / "rune" / "src"
            rune_el_src = root / "crates" / "rune-el" / "src"
            rune_src.mkdir(parents=True)
            (rune_src / "lib.rs").write_text(
                "impl El {\n    /// Stays in rune.\n    pub fn in_rune(self) -> Self { self }\n}\n",
                encoding="utf-8",
            )
            without_el, _ = gen_api_index.generate_index(root)
            self.assertIn("El::in_rune", without_el)
            self.assertNotIn("El::in_rune_el", without_el)

            (rune_el_src / "sub").mkdir(parents=True)
            (rune_el_src / "lib.rs").write_text(
                '#[cfg(feature = "extra")]\nmod sub;\nimpl El {\n    /// Moved to rune-el.\n    pub fn in_rune_el(self) -> Self { self }\n}\n',
                encoding="utf-8",
            )
            (rune_el_src / "sub.rs").write_text(
                "impl Tx {\n    /// Gated in rune-el.\n    pub fn gated_el(&mut self) {}\n}\n",
                encoding="utf-8",
            )
            (rune_el_src / "foo_tests.rs").write_text(
                "impl El { pub fn ignored_test_el(self) -> Self { self } }\n",
                encoding="utf-8",
            )
            with_el, _ = gen_api_index.generate_index(root)
            self.assertIn("`El::in_rune(self) -> Self` — Stays in rune. [crates/rune/src/lib.rs:3]", with_el)
            self.assertIn("`El::in_rune_el(self) -> Self` — Moved to rune-el. [crates/rune-el/src/lib.rs:5]", with_el)
            self.assertIn('`Tx::gated_el(&mut self)` `[cfg(feature = "extra")]` — Gated in rune-el. [crates/rune-el/src/sub.rs:3]', with_el)
            self.assertNotIn("ignored_test_el", with_el)

    def test_collect_mod_cfgs_omits_full_runtime_gate_but_keeps_other_cfgs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            rune_src = root / "crates" / "rune" / "src"
            rune_src.mkdir(parents=True)
            (rune_src / "lib.rs").write_text(
                '#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]\n'
                'mod app;\n'
                '#[cfg(not(all(feature = "flat-core", not(feature = "full-runtime"))))]\n'
                '#[cfg(feature = "devtools")]\n'
                'mod playground;\n'
                '#[cfg(all(feature = "flat-core", not(feature = "full-runtime")))]\n'
                'mod flat_core;\n',
                encoding="utf-8",
            )
            (rune_src / "playground.rs").write_text(
                "impl App {\n    /// Keeps devtools tag.\n    pub fn pg(self) {}\n}\n",
                encoding="utf-8",
            )
            (rune_src / "flat_core.rs").write_text(
                "pub struct AppSpec { pub title: &'static str }\n",
                encoding="utf-8",
            )
            (rune_src / "app.rs").write_text(
                "pub struct AppSpec { pub title: &'static str }\n"
                "impl App {\n    /// Always indexed without full-runtime tag.\n    pub fn run(self) {}\n}\n",
                encoding="utf-8",
            )
            rendered, _ = gen_api_index.generate_index(root)
            self.assertIn("`App::run(self)` — Always indexed without full-runtime tag. [crates/rune/src/app.rs:4]", rendered)
            self.assertIn('`App::pg(self)` `[cfg(feature = "devtools")]` — Keeps devtools tag. [crates/rune/src/playground.rs:3]', rendered)
            self.assertIn("`AppSpec.title: &'static str` [crates/rune/src/app.rs:1]", rendered)
            self.assertNotIn("flat-core", rendered)


if __name__ == "__main__":
    unittest.main()