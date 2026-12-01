use std::time::Duration;

use super::*;
use crate::el::{icon, row, text, text_input};
use crate::memo::memo;
use crate::render::KIND_GLYPH;
use crate::runtime::AnimSource;
use crate::text::Icon;
use crate::{Color, Cycle, InlineIcon, PillStyle, TextEdit, TextStyle};

static FAST_SPINNER: Icon = Icon {
    name: "icon-anim-fps-fast-spinner",
    view: 24.0,
    body: r#"<rect x="10" y="2" width="4" height="10" rx="2" fill="currentColor"><animateTransform attributeName="transform" type="rotate" from="0 12 12" to="360 12 12" dur="0.5s" repeatCount="indefinite"/></rect>"#,
};

static SLOW_RAMP: Icon = Icon {
    name: "icon-anim-fps-slow-ramp",
    view: 24.0,
    body: r#"<rect x="2" y="2" width="20" height="20" fill="currentColor"><animate attributeName="opacity" values="0.50;0.54" dur="10s" repeatCount="1" fill="freeze"/></rect>"#,
};

static FINITE_HOLD_THEN_RAMP: Icon = Icon {
    name: "icon-anim-fps-finite-hold-ramp",
    view: 24.0,
    body: r#"<circle cx="12" cy="12" r="8" fill="currentColor"><animate attributeName="opacity" values="0.2;0.2;1.0" keyTimes="0;0.5;1" dur="0.4s" repeatCount="1" fill="freeze"/></circle>"#,
};

fn set_wall_clock<S: 'static>(rt: &mut Runtime<S>, secs: f64) {
    rt.wall_start = Some(crate::time::now() - Duration::from_secs_f64(secs));
}

fn icon_glyph_indices<S: 'static>(rt: &Runtime<S>) -> Vec<usize> {
    rt.instances
        .iter()
        .enumerate()
        .filter_map(|(i, q)| (q.params[1] == KIND_GLYPH).then_some(i))
        .collect()
}

#[test]
fn el_icon_anim_fps_defaults_to_30hz_and_paces_custom_60hz_and_12hz() {
    struct S {
        fps: Option<f32>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut ic = icon(&FAST_SPINNER, 24.0).key("ic").color(Color::WHITE);
        if let Some(fps) = s.fps {
            ic = ic.icon_anim_fps(fps);
        }
        el().key("root").size(64.0, 64.0).child(ic)
    }

    for &(fps_opt, expected_hz, label) in &[
        (None, 30.0f64, "default-30hz"),
        (Some(60.0), 60.0, "custom-60hz"),
        (Some(12.0), 12.0, "custom-12hz"),
    ] {
        let step = 1.0 / expected_hz;
        let mut rt = Runtime::new(S { fps: fps_opt }, view, (64.0, 64.0), Env::new(true, 1.0));
        set_wall_clock(&mut rt, 0.0);
        assert!(!rt.frame(0.0), "{label}: capped icon must sleep on loop_wake instead of holding display link");
        assert_eq!(rt.motion.anim_sources() & AnimSource::ICON_ANIM, 0, "{label}: ICON_ANIM source stays clear");
        let due1 = rt.wake_deadline().expect("capped icon arms timer wake");
        assert!((due1 - step).abs() < 1e-4, "{label}: expected first wake at ~{step}s, got {due1}s");

        let paint0 = rt.core().paint_count();
        let slot = icon_glyph_indices(&rt)[0];
        let uv0 = rt.instances[slot].uv;

        set_wall_clock(&mut rt, due1 + 0.0005);
        let patched = rt
            .core_mut()
            .loop_step(due1 + 0.0005)
            .unwrap_or_else(|why| panic!("{label}: loop_step refused: {why}"));
        assert_eq!(patched, vec![slot as u32], "{label}: loop_step must patch icon slot");
        assert_ne!(rt.instances[slot].uv, uv0, "{label}: icon UV must flip on due wake");
        assert_eq!(rt.core().paint_count(), paint0, "{label}: loop_step must skip full repaint");
        let due2 = rt.wake_deadline().expect("next capped wake armed");
        assert!(
            ((due2 - rt.clock) - step).abs() < 2e-3,
            "{label}: next wake interval must match ~{step}s, got {}s",
            due2 - rt.clock
        );

        // Parity against an ordinary frame via loop_step_checked.
        let mut checked = Runtime::new(S { fps: fps_opt }, view, (64.0, 64.0), Env::new(true, 1.0));
        assert!(!checked.frame(0.0));
        let dt = step + 0.001;
        assert_eq!(checked.core_mut().loop_step_checked(dt), Err("checked against an ordinary frame"));
        assert!(!checked.frame(dt));
        assert_eq!(checked.core_mut().loop_checked(), Some((0, 0.0)), "{label}: loop_step must match ordinary frame");
    }
}

