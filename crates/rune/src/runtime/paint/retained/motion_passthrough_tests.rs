//! Real `rt.frame(dt)` settle-frame regression tests for `pose_arm_motion_blocks_open`:
//! verifies neither stale prior-frame `AnimSource::TRACKS` nor stale `AnimSource::LIVE` leaves a
//! stationary retained scrollport uncaptured on the exact frame `rt.frame(dt)` returns `false`,
//! and verifies active `Tween::linear` `live_width` blocks doomed `RetainedRetry` from frame 1.

use std::time::Duration;

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;

use crate::present::{
    FallbackReason, LayerTraits, PopulatedRange, RetainedLayerId, RetainedLayerSpec, ScrollConfig,
};
use crate::runtime::AnimSource;
use crate::{
    Anim, Cx, El, Env, Live, Runtime, ScrollFade, ScrollSpec, Spring, Tween, col, el, row,
};

use super::chrome_tests::{BG, BOX_BG, THUMB_C};

fn has_close_memo<S>(rt: &Runtime<S>, id: RetainedLayerId) -> bool {
    rt.core()
        .paint
        .keep
        .or_init()
        .retained
        .close_ineligible
        .iter()
        .flatten()
        .any(|m| m.id == id)
}

fn seed_stale_close_memo<S>(rt: &mut Runtime<S>, id: RetainedLayerId) {
    rt.core_mut().record_close_ineligible_memo(
        id,
        [0.0, 0.0],
        [360.0, 200.0],
        LayerTraits::SUPPORTED_2D,
        FallbackReason::StickyOverlap,
    );
    rt.core().record_close_memo_digest(id, 0xdead, 0xbeef);
}

fn scroll_spec(id: RetainedLayerId) -> RetainedLayerSpec {
    RetainedLayerSpec::new(id).with_scroll(ScrollConfig::vertical(
        PopulatedRange::vertical(0.0, 800.0),
        0.0,
    ))
}

#[test]
fn scene_track_settle_evicting_close_memo_captures_on_final_frame() {
    const ID: RetainedLayerId = RetainedLayerId(48);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                el().key("badge")
                    .absolute(0.0, 0.0)
                    .size(40.0, 20.0)
                    .fill(THUMB_C),
            )
            .child(
                col()
                    .key("vp")
                    .absolute(0.0, 30.0)
                    .size(240.0, 140.0)
                    .fill(BOX_BG)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(el().w_full().h(600.0).fill(BOX_BG))
                    .retained_layer(scroll_spec(ID)),
            )
    }

    let mut rt = Runtime::new((), view, (260.0, 190.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    let _ = rt.frame(0.0);
    assert!(rt.present_layer_content(ID).is_some());
    let badge_id = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("badge"))
        .unwrap()
        .id;

    rt.core_mut().scene.animate(
        badge_id,
        rune_motion::prop::OPACITY,
        0.5,
        Anim::new(rune_motion::Curve::linear(0.06)),
    );
    assert!(rt.frame(0.02));
    assert_ne!(rt.core().motion.anim_sources() & AnimSource::TRACKS, 0);

    // Mid-flight: evicting a stale memo while the non-chrome track is still moving passes through.
    seed_stale_close_memo(&mut rt, ID);
    rt.core_mut().paint.repaint_pending = true;
    assert!(rt.frame(0.01));
    assert!(rt.present_layer_content(ID).is_none());
    assert!(!has_close_memo(&rt, ID));
    assert_ne!(rt.core().motion.anim_sources() & AnimSource::TRACKS, 0);

    // Settle frame: prior-frame `AnimSource::TRACKS` is still set entering `build()`, yet the
    // track finishes this tick, so evicting a stale memo must still capture and arm on the exact
    // frame `rt.frame` returns `false`.
    seed_stale_close_memo(&mut rt, ID);
    rt.core_mut().paint.repaint_pending = true;
    assert!(!rt.frame(0.10));
    assert_eq!(rt.core().motion.anim_sources() & AnimSource::TRACKS, 0);
    assert!(!has_close_memo(&rt, ID));
    assert!(rt.present_layer_content(ID).is_some());
    assert!(rt.present_arm_pose_headless([260, 190]).is_ok());
}

