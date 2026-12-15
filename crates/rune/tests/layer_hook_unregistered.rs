//! Isolated single-binary integration test for lazy `LAYER_EFFECTS_HOOK` registration.
//!
//! Because `LAYER_EFFECTS_HOOK` is a process-wide `OnceLock`, all three phases run sequentially in
//! one test binary that starts with `layer_effects_registered() == false`:
//! 1. A flat, non-interactive `App` keeps `layer_effects_registered() == false` so Thin LTO can
//!    dead-strip the offscreen layer pipeline from static apps.
//! 2. All 9 `El::effect_*` sibling setters (starting with `effect_backdrop(true).dim(0.5)` without
//!    calling `El::effect`) register `LAYER_EFFECTS_HOOK` and emit balanced
//!    `Kind::Layer` / `Kind::LayerEnd` pairs.
//! 3. A press-toggled container mount and unmount (using only default `Commit::Animate` and
//!    `Transition::opacity()`, with no explicit opacity/blur/effect modifiers) registers
//!    `LAYER_EFFECTS_HOOK` and emits balanced `Kind::Layer` / `Kind::LayerEnd` pairs mid-fade.

use rune::{App, AppSpec, Color, Cx, El, Env, col, el, text};
use rune_render::Kind;
use rune_render::layers::layer_effects_registered;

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

#[test]
fn layer_effects_hook_stays_unregistered_for_flat_apps_and_registers_for_effects_and_press_fades() {
    // Phase 1: flat non-interactive App must not register LAYER_EFFECTS_HOOK.
    assert!(
        !layer_effects_registered(),
        "isolated test binary must start with LAYER_EFFECTS_HOOK unregistered"
    );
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

    // Phase 2: all 9 El::effect_* setters (starting with effect_backdrop without El::effect)
    // register LAYER_EFFECTS_HOOK and emit balanced Kind::Layer / Kind::LayerEnd pairs.
    let cases: [(&str, fn(El) -> El); 9] = [
        ("effect_backdrop", |e| e.effect_backdrop(true)),
        ("effect_bleed", |e| e.effect_bleed(4.0)),
        ("effect_backdrop_bounded", |e| e.effect_backdrop_bounded(true)),
        ("effect_backdrop_rect", |e| e.effect_backdrop_rect([0.0, 0.0, 60.0, 30.0])),
        ("effect_backdrop_coalesce", |e| e.effect_backdrop_coalesce(true)),
        ("effect_applies_opacity", |e| e.effect_applies_opacity(false)),
        ("effect_data", |e| e.effect_data([1.0, 2.0, 3.0, 4.0])),
        ("effect_fallback", |e| e.effect_fallback(Color::WHITE)),
        ("effect_fallback_border", |e| e.effect_fallback_border(1.0, Color::BLACK)),
    ];
    for (name, build) in cases {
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

    // Phase 3: press-toggled container mount and unmount mid-fade emit Kind::Layer with hook live.
    let mut toggle_rt = App::new(AppSpec::new(
        "Toggle",
        (240.0, 160.0),
        || ToggleApp { show: false },
        toggle_view,
    ))
    .headless_runtime((240.0, 160.0), Env::new(true, 1.0));
    toggle_rt.frame(0.0);
    assert!(layer_effects_registered());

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

    // Settle the enter fade before toggling unmount.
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
