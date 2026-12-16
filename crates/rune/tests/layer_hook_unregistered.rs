//! Isolated subprocess integration test for lazy `LAYER_EFFECTS_HOOK` registration.
//!
//! Because `LAYER_EFFECTS_HOOK` is a process-wide `OnceLock`, each scenario executes in its own
//! fresh child process of this test binary starting from `layer_effects_registered() == false`:
//! 1. Flat, non-interactive `App` keeps `layer_effects_registered() == false` so Thin LTO can
//!    dead-strip the offscreen layer pipeline from static apps.
//! 2. Each of the 9 `El::effect_*` sibling setters (without `El::effect`) independently flips
//!    `layer_effects_registered()` from `false` to `true` and emits balanced
//!    `Kind::Layer` / `Kind::LayerEnd` pairs under `.dim(0.5)`.
//! 3. A press-toggled container mount and unmount (using only default `Commit::Animate` and
//!    `Transition::opacity()`, with no explicit opacity/blur/effect modifiers) independently
//!    registers `LAYER_EFFECTS_HOOK` and emits balanced `Kind::Layer` / `Kind::LayerEnd` pairs
//!    mid-fade on both enter and exit.
//! 4. Focusing a `text_input` inside a plain `scroll` viewport (with zero `effect*` or
//!    `on_press` modifiers) mounts a focus-gated two-child row mid-fade via click and `Tx::focus`
//!    and runs `Renderer::prepare_ui` without panicking.
//! 5. Direct mutable pointer, hover, long-press, secondary-press, keyboard, text-input, focus,
//!    paste, selectable-text, virtual-rows, and custom native menu entry points each independently
//!    register `LAYER_EFFECTS_HOOK` from an unregistered process.

#![cfg(not(target_arch = "wasm32"))]

use std::process::Command;

use rune::render::{Gpu, OFFSCREEN_FORMAT};
use rune::{
    App, AppSpec, BackGestureHandler, Color, Cx, El, Env, ErasedMenuItem, MenuActionHandler,
    MenuItem, PasteHandler, PointerLockHandler, Runtime, ScrollSpec, SecretEditLens, SecretInput,
    TextEdit, TextStyle, Tx, col, el, row, text, text_input,
};
use rune_render::layers::layer_effects_registered;
use rune_render::{Kind, Renderer};

const CHILD_ENV: &str = "RUNE_LAYER_HOOK_CASE";

fn layer_counts(instances: &[rune_render::Instance]) -> (usize, usize) {
    let mut opens = 0usize;
    let mut closes = 0usize;
    let mut depth = 0isize;
    for inst in instances {
        match inst.kind() {
            Some(Kind::Layer) => {
                opens += 1;
                depth += 1;
            }
            Some(Kind::LayerEnd) => {
                closes += 1;
                depth -= 1;
                assert!(depth >= 0, "Kind::LayerEnd without matching Kind::Layer");
            }
            _ => {}
        }
    }
    assert_eq!(depth, 0, "unbalanced Kind::Layer ({opens}) / Kind::LayerEnd ({closes})");
    (opens, closes)
}

fn flat_view(_: &(), _: &mut Cx<()>) -> El {
    col()
        .size(240.0, 120.0)
        .child(el().key("swatch").size(80.0, 24.0).fill(Color::WHITE))
        .child(text("flat"))
}

struct EffectCase {
    build: fn(El) -> El,
}

fn effect_case_view(state: &EffectCase, _: &mut Cx<EffectCase>) -> El {
    col()
        .size(240.0, 120.0)
        .child((state.build)(el().key("slot").size(120.0, 60.0)).dim(0.5))
}

struct ToggleApp {
    show: bool,
}

fn toggle_view(state: &ToggleApp, _: &mut Cx<ToggleApp>) -> El {
    let mut root = col().size(240.0, 160.0).child(
        el().key("toggle")
            .size(80.0, 32.0)
            .fill(Color::WHITE)
            .on_press(|s: &mut ToggleApp| s.show = !s.show),
    );
    if state.show {
        root = root.child(
            col()
                .key("panel")
                .size(160.0, 60.0)
                .child(el().key("child-a").size(60.0, 24.0).fill(Color::WHITE))
                .child(el().key("child-b").size(60.0, 24.0).fill(Color::BLACK)),
        );
    }
    root
}

#[derive(Default)]
struct FieldScrollApp {
    edit: TextEdit,
}