#[test]
fn el_icon_anim_fps_display_rate_rides_display_link_skips_unchanged_and_sleeps_on_hold_and_finish() {
    // 1. Indefinite fast spinner at Cycle::DISPLAY_RATE rides display link & loop_step at 120 Hz.
    fn fast_view(_: &(), _: &mut Cx<()>) -> El {
        el().key("root")
            .size(64.0, 64.0)
            .child(icon(&FAST_SPINNER, 24.0).key("ic").color(Color::WHITE).icon_anim_fps(Cycle::DISPLAY_RATE))
    }
    let mut rt = Runtime::new((), fast_view, (64.0, 64.0), Env::new(true, 1.0));
    set_wall_clock(&mut rt, 0.0);
    assert!(rt.frame(0.0), "DISPLAY_RATE active icon must return animating == true");
    assert_ne!(rt.motion.anim_sources() & AnimSource::ICON_ANIM, 0, "AnimSource::ICON_ANIM must be set");
    assert!(rt.wake_deadline().is_none(), "DISPLAY_RATE icon must not arm a 30 Hz timer wake");
    let paint0 = rt.core().paint_count();
    let slot = icon_glyph_indices(&rt)[0];
    let mut prev_uv = rt.instances[slot].uv;
    let mut flips = 0usize;
    for tick in 1..=6 {
        let t = tick as f64 / 120.0;
        set_wall_clock(&mut rt, t);
        let patched = rt
            .core_mut()
            .loop_step(1.0 / 120.0)
            .unwrap_or_else(|why| panic!("DISPLAY_RATE 120 Hz tick {tick} refused: {why}"));
        assert!(rt.animating, "DISPLAY_RATE icon must keep animating across loop_step ticks");
        if !patched.is_empty() {
            assert_eq!(patched, vec![slot as u32]);
            assert_ne!(rt.instances[slot].uv, prev_uv);
            prev_uv = rt.instances[slot].uv;
            flips += 1;
        }
    }
    assert_eq!(rt.core().paint_count(), paint0, "DISPLAY_RATE ticks must run via loop_step without repaint");
    assert!(flips >= 4, "expected 120 Hz spinner to flip UV across ticks (flips={flips})");

    // Parity against ordinary frames.
    let mut checked = Runtime::new((), fast_view, (64.0, 64.0), Env::new(true, 1.0));
    assert!(checked.frame(0.0));
    for _ in 0..4 {
        let dt = 1.0 / 120.0;
        assert_eq!(checked.core_mut().loop_step_checked(dt), Err("checked against an ordinary frame"));
        assert!(checked.frame(dt));
        assert_eq!(checked.core_mut().loop_checked(), Some((0, 0.0)));
    }

    // 2. Slow opacity ramp at DISPLAY_RATE: unchanged quantized pixels must NOT patch or flip UV.
    fn slow_view(_: &(), _: &mut Cx<()>) -> El {
        el().key("root")
            .size(64.0, 64.0)
            .child(icon(&SLOW_RAMP, 24.0).key("ic").color(Color::WHITE).icon_anim_fps(Cycle::DISPLAY_RATE))
    }
    let mut slow_rt = Runtime::new((), slow_view, (64.0, 64.0), Env::new(true, 1.0));
    set_wall_clock(&mut slow_rt, 0.0);
    assert!(slow_rt.frame(0.0));
    slow_rt.text.atlas.rows_uploaded(0, (0, crate::text::ATLAS_SIZE));
    slow_rt.text.atlas.dirty = None;
    for p in &mut slow_rt.text.atlas.pages {
        p.dirty = None;
    }
    let slow_slot = icon_glyph_indices(&slow_rt)[0];
    let slow_uv0 = slow_rt.instances[slow_slot].uv;
    set_wall_clock(&mut slow_rt, 1.0 / 120.0);
    let patched = slow_rt.core_mut().loop_step(1.0 / 120.0).expect("slow DISPLAY_RATE step");
    assert!(patched.is_empty(), "unchanged quantized pixels must not patch instance: {patched:?}");
    assert_eq!(slow_rt.instances[slow_slot].uv, slow_uv0, "unchanged pixels must not flip UV");
    assert!(
        slow_rt.text.atlas.dirty.is_none() && slow_rt.text.atlas.pages.iter().all(|p| p.dirty.is_none()),
        "unchanged pixels must not write to glyph atlas"
    );

    // 3. Finite hold [0, 0.2s] -> active Moving [0.2, 0.4s] -> Finished (>= 0.4s) under DISPLAY_RATE.
    fn finite_view(_: &(), _: &mut Cx<()>) -> El {
        el().key("root")
            .size(64.0, 64.0)
            .child(icon(&FINITE_HOLD_THEN_RAMP, 24.0).key("ic").color(Color::WHITE).icon_anim_fps(Cycle::DISPLAY_RATE))
    }
    let mut fin = Runtime::new((), finite_view, (64.0, 64.0), Env::new(true, 1.0));
    set_wall_clock(&mut fin, 0.0);
    assert!(!fin.frame(0.0), "flat hold must sleep even under DISPLAY_RATE");
    let hold_due = fin.wake_deadline().expect("flat hold arms timer wake at 0.2s");
    assert!((hold_due - 0.2).abs() < 1e-3, "expected hold wake at ~0.2s, got {hold_due}");

    // Waking at 0.21s via loop_step enters active motion and turns display link on.
    set_wall_clock(&mut fin, 0.21);
    fin.core_mut().loop_step(0.21).expect("wake into active DISPLAY_RATE motion");
    assert!(fin.animating, "active segment under DISPLAY_RATE must wake display link");
    assert_ne!(fin.motion.anim_sources() & AnimSource::ICON_ANIM, 0);

    // Advancing past 0.4s finishes the icon and releases the display link cleanly.
    let dt = 0.05;
    for step in 1..=5 {
        let now = 0.21 + step as f64 * dt;
        set_wall_clock(&mut fin, now);
        if fin.animating {
            fin.core_mut().loop_step(dt).expect("step toward finish");
        }
    }
    assert!(!fin.animating, "finished finite icon must stop animating and sleep");
    assert_eq!(fin.motion.anim_sources() & AnimSource::ICON_ANIM, 0);
    assert!(fin.wake_deadline().is_none(), "finished finite icon must leave no wake armed");

    // 4. Reduced motion stays static even under DISPLAY_RATE.
    fn rm_view(_: &(), cx: &mut Cx<()>) -> El {
        cx.reduced_motion(true);
        el().key("root")
            .size(64.0, 64.0)
            .child(icon(&FAST_SPINNER, 24.0).key("ic").color(Color::WHITE).icon_anim_fps(Cycle::DISPLAY_RATE))
    }
    let mut rm = Runtime::new((), rm_view, (64.0, 64.0), Env::new(true, 1.0));
    assert!(!rm.frame(0.0), "reduced_motion must hold resting frame even under DISPLAY_RATE");
    assert!(rm.wake_deadline().is_none());
}

