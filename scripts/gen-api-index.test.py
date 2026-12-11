#!/usr/bin/env python3
"""Unit and live-repo verification tests for scripts/gen-api-index.py."""

from __future__ import annotations

import contextlib
import importlib.util
import io
import tempfile
import unittest
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPTS_DIR.parent
SPEC = importlib.util.spec_from_file_location("gen_api_index", SCRIPTS_DIR / "gen-api-index.py")
assert SPEC is not None and SPEC.loader is not None
gen_api_index = importlib.util.module_from_spec(SPEC)
import sys
sys.modules["gen_api_index"] = gen_api_index
SPEC.loader.exec_module(gen_api_index)


class GenApiIndexTests(unittest.TestCase):
    def test_repo_check_passes_and_includes_key_methods(self) -> None:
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
        ):
            self.assertIn(expected, doc)

        # Every entry line must have balanced backticks and zero pub(crate) leaks.
        for line in doc.splitlines():
            if line.startswith("- `"):
                self.assertEqual(line.count("`") % 2, 0, f"unbalanced backticks: {line}")
                self.assertNotIn("pub(", line)

    def test_synthetic_repo_parses_explicit_and_all_macros(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            src = root / "crates" / "rune" / "src"
            src.mkdir(parents=True)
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

                    el_setter_pairs! {
                        /// Width in points.
                        [style(set_width)] w / set_w(w: f32) => w;
                    }
                    el_cold_setters! {
                        /// Input change callback.
                        [input_cb0(change)] on_input_change<S>(f: impl Fn(&mut S, &mut Tx) + 'static);
                    }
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
                    app_setters! { @flag
                        /// Float on open.
                        float_on_open => float_on_open;
                    }
                    app_setters! { @set
                        /// Blend in sRGB.
                        srgb_blend(enabled: bool) => runtime.srgb_blend;
                    }
                }

                impl Tx {
                    /// Request a live-only update.
                    pub fn live_only(&mut self) {}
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
            # Missing output fails --check
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(gen_api_index.main(["--check", "--repo", str(root)]), 1)
            # Generate succeeds
            self.assertEqual(gen_api_index.main(["--repo", str(root)]), 0)
            # Check passes immediately
            self.assertEqual(gen_api_index.main(["--check", "--repo", str(root)]), 0)

            content = out_path.read_text(encoding="utf-8")
            self.assertIn("`AppSpec.title: &'static str` — Window title.", content)
            self.assertIn("`AppSpec::new(title: &'static str) -> Self` — Build a default spec.", content)
            self.assertIn("`El::alpha(self, x: f32) -> Self` — Explicit method with `text` link.", content)
            self.assertIn("`El::w(self, w: f32) -> Self` — Width in points.", content)
            self.assertIn("`El::set_w(&mut self, w: f32) -> &mut Self` — `El::w` in place.", content)
            self.assertIn("`El::on_input_change<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self`", content)
            self.assertIn("`El::on_hover_handler(self, handler: TxHandler) -> Self`", content)
            self.assertIn("`El::live_opacity(self, value: impl Into<Binding<f32>>) -> Self`", content)
            self.assertIn("`El::on_wheel<S: 'static>(self, f: impl Fn(&mut S, WheelEvent, &mut Tx) -> bool + 'static) -> Self`", content)
            self.assertIn("`El::on_wheel_any(self, f: impl Fn(WheelEvent, &mut Tx) -> bool + 'static) -> Self`", content)
            self.assertIn("`Cx::press_cursor(&mut self, cursor: Cursor)` — Default cursor for pressable elements, e.g. `Cursor::Pointer`.", content)
            self.assertIn("`Cx::system_dark(&self) -> bool` — Current dark mode.", content)
            self.assertIn("`App::float_on_open(self) -> Self` — Float on open.", content)
            self.assertIn("`App::srgb_blend(self, enabled: bool) -> Self` — Blend in sRGB.", content)
            self.assertIn("`Tx::live_only(&mut self)` — Request a live-only update.", content)

            for absent in ("hidden_crate", "doc_hidden", "set_env", "internal", "test_only_should_not_appear"):
                self.assertNotIn(absent, content)

            # Mutating output fails --check
            out_path.write_text(content + "\nstale\n", encoding="utf-8")
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(gen_api_index.main(["--check", "--repo", str(root)]), 1)


if __name__ == "__main__":
    unittest.main()