fn field_scroll_view(state: &FieldScrollApp, _: &mut Cx<FieldScrollApp>) -> El {
    let mut list = col()
        .size(240.0, 160.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(
            text_input(&state.edit, TextStyle::new(14.0, 400.0))
                .key("field")
                .size(200.0, 32.0)
                .on_edit(|s: &mut FieldScrollApp| &mut s.edit),
        );
    if state.edit.focused {
        list = list.child(
            row()
                .key("focus-actions")
                .size(200.0, 32.0)
                .child(el().key("badge-a").size(60.0, 24.0).fill(Color::WHITE))
                .child(el().key("badge-b").size(60.0, 24.0).fill(Color::BLACK)),
        );
    }
    list
}

fn prepare_ui_if_gpu<S: 'static>(
    gpu: Option<&Gpu>,
    renderer: Option<&mut Renderer>,
    rt: &mut Runtime<S>,
    size: (u32, u32),
) {
    if let (Some(gpu), Some(renderer)) = (gpu, renderer) {
        let paint = rt.paint_buffers_mut();
        renderer.prepare_ui(&gpu.device, &gpu.queue, paint.atlas, paint.instances, size);
    }
}

fn run_flat_case() {
    let mut flat_rt = App::new(AppSpec::new("Flat", (240.0, 120.0), || (), flat_view))
        .headless_runtime((240.0, 120.0), Env::new(true, 1.0));
    flat_rt.frame(0.0);
    flat_rt.frame(1.0 / 60.0);
    assert!(
        !layer_effects_registered(),
        "flat non-interactive col must leave LAYER_EFFECTS_HOOK unregistered"
    );
    assert_eq!(
        layer_counts(flat_rt.instances()),
        (0, 0),
        "flat col must emit no Kind::Layer records"
    );
}

