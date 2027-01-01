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
//!    `on_press` modifiers) registers `LAYER_EFFECTS_HOOK` on pointer click (`Commit::Instant`)
//!    and emits balanced mid-fade `Kind::Layer` / `Kind::LayerEnd` records on animated focus
//!    (`Key::Tab` and `Tx::focus` + `Tx::animated`), running `Renderer::prepare_ui` without
//!    panicking.
//! 5. Every interactive `El`, `Tx`, handler, selection, virtual-list, and popup-menu entry point
//!    independently registers `LAYER_EFFECTS_HOOK` from an unregistered process.

#![cfg(not(target_arch = "wasm32"))]

use std::process::Command;

use rune::render::{Gpu, OFFSCREEN_FORMAT};
use rune::{
    App, AppSpec, BackGestureHandler, Color, Cx, DragItem, El, Env, ErasedMenuItem, Key, KeyEvent,
    MenuActionHandler, MenuItem, Mods, PasteContentHandler, PasteHandler, PointerLockHandler,
    PopupMenu, Runtime, ScrollSpec, SecretEditLens, SecretInput, TextEdit, TextStyle, Tx, a11y,
    col, el, row, text, text_input,
};
use rune_render_fx::layers::layer_effects_registered;
use rune_render_core::{Kind, Renderer};

const CHILD_ENV: &str = "RUNE_LAYER_HOOK_CASE";

