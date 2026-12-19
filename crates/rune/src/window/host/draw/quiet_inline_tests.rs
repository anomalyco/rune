use super::quiet_app::quiet_gate_runtime_eligible;
use super::{desktop_quiet_redraw_eligible, quiet_step_passive_shape_mode, quiet_tick_eligible};

#[test]
fn quiet_tick_declines_active_scroll_coasting_without_scroll_slots_and_re_admits_at_rest() {
    use crate::window::surface::FrameDecision;
    use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, WheelEvent, col, el};

    // Scrollport with `on_scroll_offset` declines `cycles.scrolls` recording, matching
    // virtualized / observer-driven scrollports that cannot step via `loop_step`.
    fn scroll_view(_: &(), _: &mut Cx<()>) -> El {
        let rows = (0..40).map(|i| {
            el().key(format!("row-{i}"))
                .size(240.0, 32.0)
                .fill(if i % 2 == 0 {
                    Color::WHITE
                } else {
                    Color::WHITE.alpha(0.5)
                })
        });
        col().size(240.0, 160.0).child(
            col()
                .key("list")
                .size(240.0, 160.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .on_scroll_offset(|_| {})
                .gap(4.0)
                .children(rows),
        )
    }

    let mut rt = Runtime::new((), scroll_view, (240.0, 160.0), Env::new(true, 1.0));
    rt.set_live_visible(true);
    rt.frame(0.0);
    let srgb = rt.core().srgb_blend();
    assert!(
        quiet_tick_eligible(rt.core(), FrameDecision::LoopOnly, true, srgb)
            && quiet_gate_runtime_eligible(rt.core()),
        "resting scrollport must remain eligible for Gate::QuietTimer"
    );

    // 1. Notched wheel ease (`WheelEase` + `AnimSource::SCROLL`): both untouched pacing ticks
    //    (`quiet_tick_eligible`) and timer-origin ticks (`quiet_gate_runtime_eligible`) must
    //    decline `Gate::QuietTimer`.
    rt.wheel_event(WheelEvent::new(0.0, -48.0).at(120.0, 80.0).notch(true));
    rt.frame(1.0 / 120.0);
    assert!(
        rt.core().has_active_scroll_coast(),
        "notched wheel ease must report active scroll coasting mid-glide"
    );
    assert!(
        !quiet_tick_eligible(rt.core(), FrameDecision::LoopOnly, true, srgb),
        "active WheelEase coasting must decline Gate::QuietTimer on LoopOnly ticks"
    );
    assert!(
        !quiet_tick_eligible(rt.core(), FrameDecision::Full, true, srgb),
        "active WheelEase coasting must decline Gate::QuietTimer on Full ticks"
    );
    assert!(
        !quiet_gate_runtime_eligible(rt.core()),
        "active WheelEase coasting must decline timer-origin Gate::QuietTimer"
    );

    // Settle the wheel ease to rest -> both gates re-admit cleanly.
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert!(!rt.core().has_active_scroll_coast());
    assert!(
        quiet_tick_eligible(rt.core(), FrameDecision::LoopOnly, true, srgb)
            && quiet_gate_runtime_eligible(rt.core()),
        "settled scrollport must re-admit Gate::QuietTimer after WheelEase finishes"
    );

    // 2. Momentum fling (`ScrollMode::Momentum` + `AnimSource::SCROLL`): must likewise
    //    decline both `quiet_tick_eligible` and `quiet_gate_runtime_eligible` while coasting.
    rt.update(|_, tx| tx.fling("list", [0.0, -900.0]));
    rt.frame(1.0 / 120.0);
    assert!(
        rt.core().has_active_scroll_coast(),
        "active fling momentum must report active scroll coasting"
    );
    assert!(
        !quiet_tick_eligible(rt.core(), FrameDecision::LoopOnly, true, srgb),
        "active Momentum coasting must decline Gate::QuietTimer"
    );
    assert!(
        !quiet_tick_eligible(rt.core(), FrameDecision::Full, true, srgb),
        "active Momentum coasting must decline Gate::QuietTimer on Full ticks"
    );
    assert!(
        !quiet_gate_runtime_eligible(rt.core()),
        "active Momentum coasting must decline timer-origin Gate::QuietTimer"
    );

    for _ in 0..240 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert!(!rt.core().has_active_scroll_coast());
    assert!(
        quiet_tick_eligible(rt.core(), FrameDecision::LoopOnly, true, srgb)
            && quiet_gate_runtime_eligible(rt.core()),
        "settled scrollport must re-admit Gate::QuietTimer after Momentum finishes"
    );
}

#[test]
fn desktop_quiet_redraw_admits_resting_non_expose_and_rejects_expose_or_unshown() {
    assert!(
        desktop_quiet_redraw_eligible(true, true, true, true, false),
        "requested resting Windows/Wayland redraw with shown frame must admit Gate::QuietTimer"
    );
    assert!(
        !desktop_quiet_redraw_eligible(true, true, true, true, true),
        "unsolicited OS/Wayland configure redraw (Redraw::Idle) must always draw and commit"
    );
    assert!(
        !desktop_quiet_redraw_eligible(true, true, false, true, false),
        "unshown / invalidated surface must draw and present"
    );
    assert!(
        !desktop_quiet_redraw_eligible(true, true, true, false, false),
        "OS expose, Win32 repaint_owed, or X11 must never skip native present"
    );
    assert!(
        !desktop_quiet_redraw_eligible(true, false, true, true, false),
        "covered window must not enter desktop quiet redraw"
    );
    assert!(
        !desktop_quiet_redraw_eligible(false, true, true, true, false),
        "macOS/mobile display-link path is handled separately"
    );
}