#[test]
fn el_icon_anim_fps_invalidates_memo_reuse_and_isolates_mixed_rates_on_same_icon() {
    // 1. Changing icon_anim_fps on a memo root invalidates memo reuse.
    struct S { fps: f32 }
    fn memo_view(s: &S, _: &mut Cx<S>) -> El {
        memo("anim-fps-memo", (), || icon(&FAST_SPINNER, 24.0).color(Color::WHITE)).icon_anim_fps(s.fps)
    }
    let mut rt = Runtime::new(S { fps: 30.0 }, memo_view, (64.0, 64.0), Env::new(true, 1.0));
    assert!(!rt.frame(0.0), "30 Hz memo root sleeps on timer");
    rt.state.fps = Cycle::DISPLAY_RATE;
    rt.invalidate();
    assert!(rt.frame(0.0), "switching memo root to DISPLAY_RATE must invalidate memo and animate");

    // 2. Same indefinite icon rendered simultaneously at 12 Hz and DISPLAY_RATE.
    fn mixed_view(_: &(), _: &mut Cx<()>) -> El {
        row().key("root").size(120.0, 40.0).gap(8.0)
            .child(icon(&FAST_SPINNER, 24.0).key("slow").color(Color::WHITE).icon_anim_fps(12.0))
            .child(icon(&FAST_SPINNER, 24.0).key("fast").color(Color::WHITE).icon_anim_fps(Cycle::DISPLAY_RATE))
    }
    let mut mixed = Runtime::new((), mixed_view, (120.0, 40.0), Env::new(true, 1.0));
    set_wall_clock(&mut mixed, 0.0);
    assert!(mixed.frame(0.0), "DISPLAY_RATE sibling keeps animating == true");
    mixed.text.atlas.rows_uploaded(0, (0, crate::text::ATLAS_SIZE));
    let slots = icon_glyph_indices(&mixed);
    assert_eq!(slots.len(), 2);
    let uv_slow0 = mixed.instances[slots[0]].uv;
    let uv_fast0 = mixed.instances[slots[1]].uv;
    assert_ne!(uv_slow0, uv_fast0, "distinct rates must not alias double-buffer slots");

    // At t = 1/60 s (< 1/12 s): DISPLAY_RATE flips, while 12 Hz sibling reuses its slot untouched.
    set_wall_clock(&mut mixed, 1.0 / 60.0);
    let patched = mixed.core_mut().loop_step(1.0 / 60.0).expect("mixed rates loop_step");
    assert_eq!(patched, vec![slots[1] as u32], "only DISPLAY_RATE sibling should flip at 1/60 s");
    assert_eq!(mixed.instances[slots[0]].uv, uv_slow0);
    assert_ne!(mixed.instances[slots[1]].uv, uv_fast0);
}

