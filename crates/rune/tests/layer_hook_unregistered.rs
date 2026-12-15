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
//! 4. Direct mutable pointer, hover, long-press, secondary-press, keyboard, and custom native menu
//!    entry points each independently register `LAYER_EFFECTS_HOOK` from an unregistered process.

#![cfg(not(target_arch = "wasm32"))]

use std::process::Command;

use rune::{
    App, AppSpec, BackGestureHandler, Color, Cx, El, Env, ErasedMenuItem, MenuActionHandler,
    MenuItem, PointerLockHandler, SecretEditLens, SecretInput, Tx, col, el, text,
};
use rune_render::Kind;
use rune_render::layers::layer_effects_registered;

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