fn run_effect_case(name: &str, build: fn(El) -> El) {
    let mut rt = App::new(AppSpec::new(
        "EffectCase",
        (240.0, 120.0),
        || EffectCase { build: |e| e },
        effect_case_view,
    ))
    .init(move || EffectCase { build })
    .headless_runtime((240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(
        layer_effects_registered(),
        "El::{name} without El::effect must register LAYER_EFFECTS_HOOK"
    );
    let (opens, closes) = layer_counts(rt.instances());
    assert!(
        opens >= 1 && opens == closes,
        "El::{name}.dim(0.5) must emit balanced Kind::Layer / Kind::LayerEnd (got {opens}/{closes})"
    );
}

fn run_press_toggle_fade_case() {
    let mut toggle_rt = App::new(AppSpec::new(
        "Toggle",
        (240.0, 160.0),
        || ToggleApp { show: false },
        toggle_view,
    ))
    .headless_runtime((240.0, 160.0), Env::new(true, 1.0));
    toggle_rt.frame(0.0);
    assert!(
        layer_effects_registered(),
        "El::on_press in toggle_view must register LAYER_EFFECTS_HOOK"
    );

    toggle_rt.pointer_down(20.0, 16.0);
    toggle_rt.pointer_up(20.0, 16.0);
    let mut saw_enter_layer = false;
    for _ in 0..10 {
        toggle_rt.frame(1.0 / 60.0);
        let (opens, closes) = layer_counts(toggle_rt.instances());
        if opens > 0 && opens == closes {
            saw_enter_layer = true;
            break;
        }
    }
    assert!(toggle_rt.state.show, "press must mount panel");
    assert!(layer_effects_registered());
    assert!(
        saw_enter_layer,
        "press-toggled container mount mid-fade must emit balanced Kind::Layer"
    );

    for _ in 0..120 {
        if !toggle_rt.frame(1.0 / 60.0) {
            break;
        }
    }

    toggle_rt.pointer_down(20.0, 16.0);
    toggle_rt.pointer_up(20.0, 16.0);
    let mut saw_exit_layer = false;
    for _ in 0..10 {
        toggle_rt.frame(1.0 / 60.0);
        let (opens, closes) = layer_counts(toggle_rt.instances());
        if opens > 0 && opens == closes {
            saw_exit_layer = true;
            break;
        }
    }
    assert!(!toggle_rt.state.show, "second press must unmount panel");
    assert!(layer_effects_registered());
    assert!(
        saw_exit_layer,
        "press-toggled container unmount mid-fade must emit balanced Kind::Layer"
    );
}

fn run_focus_text_input_in_scroll_case() {
    let mut rt = App::new(AppSpec::new(
        "FieldScroll",
        (240.0, 160.0),
        FieldScrollApp::default,
        field_scroll_view,
    ))
    .headless_runtime((240.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(
        layer_effects_registered(),
        "text_input inside plain scroll must register LAYER_EFFECTS_HOOK"
    );
    assert!(!rt.state.edit.focused);

    let gpu = Gpu::test_headless();
    let mut renderer = gpu.as_ref().map(|g| Renderer::new(&g.device, OFFSCREEN_FORMAT));
    prepare_ui_if_gpu(gpu.as_ref(), renderer.as_mut(), &mut rt, (240, 160));

    // Focus via pointer click and step mid-fade while preparing UI on the GPU renderer.
    rt.pointer_down(20.0, 16.0);
    rt.pointer_up(20.0, 16.0);
    let mut saw_click_layer = false;
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
        let (opens, closes) = layer_counts(rt.instances());
        if opens > 0 && opens == closes {
            prepare_ui_if_gpu(gpu.as_ref(), renderer.as_mut(), &mut rt, (240, 160));
            saw_click_layer = true;
            break;
        }
    }
    assert!(rt.state.edit.focused, "clicking text_input must focus field");
    assert!(
        saw_click_layer,
        "click-focused text_input mounting two-child row mid-fade must emit balanced Kind::Layer"
    );

    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }

    // Blur and settle, then refocus via Tx::focus + animated commit and prepare mid-fade.
    rt.update(|_, tx| tx.blur());
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert!(!rt.state.edit.focused, "tx.blur must unfocus field");

    rt.update(|_, tx| {
        tx.focus("field", false);
        tx.animated();
    });
    let mut saw_tx_focus_layer = false;
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
        let (opens, closes) = layer_counts(rt.instances());
        if opens > 0 && opens == closes {
            prepare_ui_if_gpu(gpu.as_ref(), renderer.as_mut(), &mut rt, (240, 160));
            saw_tx_focus_layer = true;
            break;
        }
    }
    assert!(rt.state.edit.focused, "tx.focus must focus field");
    assert!(
        saw_tx_focus_layer,
        "tx.focus mounting two-child row mid-fade must emit balanced Kind::Layer"
    );
}

fn run_child_case(case: &str) {
    assert!(
        !layer_effects_registered(),
        "fresh child process for `{case}` must start with LAYER_EFFECTS_HOOK unregistered"
    );
    match case {
        "flat" => run_flat_case(),
        "effect_backdrop" => run_effect_case(case, |e| e.effect_backdrop(true)),
        "effect_bleed" => run_effect_case(case, |e| e.effect_bleed(4.0)),
        "effect_backdrop_bounded" => run_effect_case(case, |e| e.effect_backdrop_bounded(true)),
        "effect_backdrop_rect" => {
            run_effect_case(case, |e| e.effect_backdrop_rect([0.0, 0.0, 60.0, 30.0]))
        }
        "effect_backdrop_coalesce" => run_effect_case(case, |e| e.effect_backdrop_coalesce(true)),
        "effect_applies_opacity" => run_effect_case(case, |e| e.effect_applies_opacity(false)),
        "effect_data" => run_effect_case(case, |e| e.effect_data([1.0, 2.0, 3.0, 4.0])),
        "effect_fallback" => run_effect_case(case, |e| e.effect_fallback(Color::WHITE)),
        "effect_fallback_border" => {
            run_effect_case(case, |e| e.effect_fallback_border(1.0, Color::BLACK))
        }
        "press_toggle_fade" => run_press_toggle_fade_case(),
        "focus_text_input_in_scroll" => run_focus_text_input_in_scroll_case(),
        "text_input" => {
            let edit = TextEdit::new("");
            let _ = text_input(&edit, TextStyle::new(14.0, 400.0));
            assert!(
                layer_effects_registered(),
                "unbound text_input must register LAYER_EFFECTS_HOOK"
            );
        }
        "tx_focus" => {
            let mut tx = Tx::default();
            tx.focus("field", false);
            assert!(layer_effects_registered(), "Tx::focus must register LAYER_EFFECTS_HOOK");
        }
        "on_submit" => {
            let _ = el().on_submit(|_: &mut (), _: &mut Tx| {});
            assert!(layer_effects_registered(), "El::on_submit must register LAYER_EFFECTS_HOOK");
        }
        "chain_on_focus_change" => {
            let _ = el().chain_on_focus_change(|_: &mut (), _, _: &mut Tx| {});
            assert!(
                layer_effects_registered(),
                "El::chain_on_focus_change must register LAYER_EFFECTS_HOOK"
            );
        }
        "paste_handler" => {
            let _ = PasteHandler::new(|_: &mut (), _, _: &mut Tx| {});
            assert!(
                layer_effects_registered(),
                "PasteHandler::new must register LAYER_EFFECTS_HOOK"
            );
        }
        "selectable" => {
            let _ = text("copyable").selectable(true);
            assert!(
                layer_effects_registered(),
                "El::selectable(true) must register LAYER_EFFECTS_HOOK"
            );
        }
        "virtual_rows" => {
            let _ = col().virtual_rows(
                1,
                24.0,
                |_: &(), _| "r0".into(),
                |_: &(), _| el(),
            );
            assert!(
                layer_effects_registered(),
                "El::virtual_rows must register LAYER_EFFECTS_HOOK"
            );
        }
        "on_hover" => {
            let _ = el().on_hover(|_: &mut ()| {});
            assert!(layer_effects_registered(), "El::on_hover must register LAYER_EFFECTS_HOOK");
        }
        "on_hover_change" => {
            let _ = el().on_hover_change(|_: &mut (), _, _: &mut Tx| {});
            assert!(
                layer_effects_registered(),
                "El::on_hover_change must register LAYER_EFFECTS_HOOK"
            );
        }
        "on_pointer_move" => {
            let _ = el().on_pointer_move(|_: &mut (), _| {});
            assert!(
                layer_effects_registered(),
                "El::on_pointer_move must register LAYER_EFFECTS_HOOK"
            );
        }
        "on_long_press" => {
            let _ = el().on_long_press(|_: &mut (), _, _: &mut Tx| {});
            assert!(
                layer_effects_registered(),
                "El::on_long_press must register LAYER_EFFECTS_HOOK"
            );
        }
        "on_secondary_press" => {
            let _ = el().on_secondary_press(|_: &mut (), _, _: &mut Tx| {});
            assert!(
                layer_effects_registered(),
                "El::on_secondary_press must register LAYER_EFFECTS_HOOK"
            );
        }
        "on_key" => {
            let _ = el().on_key(|_: &mut (), _, _: &mut Tx| false);
            assert!(layer_effects_registered(), "El::on_key must register LAYER_EFFECTS_HOOK");
        }
        "menu_item" => {
            let _ = MenuItem::new("Open", |_: &mut (), _: &mut Tx| {});
            assert!(
                layer_effects_registered(),
                "MenuItem::new must register LAYER_EFFECTS_HOOK"
            );
        }
        "secret_edit_lens" => {
            let _ = SecretEditLens::new(|s: &mut SecretInput| s);
            assert!(
                layer_effects_registered(),
                "SecretEditLens::new must register LAYER_EFFECTS_HOOK"
            );
        }
        "back_gesture_handler" => {
            let _ = BackGestureHandler::any(|_, _| false);
            assert!(
                layer_effects_registered(),
                "BackGestureHandler::any must register LAYER_EFFECTS_HOOK"
            );
        }
        "pointer_lock_handler" => {
            let _ = PointerLockHandler::any(|_, _| {});
            assert!(
                layer_effects_registered(),
                "PointerLockHandler::any must register LAYER_EFFECTS_HOOK"
            );
        }
        "menu_action_handler" => {
            let _ = MenuActionHandler::any(|_| {});
            assert!(
                layer_effects_registered(),
                "MenuActionHandler::any must register LAYER_EFFECTS_HOOK"
            );
        }
        "erased_menu_separator" => {
            let _ = ErasedMenuItem::separator();
            assert!(
                !layer_effects_registered(),
                "ErasedMenuItem::separator must keep LAYER_EFFECTS_HOOK unregistered"
            );
        }
        other => panic!("unknown layer hook isolation case: {other}"),
    }
}

#[test]
fn layer_effects_hook_isolation_matrix() {
    if let Some(case) = rune::env::var(CHILD_ENV) {
        run_child_case(&case);
        return;
    }

    let cases = [
        "flat",
        "effect_backdrop",
        "effect_bleed",
        "effect_backdrop_bounded",
        "effect_backdrop_rect",
        "effect_backdrop_coalesce",
        "effect_applies_opacity",
        "effect_data",
        "effect_fallback",
        "effect_fallback_border",
        "press_toggle_fade",
        "focus_text_input_in_scroll",
        "text_input",
        "tx_focus",
        "on_submit",
        "chain_on_focus_change",
        "paste_handler",
        "selectable",
        "virtual_rows",
        "on_hover",
        "on_hover_change",
        "on_pointer_move",
        "on_long_press",
        "on_secondary_press",
        "on_key",
        "menu_item",
        "secret_edit_lens",
        "back_gesture_handler",
        "pointer_lock_handler",
        "menu_action_handler",
        "erased_menu_separator",
    ];
    let exe = std::env::current_exe().expect("current test executable path");
    for case in cases {
        let output = Command::new(&exe)
            .arg("--exact")
            .arg("layer_effects_hook_isolation_matrix")
            .arg("--nocapture")
            .env(CHILD_ENV, case)
            .output()
            .unwrap_or_else(|e| panic!("failed to spawn child process for `{case}`: {e}"));
        assert!(
            output.status.success(),
            "isolated case `{case}` failed ({:?})\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}