#[test]
fn live_tween_blocks_from_frame_one_and_captures_on_exact_settle_frame() {
    const ID: RetainedLayerId = RetainedLayerId(49);
    struct State {
        side_tw: Tween<f32>,
        overlap: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut vp = col()
            .key("vp")
            .grow(1.0)
            .h_full()
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .scroll_fade(ScrollFade::strength(16.0))
            .child(el().w_full().h(500.0).fill(BOX_BG));
        if s.overlap {
            vp = vp.child(
                el().key("b")
                    .absolute(20.0, 10.0)
                    .size(120.0, 200.0)
                    .radius(8.0)
                    .fill(THUMB_C),
            );
        }
        el().w_full().h_full().fill(BG).child(
            row()
                .w_full()
                .h_full()
                .child(el().key("side").live_width(&s.side_tw).h_full())
                .child(vp.retained_layer(scroll_spec(ID))),
        )
    }

    // 1. Ineligible overlapping `scroll_fade` skips `RetainedRetry` starting on frame 1 (dt = 0)
    //    because `AnimSource::LIVE` is synced before `build()`.
    let mut rt_bad = Runtime::new(
        State {
            side_tw: Tween::linear(40.0_f32, 140.0_f32, Duration::from_millis(120)),
            overlap: true,
        },
        view,
        (360.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_bad.set_system_reduced_motion(false);
    assert!(rt_bad.frame(0.0));
    assert_eq!(rt_bad.core().last_frame_paint_passes(), 1);
    assert_eq!(
        rt_bad
            .core()
            .paint
            .keep
            .or_init()
            .stats
            .retained_retry_frames,
        0
    );
    assert!(rt_bad.present_layer_content(ID).is_none());

    // 2. Eligible scrollport stays in pass-through on every active tween frame and captures + arms
    //    on the exact frame `rt.frame` returns `false` (no stale `AnimSource::LIVE`).
    let mut rt_ok = Runtime::new(
        State {
            side_tw: Tween::linear(40.0_f32, 140.0_f32, Duration::from_millis(120)),
            overlap: false,
        },
        view,
        (360.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_ok.set_system_reduced_motion(false);
    assert!(rt_ok.frame(0.0));
    assert_ne!(rt_ok.core().motion.anim_sources() & AnimSource::LIVE, 0);
    assert!(rt_ok.present_layer_content(ID).is_none());

    let (mut moving_frames, mut settled) = (0usize, false);
    for _ in 0..60 {
        if rt_ok.frame(1.0 / 60.0) {
            moving_frames += 1;
            assert!(rt_ok.present_layer_content(ID).is_none());
            assert_eq!(rt_ok.core().last_frame_paint_passes(), 1);
        } else {
            settled = true;
            assert_eq!(rt_ok.core().motion.anim_sources() & AnimSource::LIVE, 0);
            assert!(!has_close_memo(&rt_ok, ID));
            assert!(rt_ok.present_layer_content(ID).is_some());
            assert!(rt_ok.present_arm_pose_headless([360, 200]).is_ok());
            break;
        }
    }
    assert!(
        moving_frames >= 5 && settled,
        "moving={moving_frames} settled={settled}"
    );
    assert_eq!(
        rt_ok
            .core()
            .paint
            .keep
            .or_init()
            .stats
            .retained_retry_frames,
        0
    );
}

#[test]
fn live_width_spring_with_layout_read_captures_on_exact_settle_frame() {
    const ID: RetainedLayerId = RetainedLayerId(50);
    struct State {
        side_w: Live<f32>,
    }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        let _ = cx.layout_size("side");
        let vp = col()
            .key("vp")
            .grow(1.0)
            .h_full()
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .scroll_fade(ScrollFade::strength(16.0))
            .child(el().w_full().h(500.0).fill(BOX_BG))
            .retained_layer(scroll_spec(ID));
        el().w_full().h_full().fill(BG).child(
            row()
                .w_full()
                .h_full()
                .child(
                    el().key("side")
                        .live_width(s.side_w.smooth(Spring::new(0.12, 0.0)))
                        .h_full(),
                )
                .child(vp),
        )
    }

    let side_w = Live::new(40.0_f32);
    let mut rt = Runtime::new(
        State {
            side_w: side_w.clone(),
        },
        view,
        (360.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    let _ = rt.frame(0.0);
    for _ in 0..10 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert!(rt.present_arm_pose_headless([360, 200]).is_ok());

    side_w.set(140.0);
    let (mut saw_live, mut settled) = (false, false);
    for _ in 0..300 {
        let animating = rt.frame(1.0 / 60.0);
        let live_on = (rt.core().motion.anim_sources() & AnimSource::LIVE) != 0;
        saw_live |= live_on;
        if animating {
            if rt.core().frame.live_size_springs || live_on {
                assert!(rt.present_layer_content(ID).is_none());
                assert_eq!(rt.core().last_frame_paint_passes(), 1);
            }
        } else {
            settled = true;
            assert!(!rt.core().frame.live_size_springs);
            assert!(!live_on);
            assert!(!has_close_memo(&rt, ID));
            assert!(rt.present_layer_content(ID).is_some());
            assert!(rt.present_arm_pose_headless([360, 200]).is_ok());
            break;
        }
    }
    assert!(saw_live && settled, "saw_live={saw_live} settled={settled}");
    assert_eq!(
        rt.core().paint.keep.or_init().stats.retained_retry_frames,
        0
    );
}

#[test]
fn stationary_blur_free_same_axis_inner_scroll_fade_admits_pose_while_active_and_blur_reject() {
    const ID: RetainedLayerId = RetainedLayerId(901);
    const ID_BLUR: RetainedLayerId = RetainedLayerId(902);

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let spec = RetainedLayerSpec::new(ID)
            .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 380.0), 0.0));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("outer")
                .absolute(10.0, 10.0)
                .size(200.0, 160.0)
                .scroll(ScrollSpec::default())
                .scroll_fade(ScrollFade::strength(16.0))
                .child(
                    col()
                        .key("inner-v-fade")
                        .size(180.0, 80.0)
                        .scroll(ScrollSpec::default())
                        .scroll_edge_fade(24.0)
                        .child(el().size(180.0, 260.0).fill(BOX_BG)),
                )
                .child(el().size(180.0, 300.0).fill(THUMB_C))
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new((), view, (240.0, 200.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    let _ = rt.frame(0.0);
    for _ in 0..40 {
        if !rt.frame(1.0 / 120.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
    let outer_idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("outer"))
        .expect("outer scrollport");
    assert!(
        !rt.core().subtree_has_static_fallback_trait(outer_idx),
        "stationary blur-free same-axis inner scroll_edge_fade must not flag static fallback"
    );
    let content = rt
        .present_layer_content(ID)
        .expect("stationary blur-free same-axis inner scroll_edge_fade must admit retention");
    assert!(
        content.scroll_fade.is_some(),
        "outer certifiable root scroll_fade must remain certified alongside stationary inner fade"
    );
    assert!(
        content.instances.iter().any(|inst| inst.fade != [0; 4]),
        "stationary inner scroll_edge_fade must emit faded instances inside the retained slice"
    );
    assert!(
        rt.present_arm_pose_headless([240, 200]).is_ok(),
        "outer scrollport with stationary blur-free same-axis inner fade must arm PoseOnly"
    );

    // Actively gliding the same-axis inner scroller must fail closed immediately.
    rt.update(|_, tx| tx.scroll_to("inner-v-fade", 0.0, 80.0));
    let _ = rt.frame(1.0 / 120.0);
    assert!(
        rt.core().subtree_has_static_fallback_trait(outer_idx),
        "actively gliding same-axis inner scroll_edge_fade must flag static fallback"
    );
    assert!(
        rt.present_layer_content(ID).is_none(),
        "actively gliding same-axis inner scroll_edge_fade must reject outer retention"
    );
    assert!(rt.present_arm_pose_headless([240, 200]).is_err());

    // Stationary same-axis inner scroller with progressive blur must stay rejected.
    let mut rt_blur = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let spec = RetainedLayerSpec::new(ID_BLUR).with_scroll(ScrollConfig::vertical(
                PopulatedRange::vertical(0.0, 380.0),
                0.0,
            ));
            el().w_full().h_full().fill(BG).child(
                col()
                    .key("outer-blur")
                    .absolute(10.0, 10.0)
                    .size(200.0, 160.0)
                    .scroll(ScrollSpec::default())
                    .child(
                        col()
                            .key("inner-v-blur")
                            .size(180.0, 80.0)
                            .scroll(ScrollSpec::default())
                            .scroll_fade(ScrollFade::strength(24.0).blur(4.0))
                            .child(el().size(180.0, 260.0).fill(BOX_BG)),
                    )
                    .child(el().size(180.0, 300.0).fill(THUMB_C))
                    .retained_layer(spec),
            )
        },
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    let _ = rt_blur.frame(0.0);
    let blur_idx = rt_blur
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("outer-blur"))
        .expect("outer-blur scrollport");
    assert!(rt_blur.core().subtree_has_static_fallback_trait(blur_idx));
    assert!(rt_blur.present_layer_content(ID_BLUR).is_none());
}

#[test]
fn close_ineligible_memo_fast_path_skips_detect_subtree_traits() {
    use rune_runtime_paint::runtime::paint::retained::fallback::traits::detect_subtree_traits_calls;

    const ID_MEMO: RetainedLayerId = RetainedLayerId(903);
    fn view(changed: &bool, _: &mut Cx<bool>) -> El {
        let spec = RetainedLayerSpec::new(ID_MEMO)
            .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 320.0), 0.0));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("outer")
                .absolute(10.0, 10.0)
                .size(200.0, 140.0)
                .scroll(ScrollSpec::default())
                .child(el().key(if *changed { "b" } else { "a" }).size(180.0, 320.0).fill(BOX_BG))
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new(false, view, (240.0, 180.0), Env::new(true, 1.0));
    let _ = rt.frame(0.0);
    let vp_idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("outer"))
        .expect("outer scrollport");

    let before_unmemoized = detect_subtree_traits_calls();
    rt.core_mut().build();
    assert!(
        detect_subtree_traits_calls() > before_unmemoized,
        "unmemoized scrollport build must run detect_subtree_traits"
    );

    let env = rt.core().close_ineligible_memo_env(vp_idx);
    let digest = rt.core().close_ineligible_memo_digest(vp_idx);
    rt.core_mut().record_close_ineligible_memo(
        ID_MEMO,
        [0.0, 0.0],
        [200.0, 140.0],
        LayerTraits::SUPPORTED_2D,
        FallbackReason::StickyOverlap,
    );
    rt.core().record_close_memo_digest(ID_MEMO, env, digest);

    let before_memo = detect_subtree_traits_calls();
    rt.core_mut().build();
    assert_eq!(
        detect_subtree_traits_calls(),
        before_memo,
        "matching close_ineligible_memo must skip detect_subtree_traits"
    );
    assert!(has_close_memo(&rt, ID_MEMO));
    assert!(rt.present_layer_content(ID_MEMO).is_none());

    let before_inval = detect_subtree_traits_calls();
    rt.update(|changed, tx| {
        *changed = true;
        tx.instant();
    });
    let _ = rt.frame(1.0 / 60.0);
    assert!(
        detect_subtree_traits_calls() > before_inval,
        "invalidated close_ineligible_memo must re-run detect_subtree_traits"
    );
    assert!(!has_close_memo(&rt, ID_MEMO));
    assert!(rt.present_layer_content(ID_MEMO).is_some());

    // Activating a same-axis inner faded scroller must bypass the memo skip (without evicting it).
    const ID_INNER: RetainedLayerId = RetainedLayerId(904);
    let mut rt_inner = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let spec = RetainedLayerSpec::new(ID_INNER).with_scroll(ScrollConfig::vertical(
                PopulatedRange::vertical(0.0, 380.0),
                0.0,
            ));
            el().w_full().h_full().fill(BG).child(
                col()
                    .key("outer-inner")
                    .absolute(10.0, 10.0)
                    .size(200.0, 160.0)
                    .scroll(ScrollSpec::default())
                    .child(
                        col()
                            .key("inner-fade")
                            .size(180.0, 80.0)
                            .scroll(ScrollSpec::default())
                            .scroll_edge_fade(24.0)
                            .child(el().size(180.0, 260.0).fill(BOX_BG)),
                    )
                    .child(el().size(180.0, 300.0).fill(THUMB_C))
                    .retained_layer(spec),
            )
        },
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_inner.set_system_reduced_motion(false);
    let _ = rt_inner.frame(0.0);
    for _ in 0..40 {
        if !rt_inner.frame(1.0 / 120.0) && rt_inner.wake_deadline().is_none() {
            break;
        }
    }
    let outer_idx = rt_inner
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("outer-inner"))
        .expect("outer-inner");
    let inner_id = rt_inner
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("inner-fade"))
        .expect("inner-fade")
        .id;
    let env = rt_inner.core().close_ineligible_memo_env(outer_idx);
    let digest = rt_inner.core().close_ineligible_memo_digest(outer_idx);
    rt_inner.core_mut().record_close_ineligible_memo(
        ID_INNER,
        [0.0, 0.0],
        [200.0, 160.0],
        LayerTraits::SUPPORTED_2D,
        FallbackReason::StickyOverlap,
    );
    rt_inner.core().record_close_memo_digest(ID_INNER, env, digest);

    let before_still = detect_subtree_traits_calls();
    rt_inner.core_mut().build();
    assert_eq!(
        detect_subtree_traits_calls(),
        before_still,
        "stationary inner faded scroller must still skip detect_subtree_traits"
    );

    rt_inner.update(|_, tx| tx.scroll_to("inner-fade", 0.0, 80.0));
    let _ = rt_inner.frame(1.0 / 120.0);
    assert!(rt_inner.core().inner_scroller_active(inner_id));
    assert!(has_close_memo(&rt_inner, ID_INNER));
    let before_active = detect_subtree_traits_calls();
    rt_inner.core_mut().build();
    assert!(
        detect_subtree_traits_calls() > before_active,
        "active same-axis inner faded scroller must fall through to detect_subtree_traits"
    );
}