#[test]
fn inline_icon_and_pill_style_plumb_anim_fps_consistently_with_el() {
    const FAST_PILL: PillStyle = PillStyle::new().icon(&FAST_SPINNER).icon_anim_fps(Cycle::DISPLAY_RATE);
    const PACED_PILL: PillStyle = PillStyle::new().icon(&FAST_SPINNER).icon_anim_fps(60.0);

    // 1. InlineIcon::anim_fps(60.0) and InlineIcon::anim_fps(Cycle::DISPLAY_RATE).
    struct InlineState { fps: Option<f32>, el_fps: Option<f32> }
    fn inline_view(s: &InlineState, _: &mut Cx<InlineState>) -> El {
        let mut ic = InlineIcon::glyph(&FAST_SPINNER).size(16.0);
        if let Some(fps) = s.fps {
            ic = ic.anim_fps(fps);
        }
        let mut t = text("sync status").key("t").font(TextStyle::new(14.0, 400.0)).color(Color::WHITE).inline_icon(0, ic);
        if let Some(el_fps) = s.el_fps {
            t = t.icon_anim_fps(el_fps);
        }
        el().key("root").size(200.0, 40.0).child(t)
    }

    let mut inline_60 = Runtime::new(InlineState { fps: Some(60.0), el_fps: None }, inline_view, (200.0, 40.0), Env::new(true, 1.0));
    assert!(!inline_60.frame(0.0));
    let due = inline_60.wake_deadline().expect("60 Hz inline icon arms timer wake");
    assert!((due - 1.0 / 60.0).abs() < 1e-4, "expected 60 Hz InlineIcon wake (~0.0167s), got {due}");

    let mut inline_disp = Runtime::new(InlineState { fps: Some(Cycle::DISPLAY_RATE), el_fps: None }, inline_view, (200.0, 40.0), Env::new(true, 1.0));
    assert!(inline_disp.frame(0.0), "DISPLAY_RATE InlineIcon must ride display link");
    assert_ne!(inline_disp.motion.anim_sources() & AnimSource::ICON_ANIM, 0);

    // Inherit enclosing El::icon_anim_fps when InlineIcon leaves anim_fps unset.
    let mut inline_inherit = Runtime::new(InlineState { fps: None, el_fps: Some(60.0) }, inline_view, (200.0, 40.0), Env::new(true, 1.0));
    assert!(!inline_inherit.frame(0.0));
    let due_inh = inline_inherit.wake_deadline().expect("inherited 60 Hz wake");
    assert!((due_inh - 1.0 / 60.0).abs() < 1e-4, "expected inherited 60 Hz wake, got {due_inh}");

    // 2. PillStyle::icon_anim_fps on static text El::pill.
    struct PillStaticState { style: PillStyle }
    fn pill_static_view(s: &PillStaticState, _: &mut Cx<PillStaticState>) -> El {
        el().key("root")
            .size(220.0, 40.0)
            .child(text("run @build now").key("t").font(TextStyle::new(14.0, 400.0)).color(Color::WHITE).pill(4..10, s.style))
    }
    let mut pill_60 = Runtime::new(PillStaticState { style: PACED_PILL }, pill_static_view, (220.0, 40.0), Env::new(true, 1.0));
    assert!(!pill_60.frame(0.0));
    let pdue = pill_60.wake_deadline().expect("60 Hz PillStyle arms timer wake");
    assert!((pdue - 1.0 / 60.0).abs() < 1e-4, "expected 60 Hz PillStyle wake (~0.0167s), got {pdue}");

    let mut pill_disp = Runtime::new(PillStaticState { style: FAST_PILL }, pill_static_view, (220.0, 40.0), Env::new(true, 1.0));
    assert!(pill_disp.frame(0.0), "DISPLAY_RATE PillStyle must ride display link");
    assert_ne!(pill_disp.motion.anim_sources() & AnimSource::ICON_ANIM, 0);

    // 3. PillStyle::icon_anim_fps on editable text_input via El::pill_style.
    struct InputState { edit: TextEdit, style: PillStyle }
    fn pill_input_view(s: &InputState, _: &mut Cx<InputState>) -> El {
        let style = s.style;
        el().key("root").size(220.0, 40.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("inp")
                .color(Color::WHITE)
                .pill_style(move |_| style),
        )
    }
    let mut edit = TextEdit::new("run ");
    edit.insert_pill("@build", "build:1");
    let mut input_disp = Runtime::new(InputState { edit, style: FAST_PILL }, pill_input_view, (220.0, 40.0), Env::new(true, 1.0));
    assert!(input_disp.frame(0.0), "DISPLAY_RATE PillStyle on text_input must ride display link");
    assert_ne!(input_disp.motion.anim_sources() & AnimSource::ICON_ANIM, 0);
}