fn layer_counts(instances: &[rune_render_core::Instance]) -> (usize, usize) {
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

fn run_focus_text_input_in_scroll_click_case() {
    let mut rt = App::new(AppSpec::new(
        "FieldScrollClick",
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

    // Pointer click on text_input forces Commit::Instant (click.rs), so verify hook registration,
    // focus transfer, balanced layer records, and GPU prepare_ui with zero panic.
    rt.pointer_down(20.0, 16.0);
    rt.pointer_up(20.0, 16.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.edit.focused, "clicking text_input must focus field");
    assert!(layer_effects_registered());
    let _ = layer_counts(rt.instances());
    prepare_ui_if_gpu(gpu.as_ref(), renderer.as_mut(), &mut rt, (240, 160));
}

fn run_focus_text_input_in_scroll_animated_case() {
    let mut rt = App::new(AppSpec::new(
        "FieldScrollAnimated",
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

    // Focus via Tab (natural Commit::Animate) and step mid-fade while preparing UI on GPU.
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    let mut saw_tab_layer = false;
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
        let (opens, closes) = layer_counts(rt.instances());
        if opens > 0 && opens == closes {
            prepare_ui_if_gpu(gpu.as_ref(), renderer.as_mut(), &mut rt, (240, 160));
            saw_tab_layer = true;
            break;
        }
    }
    assert!(rt.state.edit.focused, "Tab must focus text_input");
    assert!(
        saw_tab_layer,
        "Tab-focused text_input mounting two-child row mid-fade must emit balanced Kind::Layer"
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
        tx.focus("field", true);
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

const REGISTER_CASES: &[(&str, fn())] = &[
    ("text_input", || {
        let edit = TextEdit::new("");
        let _ = text_input(&edit, TextStyle::new(14.0, 400.0));
    }),
    ("selectable", || {
        let _ = text("copyable").selectable(true);
    }),
    ("virtual_rows", || {
        let _ = col().virtual_rows(1, 24.0, |_: &(), _| "r0".into(), |_: &(), _| el());
    }),
    ("popup_menu", || {
        let mut tx = Tx::default();
        tx.popup_menu(PopupMenu::new(), "trigger", |_: &mut (), _, _| {});
    }),
    ("tx_focus", || {
        let mut tx = Tx::default();
        tx.focus("field", false);
    }),
    ("tx_focus_in", || {
        let mut tx = Tx::default();
        tx.focus_in("scope", "field", false);
    }),
    ("tx_focus_when_shown", || {
        let mut tx = Tx::default();
        tx.focus_when_shown("field", false);
    }),
    ("tx_focus_when_shown_in", || {
        let mut tx = Tx::default();
        tx.focus_when_shown_in("scope", "field", false);
    }),
    ("tx_focus_next_in", || {
        let mut tx = Tx::default();
        tx.focus_next_in("scope", true);
    }),
    ("tx_focus_previous_in", || {
        let mut tx = Tx::default();
        tx.focus_previous_in("scope", true);
    }),
    ("tx_return_focus", || {
        let mut tx = Tx::default();
        tx.return_focus("field", false);
    }),
    ("tx_blur", || {
        let mut tx = Tx::default();
        tx.blur();
    }),
    ("tx_restore_menu_return_focus", || {
        let mut tx = Tx::default();
        tx.restore_menu_return_focus();
    }),
    ("tx_handoff_drag_out", || {
        let mut tx = Tx::default();
        tx.handoff_drag_out(DragItem::new().text("drag"));
    }),
    ("on_submit", || {
        let _ = el().on_submit(|_: &mut (), _: &mut Tx| {});
    }),
    ("on_spellcheck", || {
        let _ = el().on_spellcheck(true, |_: &mut (), _, _: &mut Tx| {});
    }),
    ("chain_on_input_key", || {
        let _ = el().chain_on_input_key(|_: &mut (), _, _: &mut Tx| false);
    }),
    ("chain_on_submit", || {
        let _ = el().chain_on_submit(|_: &mut (), _: &mut Tx| {});
    }),
    ("paste_handler", || {
        let _ = PasteHandler::new(|_: &mut (), _, _: &mut Tx| {});
    }),
    ("paste_handler_any", || {
        let _ = PasteHandler::any(|_, _| {});
    }),
    ("paste_handler_from_erased", || {
        let _ = PasteHandler::from_erased(|_, _, _| {});
    }),
    ("paste_content_handler", || {
        let _ = PasteContentHandler::new(|_: &mut (), _, _: &mut Tx| {});
    }),
    ("paste_content_handler_any", || {
        let _ = PasteContentHandler::any(|_, _| {});
    }),
    ("paste_content_handler_from_erased", || {
        let _ = PasteContentHandler::from_erased(|_, _, _| {});
    }),
    ("on_paste", || {
        let _ = el().on_paste(|_: &mut (), _, _: &mut Tx| {});
    }),
    ("on_paste_content", || {
        let _ = el().on_paste_content(|_: &mut (), _, _: &mut Tx| {});
    }),
    ("chain_on_key", || {
        let _ = el().chain_on_key(|_: &mut (), _, _: &mut Tx| false);
    }),
    ("chain_on_key_preview", || {
        let _ = el().chain_on_key_preview(|_: &mut (), _, _: &mut Tx| false);
    }),
    ("chain_on_key_up", || {
        let _ = el().chain_on_key_up(|_: &mut (), _, _: &mut Tx| false);
    }),
    ("chain_on_focus_change", || {
        let _ = el().chain_on_focus_change(|_: &mut (), _, _: &mut Tx| {});
    }),
    ("chain_on_focus_within_change", || {
        let _ = el().chain_on_focus_within_change(|_: &mut (), _, _: &mut Tx| {});
    }),
    ("on_step", || {
        let _ = el().on_step(|_: &mut (), _, _: &mut Tx| {});
    }),
    ("modal", || {
        let _ = el().modal(true, |_: &mut ()| {});
    }),
    ("on_escape", || {
        let _ = el().on_escape(|_: &mut (), _: &mut Tx| {});
    }),
    ("chain_on_escape", || {
        let _ = el().chain_on_escape(|_: &mut (), _: &mut Tx| {});
    }),
    ("key_layer", || {
        let _ = el().key_layer(|_: &mut (), _, _: &mut Tx| false);
    }),
    ("key_layer_up", || {
        let _ = el().key_layer_up(|_: &mut (), _, _: &mut Tx| false);
    }),
    ("on_focus_group_move", || {
        let _ = el().on_focus_group_move(|_: &mut (), _, _: &mut Tx| {});
    }),
    ("on_focus_group_move_handler", || {
        let _ = el().on_focus_group_move_handler(|_, _, _| {});
    }),
    ("on_a11y_action", || {
        let _ = el().on_a11y_action(|_: &mut (), _, _: a11y::Action, _: &mut Tx| false);
    }),
    ("on_a11y_text_action", || {
        let _ = el().on_a11y_text_action(|_: &mut (), _: a11y::A11yTextAction, _: &mut Tx| false);
    }),
    ("on_magic_tap", || {
        let _ = el().on_magic_tap(|_: &mut (), _: &mut Tx| false);
    }),
    ("on_at_bottom", || {
        let _ = el().on_at_bottom(|_: &mut (), _| {});
    }),
    ("on_growth_settled", || {
        let _ = el().on_growth_settled(|_: &mut ()| {});
    }),
    ("on_far_from_bottom", || {
        let _ = el().on_far_from_bottom(40.0, |_: &mut (), _| {});
    }),
    ("on_scroll_tail_gap", || {
        let _ = el().on_scroll_tail_gap(40.0, |_: &mut (), _| {});
    }),
    ("on_near_top", || {
        let _ = el().on_near_top(40.0, |_: &mut (), _| {});
    }),
    ("on_scroll_snap", || {
        let _ = el().on_scroll_snap(|_: &mut (), _| {});
    }),
    ("on_hover", || {
        let _ = el().on_hover(|_: &mut ()| {});
    }),
    ("on_hover_change", || {
        let _ = el().on_hover_change(|_: &mut (), _, _: &mut Tx| {});
    }),
    ("on_pointer_move", || {
        let _ = el().on_pointer_move(|_: &mut (), _| {});
    }),
    ("on_long_press", || {
        let _ = el().on_long_press(|_: &mut (), _, _: &mut Tx| {});
    }),
    ("on_secondary_press", || {
        let _ = el().on_secondary_press(|_: &mut (), _, _: &mut Tx| {});
    }),
    ("on_key", || {
        let _ = el().on_key(|_: &mut (), _, _: &mut Tx| false);
    }),
    ("menu_item", || {
        let _ = MenuItem::new("Open", |_: &mut (), _: &mut Tx| {});
    }),
    ("secret_edit_lens", || {
        let _ = SecretEditLens::new(|s: &mut SecretInput| s);
    }),
    ("back_gesture_handler", || {
        let _ = BackGestureHandler::any(|_, _| false);
    }),
    ("pointer_lock_handler", || {
        let _ = PointerLockHandler::any(|_, _| {});
    }),
    ("menu_action_handler", || {
        let _ = MenuActionHandler::any(|_| {});
    }),
];

fn lottie_case_view(a: &std::sync::Arc<rune::LottieAnimation>, _: &mut Cx<std::sync::Arc<rune::LottieAnimation>>) -> El {
    el().size(40.0, 40.0)
        .child(rune::lottie_static(a.clone(), 0.0, rune::VectorFit::Contain).size(40.0, 40.0))
}

fn lottie_headless_runtime(name: &'static str, json: &'static str) -> Runtime<std::sync::Arc<rune::LottieAnimation>> {
    let anim = std::sync::Arc::new(
        rune::LottieAnimation::from_json_str(json).expect("valid lottie"),
    );
    // Use App::headless_runtime (not Runtime::new, whose standalone constructor eagerly latches
    // mark_layer_effects()) so the process stays strictly unregistered until paint runs.
    App::new(AppSpec::new(
        name,
        (40.0, 40.0),
        || unreachable!("overridden by .init"),
        lottie_case_view,
    ))
    .init(move || anim)
    .headless_runtime((40.0, 40.0), Env::new(true, 1.0))
}

fn run_lottie_fade_group_case() {
    let gpu = Gpu::test_headless();
    let mut renderer = gpu
        .as_ref()
        .map(|g| rune::render::Renderer::new(&g.device, OFFSCREEN_FORMAT));

    // Two overlapping white squares inside a single 30%-opacity Lottie layer (no clip_rounded,
    // no El::opacity, no matte, no prewarm_effects).
    const JSON: &str = r##"{
      "w":40,"h":40,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"ks":{"o":{"a":0,"k":30}},"shapes":[
        {"ty":"gr","it":[
          {"ty":"rc","p":{"a":0,"k":[14,20]},"s":{"a":0,"k":[20,20]},"r":{"a":0,"k":0}},
          {"ty":"fl","c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100}}
        ]},
        {"ty":"gr","it":[
          {"ty":"rc","p":{"a":0,"k":[26,20]},"s":{"a":0,"k":[20,20]},"r":{"a":0,"k":0}},
          {"ty":"fl","c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100}}
        ]}
      ]}]
    }"##;
    let mut rt = lottie_headless_runtime("LottieFadeGroup", JSON);
    assert!(
        !layer_effects_registered(),
        "Gpu/Renderer and App::headless_runtime must leave LAYER_EFFECTS_HOOK unregistered before paint"
    );
    rt.frame(0.0);
    assert_eq!(
        layer_counts(rt.instances()),
        (1, 1),
        "translucent multi-shape Lottie layer must emit one balanced Kind::Layer pair"
    );
    // Render via prepare_ui (which does not auto-register layer hooks like prepare() does)
    // before calling layer_effects_registered(), so prepare_ui itself must trigger lazy
    // isolation-only hook registration from the render_used latch.
    if let (Some(gpu), Some(renderer)) = (gpu.as_ref(), renderer.as_mut()) {
        let target = rune::render::Offscreen::new(&gpu.device, 40, 40);
        let paint = rt.paint_buffers_mut();
        renderer.prepare_ui(&gpu.device, &gpu.queue, paint.atlas, paint.instances, (40, 40));
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, [0.0; 4]);
        target.copy(&mut encoder);
        renderer.submit(&gpu.queue, encoder);
        let buf = target.read(&gpu.device);
        let alpha_at = |x: usize, y: usize| buf[(y * 40 + x) * 4 + 3];
        let alone = alpha_at(8, 20);
        let overlap = alpha_at(20, 20);
        assert!(
            (69..=84).contains(&alone),
            "expected ~30% alpha (76) on standalone fading Lottie layer, got {alone}"
        );
        assert!(
            alone.abs_diff(overlap) <= 1,
            "overlap alpha {overlap} must match single-square alpha {alone}"
        );
    }
    assert!(
        layer_effects_registered(),
        "opacity-only shape group must latch layer isolation in a fresh process (#13914)"
    );
    assert!(
        !rune_render_fx::layers::layer_shader_effects_registered(),
        "opacity-only shape group must not latch shader-backed layer effects"
    );
}

fn run_lottie_single_shape_fade_case() {
    const JSON: &str = r##"{
      "w":40,"h":40,"fr":30,"ip":0,"op":30,
      "layers":[{"ind":1,"ty":4,"ip":0,"op":30,"ks":{"o":{"a":0,"k":30}},"shapes":[
        {"ty":"rc","p":{"a":0,"k":[20,20]},"s":{"a":0,"k":[20,20]},"r":{"a":0,"k":0}},
        {"ty":"fl","c":{"a":0,"k":[1,1,1,1]},"o":{"a":0,"k":100}}
      ]}]
    }"##;
    let mut rt = lottie_headless_runtime("LottieSingleShapeFade", JSON);
    rt.frame(0.0);
    assert_eq!(layer_counts(rt.instances()), (0, 0));
    assert!(
        !layer_effects_registered(),
        "single-shape fading Lottie layer folds opacity into fill and must not latch layer isolation"
    );
}

struct DefaultTransitionApp {
    shown: bool,
    transition: rune::Transition,
}

fn default_transition_view(
    state: &DefaultTransitionApp,
    cx: &mut Cx<DefaultTransitionApp>,
) -> El {
    cx.default_transition(state.transition);
    let card = el()
        .key("card")
        .size(100.0, 100.0)
        .child(el().key("left").size(50.0, 100.0).fill(Color::WHITE))
        .child(el().key("right").size(50.0, 100.0).fill(Color::BLACK));
    el().size(200.0, 200.0).children(state.shown.then_some(card))
}

fn run_default_transition_case(
    name: &'static str,
    transition: rune::Transition,
    expect_isolation: bool,
    expect_shader: bool,
    exercise_exit: bool,
) {
    let gpu = if exercise_exit { Gpu::test_headless() } else { None };
    let mut renderer = gpu.as_ref().map(|g| Renderer::new(&g.device, OFFSCREEN_FORMAT));
    let mut rt = App::new(AppSpec::new(
        name,
        (200.0, 200.0),
        || unreachable!("overridden by .init"),
        default_transition_view,
    ))
    .init(move || DefaultTransitionApp { shown: true, transition })
    .headless_runtime((200.0, 200.0), Env::new(true, 1.0));
    assert!(
        !layer_effects_registered() && !rune_render_fx::layers::layer_shader_effects_registered(),
        "{name}: hooks must stay unregistered before the first view build"
    );

    rt.frame(0.0);
    if exercise_exit {
        // Call prepare_ui before inspecting hook registration so prepare_ui itself exercises
        // lazy hook registration from the render_used latch without panicking (#13924).
        prepare_ui_if_gpu(gpu.as_ref(), renderer.as_mut(), &mut rt, (200, 200));
        rt.update(|s, tx| {
            tx.animated();
            s.shown = false;
        });
        let mut saw_exit_layer = false;
        for _ in 0..10 {
            rt.frame(1.0 / 60.0);
            let (opens, closes) = layer_counts(rt.instances());
            prepare_ui_if_gpu(gpu.as_ref(), renderer.as_mut(), &mut rt, (200, 200));
            if opens > 0 && opens == closes {
                saw_exit_layer = true;
            }
        }
        assert!(saw_exit_layer, "{name}: exiting two-child card must emit balanced Kind::Layer");
    }

    assert_eq!(
        layer_effects_registered(),
        expect_isolation,
        "{name}: unexpected LAYER_EFFECTS_HOOK registration state"
    );
    assert_eq!(
        rune_render_fx::layers::layer_shader_effects_registered(),
        expect_shader,
        "{name}: unexpected LAYER_SHADER_EFFECTS_HOOK registration state"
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
        "live_effect_data" => run_effect_case(case, |e| e.live_effect_data(0, &rune::Live::new(1.0))),
        "effect_fallback" => run_effect_case(case, |e| e.effect_fallback(Color::WHITE)),
        "effect_fallback_border" => {
            run_effect_case(case, |e| e.effect_fallback_border(1.0, Color::BLACK))
        }
        "press_toggle_fade" => run_press_toggle_fade_case(),
        "focus_text_input_in_scroll_click" => run_focus_text_input_in_scroll_click_case(),
        "focus_text_input_in_scroll_animated" => run_focus_text_input_in_scroll_animated_case(),
        "lottie_fade_group" => run_lottie_fade_group_case(),
        "lottie_single_shape_fade" => run_lottie_single_shape_fade_case(),
        "default_transition_scale_exit" => run_default_transition_case(
            "DefaultTransitionScaleExit",
            rune::Transition::scale(0.8).combined(rune::Transition::opacity()),
            true,
            true,
            true,
        ),
        "default_transition_blur_exit" => run_default_transition_case(
            "DefaultTransitionBlurExit",
            rune::Transition::blur(2.0),
            true,
            true,
            true,
        ),
        "default_transition_opacity" => run_default_transition_case(
            "DefaultTransitionOpacity",
            rune::Transition::opacity(),
            true,
            false,
            false,
        ),
        "default_transition_none" => run_default_transition_case(
            "DefaultTransitionNone",
            rune::Transition::none(),
            false,
            false,
            false,
        ),
        "erased_menu_separator" => {
            let _ = ErasedMenuItem::separator();
            assert!(
                !layer_effects_registered(),
                "ErasedMenuItem::separator must keep LAYER_EFFECTS_HOOK unregistered"
            );
        }
        other => {
            let (_, trigger) = REGISTER_CASES
                .iter()
                .find(|(name, _)| *name == other)
                .unwrap_or_else(|| panic!("unknown layer hook isolation case: {other}"));
            trigger();
            assert!(
                layer_effects_registered(),
                "isolated case `{other}` must register LAYER_EFFECTS_HOOK"
            );
        }
    }
}

#[test]
fn layer_effects_hook_isolation_matrix() {
    if let Some(case) = rune::env::var(CHILD_ENV) {
        run_child_case(&case);
        return;
    }

    let scenario_cases = [
        "flat",
        "effect_backdrop",
        "effect_bleed",
        "effect_backdrop_bounded",
        "effect_backdrop_rect",
        "effect_backdrop_coalesce",
        "effect_applies_opacity",
        "effect_data",
        "live_effect_data",
        "effect_fallback",
        "effect_fallback_border",
        "press_toggle_fade",
        "focus_text_input_in_scroll_click",
        "focus_text_input_in_scroll_animated",
        "lottie_fade_group",
        "lottie_single_shape_fade",
        "default_transition_scale_exit",
        "default_transition_blur_exit",
        "default_transition_opacity",
        "default_transition_none",
        "erased_menu_separator",
    ];
    let exe = std::env::current_exe().expect("current test executable path");
    for case in scenario_cases
        .into_iter()
        .chain(REGISTER_CASES.iter().map(|(name, _)| *name))
    {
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
