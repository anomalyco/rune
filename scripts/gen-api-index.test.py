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
            "`AppSpec.title: Cow<'static, str>`",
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
                '#[cfg(feature = "full-runtime")]\n'
                'mod app;\n'
                '#[cfg(feature = "full-runtime")]\n'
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



class GenKitApiIndexTests(unittest.TestCase):
    def test_kit_repo_check_passes_and_includes_key_items_and_cfg_markers(self) -> None:
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = gen_api_index.main(["--kit", "--check", "--repo", str(REPO_ROOT)])
        self.assertEqual(code, 0, f"stderr={err.getvalue()!r}")
        self.assertEqual(err.getvalue(), "")

        doc = (REPO_ROOT / "docs" / "kit-api-index.md").read_text(encoding="utf-8")
        for expected in (
            "## rune-headless",
            "### rune-headless root re-exports",
            "## rune-kit-core",
            "### rune-kit-core root re-exports",
            "- `pub struct Acts(_)` [crates/rune-headless/src/lib.rs]",
            "- `pub fn Acts::apply(self, e: El, enabled: bool) -> El` [crates/rune-headless/src/lib.rs]",
            "- `pub trait NumberFieldCodec` [crates/rune-headless/src/number_field/codec.rs]",
            "- `fn NumberFieldCodec::commit(&self, text: &str, previous: Option<&str>) -> Option<String>` [crates/rune-headless/src/number_field/codec.rs]",
            "- `pub use controls::Switch` [crates/rune-headless/src/lib.rs]",
            "- `pub struct Kit` [crates/rune-kit-core/src/tokens/kit.rs]",
            "- `pub Kit.dark: bool` [crates/rune-kit-core/src/tokens/kit.rs]",
            "- `pub Kit.extensions: KitExtensions` [crates/rune-kit-core/src/tokens/kit.rs]",
            "- `#[non_exhaustive] pub enum ControlSize` [crates/rune-kit-core/src/lib.rs]",
            "- `ControlSize::Regular` [crates/rune-kit-core/src/lib.rs]",
            "- `pub trait KitExt: Clone + Send + Sync + 'static` [crates/rune-kit-core/src/tokens/ext.rs]",
            '- `pub use ansi_log::AnsiColor` `[cfg(feature = "ansi-log")]` [crates/rune-kit-core/src/lib.rs]',
            '- `pub const SyntaxSessionPool::DEFAULT_MAX_BYTES: usize` `[cfg(feature = "syntax")]` [crates/rune-kit-core/src/syntax/session/pool.rs]',
            '- `pub enum ArrowKeys` `[cfg(feature = "node-graph")]` [crates/rune-headless/src/node_graph/navigation.rs]',
        ):
            self.assertIn(expected, doc)

        for line in doc.splitlines():
            if line.startswith("- `"):
                self.assertEqual(line.count("`") % 2, 0, f"unbalanced backticks: {line}")
                self.assertNotRegex(line, r"\bpub\(")
                self.assertNotRegex(line, r":\d+\]$", f"unexpected volatile line number: {line}")

        for leaked_private in ("ControlsConfig", "Frame", "Glide", "Kind", "Magnitude", "Scale", "Wheel"):
            self.assertNotRegex(doc, rf"`pub (?:const )?(?:fn|struct|enum) {leaked_private}(?:\b|::)")

    def test_kit_synthetic_repo_items_cfgs_exclusions_and_stability(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            hl = root / "crates" / "rune-headless" / "src"
            kit = root / "crates" / "rune-kit-core" / "src"
            hl.mkdir(parents=True)
            (kit / "feat").mkdir(parents=True)
            (kit / "hidden_mod").mkdir(parents=True)
            (kit / "inline_dir").mkdir(parents=True)

            (hl / "lib.rs").write_text(
                """
                pub mod sub;
                #[cfg(test)]
                mod fixture_helper;
                #[doc(hidden)]
                pub mod secret_mod;
                #[cfg(feature = "extras")]
                pub use sub::{Alpha, Beta as BetaAlias, *};

                /// Macro doc.
                #[macro_export]
                macro_rules! my_macro { () => {}; }

                #[non_exhaustive]
                pub struct Widget<T> {
                    pub label: T,
                    pub(crate) internal: u32,
                    #[doc(hidden)]
                    pub hidden_field: bool,
                }

                pub struct Wrapper(pub u32, String, pub(super) bool);
                pub struct Unit;

                #[non_exhaustive]
                pub enum Mode {
                    Idle,
                    Tuple(u8, String),
                    Struct { count: usize, #[cfg(feature = "extras")] tag: &'static str },
                    #[doc(hidden)]
                    HiddenVariant,
                }

                pub unsafe trait Codec: Clone {
                    type Error;
                    const VERSION: u32 = 1;
                    fn encode(&self, #[allow(unused)] mut value: u32) -> Result<Self::Error, ()>;
                }

                pub const LIMIT: usize = 42;
                pub static NAME: &str = "hi";
                pub static mut COUNTER: u32 = 0;
                pub type Callback = fn(u32) -> bool;

                pub const fn helper(mut x: u32, y: &mut u32) -> u32 { x + *y }

                struct PrivateOnly;
                impl PrivateOnly {
                    pub fn leaked_method(&self) {}
                }

                impl<T> Widget<T> {
                    pub fn title(&self) -> &T { &self.label }
                    pub(crate) fn internal_fn(&self) {}
                }

                #[doc(hidden)]
                pub fn hidden_fn() {}

                #[cfg(test)]
                pub fn test_only_fn() {}
                """,
                encoding="utf-8",
            )
            (hl / "sub.rs").write_text("pub struct Alpha;\npub struct Beta;\n", encoding="utf-8")
            (hl / "fixture_helper.rs").write_text("pub fn from_cfg_test_mod() {}\n", encoding="utf-8")
            (hl / "secret_mod.rs").write_text("pub fn from_doc_hidden_mod() {}\n", encoding="utf-8")
            (kit / "lib.rs").write_text(
                '#[cfg(feature = "feat")]\n'
                "pub mod feat;\n"
                "#[cfg(feature = \"outer\")]\n"
                "pub mod inline_dir {\n"
                "    #[cfg(feature = \"inner\")]\n"
                "    pub mod child;\n"
                "}\n",
                encoding="utf-8",
            )
            (kit / "feat" / "mod.rs").write_text(
                '#[cfg(target_arch = "wasm32")]\n'
                "pub const BUF: usize = 1;\n"
                '#[cfg(not(target_arch = "wasm32"))]\n'
                "pub const BUF: usize = 2;\n"
                "pub fn gated() {}\n",
                encoding="utf-8",
            )
            (kit / "inline_dir" / "child.rs").write_text("pub fn nested() {}\n", encoding="utf-8")

            out_path = root / "docs" / "kit-api-index.md"
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                self.assertEqual(gen_api_index.main(["--kit", "--check", "--repo", str(root)]), 1)
            self.assertIn("python3 scripts/gen-api-index.py --kit", err.getvalue())

            self.assertEqual(gen_api_index.main(["--kit", "--repo", str(root)]), 0)
            self.assertEqual(gen_api_index.main(["--kit", "--check", "--repo", str(root)]), 0)
            raw = out_path.read_bytes()
            self.assertNotIn(b"\r\n", raw)
            content = raw.decode("utf-8")

            # CRLF checkout normalization still passes --check.
            out_path.write_bytes(raw.replace(b"\n", b"\r\n"))
            self.assertEqual(gen_api_index.main(["--kit", "--check", "--repo", str(root)]), 0)

            for expected in (
                "- `pub mod sub` [crates/rune-headless/src/lib.rs]",
                "- `#[macro_export] macro_rules! my_macro` [crates/rune-headless/src/lib.rs]",
                "- `#[non_exhaustive] pub struct Widget<T>` [crates/rune-headless/src/lib.rs]",
                "- `pub Widget.label: T` [crates/rune-headless/src/lib.rs]",
                "- `pub fn Widget::title(&self) -> &T` [crates/rune-headless/src/lib.rs]",
                "- `pub struct Wrapper(pub u32, _, _)` [crates/rune-headless/src/lib.rs]",
                "- `pub struct Unit` [crates/rune-headless/src/lib.rs]",
                "- `#[non_exhaustive] pub enum Mode` [crates/rune-headless/src/lib.rs]",
                "- `Mode::Idle` [crates/rune-headless/src/lib.rs]",
                "- `Mode::Tuple(u8, String)` [crates/rune-headless/src/lib.rs]",
                '- `Mode::Struct { count: usize, #[cfg(feature = "extras")] tag: &\'static str }` [crates/rune-headless/src/lib.rs]',
                "- `pub unsafe trait Codec: Clone` [crates/rune-headless/src/lib.rs]",
                "- `type Codec::Error` [crates/rune-headless/src/lib.rs]",
                "- `const Codec::VERSION: u32` [crates/rune-headless/src/lib.rs]",
                "- `fn Codec::encode(&self, value: u32) -> Result<Self::Error, ()>` [crates/rune-headless/src/lib.rs]",
                "- `pub const LIMIT: usize` [crates/rune-headless/src/lib.rs]",
                "- `pub static NAME: &str` [crates/rune-headless/src/lib.rs]",
                "- `pub static mut COUNTER: u32` [crates/rune-headless/src/lib.rs]",
                "- `pub type Callback = fn(u32) -> bool` [crates/rune-headless/src/lib.rs]",
                "- `pub const fn helper(x: u32, y: &mut u32) -> u32` [crates/rune-headless/src/lib.rs]",
                '- `pub use sub::*` `[cfg(feature = "extras")]` [crates/rune-headless/src/lib.rs]',
                '- `pub use sub::Alpha` `[cfg(feature = "extras")]` [crates/rune-headless/src/lib.rs]',
                '- `pub use sub::Beta as BetaAlias` `[cfg(feature = "extras")]` [crates/rune-headless/src/lib.rs]',
                '- `pub const BUF: usize` `[cfg(feature = "feat")]` [crates/rune-kit-core/src/feat/mod.rs]',
                '- `pub fn gated()` `[cfg(feature = "feat")]` [crates/rune-kit-core/src/feat/mod.rs]',
                '- `pub fn nested()` `[cfg(all(feature = "outer", feature = "inner"))]` [crates/rune-kit-core/src/inline_dir/child.rs]',
            ):
                self.assertIn(expected, content)

            for absent in (
                "internal", "hidden_field", "HiddenVariant", "leaked_method", "internal_fn",
                "hidden_fn", "test_only_fn", "from_cfg_test_mod", "from_doc_hidden_mod",
                "secret_mod", "42", '"hi"', "unused",
            ):
                self.assertNotIn(absent, content)

            # Adding blank lines, doc comments, or changing const initializers causes zero diff.
            (hl / "sub.rs").write_text("\n\n/// Updated doc.\npub struct Alpha;\npub struct Beta;\n", encoding="utf-8")
            (hl / "lib.rs").write_text(
                (hl / "lib.rs").read_text(encoding="utf-8").replace("LIMIT: usize = 42", "LIMIT: usize = 99"),
                encoding="utf-8",
            )
            self.assertEqual(gen_api_index.main(["--kit", "--check", "--repo", str(root)]), 0)

            # Changing a public signature fails --check.
            (hl / "lib.rs").write_text(
                (hl / "lib.rs").read_text(encoding="utf-8").replace("pub label: T,", "pub title_text: T,"),
                encoding="utf-8",
            )
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(gen_api_index.main(["--kit", "--check", "--repo", str(root)]), 1)

    def test_kit_excluded_inline_mod_hides_external_children(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            hl = root / "crates" / "rune-headless" / "src"
            for sub in (
                hl / "fixtures" / "helper",
                hl / "hidden_inline",
                hl / "nested_excl" / "inner",
                hl / "orphan_dir",
                hl / "dual",
            ):
                sub.mkdir(parents=True)

            (hl / "lib.rs").write_text(
                "pub mod kept;\n"
                "#[cfg(test)]\n"
                "mod fixtures { mod helper; }\n"
                "#[cfg(test)]\n"
                'mod fixtures_path { #[path = "../stray_fixture.rs"] mod stray; }\n'
                "#[cfg(test)]\n"
                '#[path = "."]\n'
                "mod dot_fixtures { mod dot_helper; }\n"
                "#[doc(hidden)]\n"
                'pub mod hidden_inline { pub mod child; #[path = "../hidden_stray.rs"] pub mod stray; }\n'
                "#[cfg(test)]\n"
                'mod nested_excl { pub mod inner { #[cfg(feature = "extra")] pub mod leaf; } }\n'
                "#[cfg(test)]\n"
                "mod orphan_dir {}\n"
                "#[cfg(test)]\n"
                "mod dual {}\n"
                "#[cfg(not(test))]\n"
                '#[path = "dual/live.rs"]\n'
                "pub mod dual_live;\n",
                encoding="utf-8",
            )
            (hl / "kept.rs").write_text("pub fn kept_item() {}\n", encoding="utf-8")
            (hl / "fixtures" / "helper.rs").write_text(
                'mod deep;\n#[path = "../escaped_fixture.rs"]\nmod escaped;\npub fn leaked_fixture_helper() {}\n',
                encoding="utf-8",
            )
            (hl / "fixtures" / "helper" / "deep.rs").write_text("pub fn leaked_deep_helper() {}\n", encoding="utf-8")
            (hl / "escaped_fixture.rs").write_text("pub fn leaked_escaped_fixture() {}\n", encoding="utf-8")
            (hl / "stray_fixture.rs").write_text("pub fn leaked_stray_fixture() {}\n", encoding="utf-8")
            (hl / "dot_helper.rs").write_text("pub fn leaked_dot_helper() {}\n", encoding="utf-8")
            (hl / "hidden_inline" / "child.rs").write_text("pub fn leaked_hidden_child() {}\n", encoding="utf-8")
            (hl / "hidden_stray.rs").write_text("pub fn leaked_hidden_stray() {}\n", encoding="utf-8")
            (hl / "nested_excl" / "inner" / "leaf.rs").write_text("pub fn leaked_nested_leaf() {}\n", encoding="utf-8")
            (hl / "orphan_dir" / "unused.rs").write_text("pub fn leaked_orphan() {}\n", encoding="utf-8")
            (hl / "dual" / "live.rs").write_text("pub fn kept_dual_live() {}\n", encoding="utf-8")

            content, _ = gen_api_index.generate_kit_index(root)
            self.assertIn("- `pub fn kept_item()` [crates/rune-headless/src/kept.rs]", content)
            self.assertIn('- `pub fn kept_dual_live()` `[cfg(not(test))]` [crates/rune-headless/src/dual/live.rs]', content)
            for absent in (
                "leaked_fixture_helper",
                "leaked_deep_helper",
                "leaked_escaped_fixture",
                "leaked_stray_fixture",
                "leaked_dot_helper",
                "leaked_hidden_child",
                "leaked_hidden_stray",
                "leaked_nested_leaf",
                "leaked_orphan",
            ):
                self.assertNotIn(absent, content)

    def test_kit_live_path_overrides_excluded_mod_subtree(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            hl = root / "crates" / "rune-headless" / "src"
            for sub in (
                hl / "fixtures" / "helper" / "live" / "nested",
                hl / "helper_mod",
            ):
                sub.mkdir(parents=True)

            (hl / "lib.rs").write_text(
                "#[cfg(test)]\n"
                "mod fixtures { mod helper; }\n"
                '#[path = "fixtures/helper/live.rs"]\n'
                "pub mod live;\n"
                "#[cfg(test)]\n"
                "mod helper_mod;\n"
                '#[cfg(feature = "kept")]\n'
                '#[path = "helper_mod/reused.rs"]\n'
                "pub mod reused;\n"
                "#[cfg(test)]\n"
                "mod test_only;\n",
                encoding="utf-8",
            )
            (hl / "fixtures" / "helper.rs").write_text(
                '#[cfg(feature = "leaked")]\n'
                "pub mod live;\n"
                "mod deep;\n"
                "pub fn leaked_helper() {}\n",
                encoding="utf-8",
            )
            (hl / "fixtures" / "helper" / "other.rs").write_text("pub fn leaked_other() {}\n", encoding="utf-8")
            (hl / "fixtures" / "helper" / "deep.rs").write_text("pub fn leaked_deep() {}\n", encoding="utf-8")
            (hl / "fixtures" / "helper" / "test_only_ref.rs").write_text(
                "pub fn leaked_test_only_ref() {}\n", encoding="utf-8"
            )
            (hl / "fixtures" / "helper" / "live.rs").write_text(
                "pub mod child;\n"
                "pub mod nested;\n"
                '#[path = "live_sibling.rs"]\n'
                "pub mod sibling;\n"
                "#[cfg(test)]\n"
                "mod live_unit;\n"
                "pub fn kept_live() {}\n",
                encoding="utf-8",
            )
            (hl / "fixtures" / "helper" / "live" / "child.rs").write_text(
                "pub fn kept_live_child() {}\n", encoding="utf-8"
            )
            (hl / "fixtures" / "helper" / "live" / "nested" / "mod.rs").write_text(
                "pub fn kept_live_nested() {}\n", encoding="utf-8"
            )
            (hl / "fixtures" / "helper" / "live_sibling.rs").write_text(
                "pub fn kept_live_sibling() {}\n", encoding="utf-8"
            )
            (hl / "fixtures" / "helper" / "live" / "live_unit.rs").write_text(
                "pub fn leaked_live_unit() {}\n", encoding="utf-8"
            )
            (hl / "helper_mod.rs").write_text("pub fn leaked_helper_mod() {}\n", encoding="utf-8")
            (hl / "helper_mod" / "unused.rs").write_text("pub fn leaked_helper_mod_unused() {}\n", encoding="utf-8")
            (hl / "helper_mod" / "reused.rs").write_text("pub fn kept_reused() {}\n", encoding="utf-8")
            (hl / "test_only.rs").write_text(
                '#[path = "fixtures/helper/test_only_ref.rs"]\n'
                "pub mod ref_mod;\n",
                encoding="utf-8",
            )

            content, _ = gen_api_index.generate_kit_index(root)
            for expected in (
                "- `pub fn kept_live()` [crates/rune-headless/src/fixtures/helper/live.rs]",
                "- `pub fn kept_live_child()` [crates/rune-headless/src/fixtures/helper/live/child.rs]",
                "- `pub fn kept_live_nested()` [crates/rune-headless/src/fixtures/helper/live/nested/mod.rs]",
                "- `pub fn kept_live_sibling()` [crates/rune-headless/src/fixtures/helper/live_sibling.rs]",
                '- `pub fn kept_reused()` `[cfg(feature = "kept")]` [crates/rune-headless/src/helper_mod/reused.rs]',
            ):
                self.assertIn(expected, content)
            for absent in (
                "leaked_helper",
                "leaked_other",
                "leaked_deep",
                "leaked_test_only_ref",
                "leaked_live_unit",
                "leaked_helper_mod",
                "leaked_helper_mod_unused",
                'feature = "leaked"',
            ):
                self.assertNotIn(absent, content)

    def test_kit_path_attr_inside_inline_mod_resolves_dir_and_cfgs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            hl = root / "crates" / "rune-headless" / "src"
            for sub in (
                hl / "inner" / "bar",
                hl / "a" / "b",
                hl / "alt_dir",
                hl / "outer" / "sub",
                hl / "dm" / "sub",
            ):
                sub.mkdir(parents=True)

            (hl / "lib.rs").write_text(
                "pub mod bar;\n"
                "pub mod outer;\n"
                "#[cfg(foo)]\n"
                'mod inner { #[path = "bar.rs"] pub mod bar; }\n'
                '#[cfg(feature = "outer")]\n'
                'mod a { #[cfg(feature = "inner")] mod b { #[path = "c.rs"] pub mod c; } }\n'
                '#[cfg(feature = "alt")]\n'
                '#[path = "alt_dir"]\n'
                'mod renamed { #[path = "leaf.rs"] pub mod leaf; }\n'
                '#[cfg(feature = "dirmod")]\n'
                'mod dm { #[path = "sub/mod.rs"] pub mod sub; }\n',
                encoding="utf-8",
            )
            (hl / "bar.rs").write_text("pub fn root_bar() {}\n", encoding="utf-8")
            (hl / "inner" / "bar.rs").write_text("pub mod baz;\npub fn from_inner_bar() {}\n", encoding="utf-8")
            (hl / "inner" / "bar" / "baz.rs").write_text("pub fn from_bar_baz() {}\n", encoding="utf-8")
            (hl / "a" / "b" / "c.rs").write_text("pub fn from_nested_c() {}\n", encoding="utf-8")
            (hl / "alt_dir" / "leaf.rs").write_text("pub fn from_alt_leaf() {}\n", encoding="utf-8")
            (hl / "outer.rs").write_text(
                '#[cfg(feature = "top")]\n'
                '#[path = "sibling.rs"]\n'
                "pub mod sibling;\n"
                '#[cfg(feature = "nested")]\n'
                'mod sub { #[path = "item.rs"] pub mod item; }\n',
                encoding="utf-8",
            )
            (hl / "sibling.rs").write_text("pub fn from_sibling() {}\n", encoding="utf-8")
            (hl / "outer" / "sub" / "item.rs").write_text("pub fn from_outer_sub_item() {}\n", encoding="utf-8")
            (hl / "dm" / "sub" / "mod.rs").write_text("pub fn from_dm_mod() {}\n", encoding="utf-8")
            (hl / "dm" / "sub" / "child.rs").write_text("pub fn from_dm_child() {}\n", encoding="utf-8")

            content, _ = gen_api_index.generate_kit_index(root)
            for expected in (
                "- `pub fn root_bar()` [crates/rune-headless/src/bar.rs]",
                "- `pub fn from_inner_bar()` `[cfg(foo)]` [crates/rune-headless/src/inner/bar.rs]",
                "- `pub fn from_bar_baz()` `[cfg(foo)]` [crates/rune-headless/src/inner/bar/baz.rs]",
                '- `pub fn from_nested_c()` `[cfg(all(feature = "outer", feature = "inner"))]` [crates/rune-headless/src/a/b/c.rs]',
                '- `pub fn from_alt_leaf()` `[cfg(feature = "alt")]` [crates/rune-headless/src/alt_dir/leaf.rs]',
                '- `pub fn from_sibling()` `[cfg(feature = "top")]` [crates/rune-headless/src/sibling.rs]',
                '- `pub fn from_outer_sub_item()` `[cfg(feature = "nested")]` [crates/rune-headless/src/outer/sub/item.rs]',
                '- `pub fn from_dm_mod()` `[cfg(feature = "dirmod")]` [crates/rune-headless/src/dm/sub/mod.rs]',
                '- `pub fn from_dm_child()` `[cfg(feature = "dirmod")]` [crates/rune-headless/src/dm/sub/child.rs]',
            ):
                self.assertIn(expected, content)

    def test_kit_generic_commas_in_tuple_structs_enum_variants_and_splitter(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            hl = root / "crates" / "rune-headless" / "src"
            hl.mkdir(parents=True)
            (hl / "lib.rs").write_text(
                """
                pub struct Pair(pub Result<A, B>);
                pub struct Multi(pub Result<A, B>, pub Option<Vec<u8>>, Result<C, D>);
                pub struct HiddenGeneric(pub(crate) Result<A, B>);
                pub struct Complex(
                    pub Box<dyn Fn(u8, u16) -> Result<A, B>>,
                    pub [u8; 1 << 4],
                    pub Result<<T as Trait>::Item, E>,
                );
                pub struct WithConst(pub ConstShift<{ 1 << 4 }>, pub ConstShift<{ 8 >> 1 }>);
                pub enum Events {
                    Pair(Result<A, B>, Option<C>),
                    Map { m: HashMap<String, Vec<u8>>, #[cfg(feature = "x")] r: Result<A, B> },
                }
                """,
                encoding="utf-8",
            )
            content, _ = gen_api_index.generate_kit_index(root)
            for expected in (
                "- `pub struct Pair(pub Result<A, B>)` [crates/rune-headless/src/lib.rs]",
                "- `pub struct Multi(pub Result<A, B>, pub Option<Vec<u8>>, _)` [crates/rune-headless/src/lib.rs]",
                "- `pub struct HiddenGeneric(_)` [crates/rune-headless/src/lib.rs]",
                "- `pub struct Complex(pub Box<dyn Fn(u8, u16) -> Result<A, B>>, pub [u8; 1 <<4], pub Result<<T as Trait>::Item, E>)` [crates/rune-headless/src/lib.rs]",
                "- `pub struct WithConst(pub ConstShift<{1 <<4}>, pub ConstShift<{8>> 1}>)` [crates/rune-headless/src/lib.rs]",
                "- `Events::Pair(Result<A, B>, Option<C>)` [crates/rune-headless/src/lib.rs]",
                '- `Events::Map { m: HashMap<String, Vec<u8>>, #[cfg(feature = "x")] r: Result<A, B> }` [crates/rune-headless/src/lib.rs]',
            ):
                self.assertIn(expected, content)

        def split_rendered(src: str) -> list[str]:
            return ["".join(t.text for t in part) for part in gen_api_index.split_top_commas(gen_api_index.tokenize(src))]

        self.assertEqual(
            split_rendered("a << 1, b >> 2, c <= d, e >= f, g -> h, i => j"),
            ["a<<1", "b>>2", "c<=d", "e>=f", "g->h", "i=>j"],
        )
        self.assertEqual(
            split_rendered("Result<A, B>, Vec<Option<C>>, Result<<T as Tr>::Item, E>"),
            ["Result<A,B>", "Vec<Option<C>>", "Result<<TasTr>::Item,E>"],
        )
        self.assertEqual(split_rendered("a < 1, b"), ["a<1", "b"])


    def test_json_index_includes_a11y_semantics(self) -> None:
        import json

        raw, _ = gen_api_index.generate_index_json(REPO_ROOT)
        data = json.loads(raw)
        self.assertEqual(data["schema"], 1)
        el_by_name = {entry["name"]: entry for entry in data["types"]["El"] if entry["kind"] != "field"}
        self.assertEqual(el_by_name["label"]["a11y"], {"sets_name": True})
        self.assertEqual(el_by_name["a11y_hidden"]["a11y"], {"hides": True})
        self.assertEqual(el_by_name["on_press"]["a11y"], {"pressable": True, "default_role": "button"})
        self.assertEqual(el_by_name["role"]["a11y"], {"sets_role": True, "role_from_arg": 0})
        self.assertEqual(data["kit_components"]["IconButton"]["name_methods"], ["label", "help"])
        self.assertTrue(data["kit_components"]["CopyButton"]["self_named"])

        kit_raw, _ = gen_api_index.generate_kit_index_json(REPO_ROOT)
        kit_data = json.loads(kit_raw)
        self.assertEqual(kit_data["schema"], 1)
        self.assertIn("rune-kit-core", kit_data["crates"])
        self.assertIn("IconButton", kit_data["components_a11y"])


if __name__ == "__main__":
    unittest.main()