#[test]
fn virtual_fill_offscreen_batch_matches_presented_visible_digest_without_drawable() {
    use std::borrow::Cow;
    use crate::window::surface::{FrameDecision, Presented, PresentedSurface};
    use crate::{Color, Env, GrowthSpec, Runtime, ScrollSpec, VirtualFill, col, el};

    let keys: Vec<String> = (0..100).map(|i| format!("r{i}")).collect();
    let mut rt = Runtime::new(
        keys,
        |keys: &Vec<String>, _| {
            let list = col()
                .key("rows")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_fill(VirtualFill::Budgeted)
                .virtual_rows(
                    keys.len(),
                    1.0,
                    |k: &Vec<String>, i| Cow::Borrowed(k[i].as_str()),
                    |_: &Vec<String>, i| el().w_full().h(1.0).fill(if i % 2 == 0 { Color::WHITE } else { Color::BLACK }),
                );
            col().key("scroll").w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).child(list)
        },
        (640.0, 20.0),
        Env::new(true, 1.0),
    );
    rt.set_live_visible(true);
    assert!(rt.frame(1.0 / 60.0), "Frame 1 schedules follow-up VIRTUAL_FILL");
    let srgb = rt.core().srgb_blend();
    assert!(quiet_tick_eligible(rt.core(), FrameDecision::Full, true, srgb));

    let cfg = rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width: 640,
        height: 20,
        present_mode: rune_gpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 1,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    };
    let surf = PresentedSurface { swap: 1, has_alpha: false, corners: 0.0 };
    let mut presented = None;
    Presented::settle_with_policy(&mut presented, rt.core(), &cfg, surf, true, None, true, false, true);
    let len_f1 = rt.core().instances.len();

    // Frame 2 mounts clipped off-screen overscan rows with uniform estimated height:
    // non-virtual_fill checks stay strict, while sole virtual_fill settles unchanged without nextDrawable().
    rt.frame(1.0 / 60.0);
    assert!(rt.core().instances.len() > len_f1, "virtual_fill batch must mount offscreen rows");
    assert!(
        !presented.as_ref().unwrap().unchanged_tick_surface(rt.core(), &cfg, surf),
        "non-virtual_fill tick must require full exact instance equality",
    );
    assert!(
        presented.as_ref().unwrap().unchanged_tick_surface_with(rt.core(), &cfg, surf, true),
        "purely off-screen sole virtual_fill batch must settle unchanged without nextDrawable()",
    );

    // Scrolling changes visible rows -> must immediately report changed and draw.
    rt.wheel(100.0, 10.0, -5.0);
    rt.frame(1.0 / 60.0);
    assert!(
        !presented.as_ref().unwrap().unchanged_tick_surface_with(rt.core(), &cfg, surf, true),
        "visible scroll change must fail unchanged check and acquire drawable",
    );
}

#[test]
fn quiet_step_passive_shape_mode_uses_live_only_when_draw_is_guaranteed() {
    use std::cell::Cell;
    use std::rc::Rc;

    use crate::el::PassiveShapeMode;
    use crate::{Color, Env, LiveShape, Runtime, Shape, col, el};

    #[derive(Clone)]
    struct St {
        ls: LiveShape,
        passive_rev: Rc<Cell<u64>>,
    }

    let ls = LiveShape::new(Shape::new().rect([0.0, 0.0, 12.0, 12.0], Color::WHITE));
    let passive_rev = Rc::new(Cell::new(0u64));
    let mut rt = Runtime::new(
        St { ls: ls.clone(), passive_rev: Rc::clone(&passive_rev) },
        |s: &St, _| {
            let rev = Rc::clone(&s.passive_rev);
            let r = Rc::clone(&rev);
            col()
                .size(40.0, 40.0)
                .child(el().size(40.0, 20.0).live_shape(&s.ls))
                .child(el().size(40.0, 20.0).shape_with_rev(rev, move |_, _, sh| {
                    sh.rect([0.0, 0.0, 8.0 + r.get() as f32 * 4.0, 20.0], Color::WHITE)
                }))
        },
        (40.0, 40.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    assert_eq!(
        quiet_step_passive_shape_mode(rt.core(), false),
        PassiveShapeMode::Hold,
        "resting quiet step must hold passive shapes"
    );

    // Speculative conditions (dirty passive/active shape, repaint_pending) can still step to an
    // unchanged frame and must keep `PassiveShapeMode::Hold`.
    passive_rev.set(1);
    assert!(ls.update(|sh| sh.rect([0.0, 0.0, 24.0, 12.0], Color::WHITE)));
    rt.core_mut().paint.repaint_pending = true;
    assert_eq!(
        quiet_step_passive_shape_mode(rt.core(), false),
        PassiveShapeMode::Hold,
        "dirty active/passive shapes and repaint_pending must stay in Hold mode"
    );
    rt.core_mut().paint.repaint_pending = false;

    assert_eq!(
        quiet_step_passive_shape_mode(rt.core(), true),
        PassiveShapeMode::Live,
        "opaque_due guarantees draw and must step in Live mode"
    );
    rt.core_mut().paint.has_compositor_markers = true;
    assert_eq!(
        quiet_step_passive_shape_mode(rt.core(), false),
        PassiveShapeMode::Live,
        "compositor markers guarantee draw and must step in Live mode"
    );
}
