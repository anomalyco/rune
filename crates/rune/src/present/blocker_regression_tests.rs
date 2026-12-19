//! Regression tests covering faded-ancestor layer closing, off-screen/scrolled-off capture,
//! in-place bounds updates preserving scroll and springs, live-pose fallback continuity,
//! secondary hit consumers, fail-closed `overlay_occluders` overflow, settled `FrameId`
//! re-presentation lifecycle, `SurfaceDraw` equal-slot z-order, versioned-shape splicing guard,
//! in-place `attach_host_waker`, duplicate IDs, trait completeness, and dead-worker recovery.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use rune_motion::{Decay, Spring, Vec2};
use rune_paint::{Instance, Kind};

use rune_present::composite::{CompositeShift, CompositeShifts};
use super::RetainedLayerSpec;
use super::PresenterFeedback;
use super::FrameStatus;
use super::{PopulatedRange, PresentRect};
use super::{PropertyUpdate, ScrollReport};
use super::{HitOutcome, HitQuery};
use super::{FallbackReason, LayerTraits, RetainedLayerId, ScrollConfig};
use crate::{Color, Cx, El, Env, Phase, PresentedOutcome, Runtime, col, el};

const BG: Color = Color {
    r: 0.05,
    g: 0.06,
    b: 0.09,
    a: 1.0,
};
const RED: Color = Color {
    r: 0.85,
    g: 0.22,
    b: 0.25,
    a: 1.0,
};
const BLUE: Color = Color {
    r: 0.20,
    g: 0.48,
    b: 0.92,
    a: 1.0,
};
const GREEN: Color = Color {
    r: 0.18,
    g: 0.72,
    b: 0.42,
    a: 1.0,
};
const WHITE: Color = Color {
    r: 1.0,
    g: 1.0,
    b: 1.0,
    a: 1.0,
};

fn click_at<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) {
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    let _ = rt.frame(0.0);
}

fn assert_balanced_layers(instances: &[Instance], label: &str) {
    let mut depth = 0i32;
    for inst in instances {
        match inst.kind() {
            Some(Kind::Layer) => depth += 1,
            Some(Kind::LayerEnd) => {
                depth -= 1;
                assert!(depth >= 0, "{label}: unmatched Kind::LayerEnd");
            }
            _ => {}
        }
    }
    assert_eq!(
        depth, 0,
        "{label}: unclosed Kind::Layer scope (depth={depth})"
    );
}

#[test]
fn b1_faded_ancestor_wrapping_retained_layer_stays_balanced_and_preserves_opacity() {
    struct State {
        empty_child: bool,
        trailing_sibling: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut inner = el().key("ret").size(80.0, 40.0);
        if !s.empty_child {
            inner = inner
                .fill(RED)
                .child(el().key("kid").size(20.0, 20.0).fill(BLUE));
        }
        let mut faded = el()
            .key("faded_parent")
            .size(160.0, 80.0)
            .opacity(0.5)
            .child(inner.retained_layer(
                RetainedLayerSpec::new(RetainedLayerId(1)).with_translation(Vec2::new(25.0, 0.0)),
            ));
        if s.trailing_sibling {
            faded = faded.child(el().key("sib").size(30.0, 30.0).fill(GREEN));
        }
        el().w_full().h_full().fill(BG).child(faded)
    }

    for (empty_child, trailing_sibling) in
        [(false, false), (false, true), (true, false), (true, true)]
    {
        let label = format!("empty={empty_child}, trailing={trailing_sibling}");
        let mut rt = Runtime::new(
            State {
                empty_child,
                trailing_sibling,
            },
            view,
            (320.0, 200.0),
            Env::new(true, 1.0),
        );
        let _ = rt.frame(0.0);
        assert_balanced_layers(&rt.instances, &label);
        if !empty_child {
            // Ancestor's 0.5 opacity Kind::Layer must stay present and enclose the retained slice!
            let begin = rt
                .instances
                .iter()
                .position(|i| i.kind() == Some(Kind::Layer) && (i.fill[3] - 0.5).abs() < 1e-4)
                .unwrap_or_else(|| panic!("{label}: missing faded ancestor Kind::Layer"));
            let end = rt
                .instances
                .iter()
                .rposition(|i| i.kind() == Some(Kind::LayerEnd))
                .unwrap();
            assert!(
                end > begin + 1,
                "{label}: retained instances must sit inside faded ancestor"
            );
            // Retained slice itself must have balanced inner layers (no stolen ancestor LayerEnd!).
            let content = rt.present_layer_content(RetainedLayerId(1)).unwrap();
            assert_balanced_layers(&content.instances, &format!("{label} captured"));
        }
        // Second frame exercises PaintKeep restore + swap without panic.
        rt.invalidate();
        let _ = rt.frame(0.016);
        assert_balanced_layers(&rt.instances, &format!("{label} frame 2"));
    }
}

#[test]
fn b2_captures_scrolled_off_rows_and_offscreen_drawer_without_viewport_culling() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let rows = (0..18).map(|i| {
            el().key(format!("r{i}"))
                .size(200.0, 44.0)
                .fill(if i % 2 == 0 { RED } else { BLUE })
        });
        let scroll_spec = RetainedLayerSpec::new(RetainedLayerId(10)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, 960.0), 0.0),
        );
        // Drawer starts wholly off-screen at x=-180, translated on-screen by +200 -> x=20.
        let drawer_spec =
            RetainedLayerSpec::new(RetainedLayerId(11)).with_translation(Vec2::new(200.0, 0.0));
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                col()
                    .key("list")
                    .absolute(0.0, 0.0)
                    .size(200.0, 180.0)
                    .gap(6.0)
                    .children(rows)
                    .retained_layer(scroll_spec),
            )
            .child(
                el().key("drawer")
                    .absolute(-180.0, 10.0)
                    .size(120.0, 80.0)
                    .fill(GREEN)
                    .retained_layer(drawer_spec),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 220.0), Env::new(true, 1.0));
    let _ = rt.frame(0.0);

    let list_content = rt.present_layer_content(RetainedLayerId(10)).unwrap();
    let row_rects = list_content
        .instances
        .iter()
        .filter(|i| (i.rect[2] - 200.0).abs() < 1e-2 && (i.rect[3] - 44.0).abs() < 1e-2)
        .count();
    assert_eq!(
        row_rects, 18,
        "all 18 rows inside PopulatedRange must be captured beyond 220pt viewport"
    );

    // Bottom row at y = 17 * 50 = 850 must enter the visible window after scrolling down by 700.
    let _ = rt.present_send_property(PropertyUpdate::ScrollDelta {
        id: RetainedLayerId(10),
        delta: Vec2::new(0.0, 700.0),
    });
    assert!(
        rt.instances
            .iter()
            .any(|i| (i.rect[3] - 44.0).abs() < 1e-2 && (i.rect[1] - 150.0).abs() < 1.0),
        "scrolled-off row #17 must render at y=150 after +700 scroll delta"
    );

    // Off-screen drawer captured and translated onto screen at x=20.
    let drawer_content = rt.present_layer_content(RetainedLayerId(11)).unwrap();
    assert!(
        !drawer_content.instances.is_empty(),
        "off-screen drawer must not be culled at capture"
    );
    assert!(
        rt.instances
            .iter()
            .any(|i| (i.rect[0] - 20.0).abs() < 1e-2 && (i.rect[2] - 120.0).abs() < 1e-2)
    );
}

#[test]
fn b3_bounds_and_clip_update_preserves_scroll_offset_and_active_spring() {
    struct LayoutState {
        box_h: f32,
        box_x: f32,
        tx: f32,
    }
    fn view(s: &LayoutState, _: &mut Cx<LayoutState>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(20))
            .with_translation_spring(Vec2::new(s.tx, 0.0), Spring::new(0.4, 0.0))
            .with_scroll(
                ScrollConfig::vertical(PopulatedRange::vertical(0.0, 1200.0), 0.0)
                    .with_decay(Decay { rate: 1.5 }),
            );
        el().w_full().h_full().fill(BG).child(
            el().key("pane")
                .absolute(s.box_x, 0.0)
                .size(200.0, s.box_h)
                .fill(BLUE)
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new(
        LayoutState {
            box_h: 200.0,
            box_x: 10.0,
            tx: 0.0,
        },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);

    // Scroll down to y=420 and start a translation spring toward +200.
    let _ = rt.present_send_property(PropertyUpdate::ScrollDelta {
        id: RetainedLayerId(20),
        delta: Vec2::new(0.0, 420.0),
    });
    rt.state.tx = 200.0;
    rt.invalidate();
    let _ = rt.frame(0.0);
    let _ = rt.frame(0.05);
    let mid_before = *rt
        .present_latest_frame()
        .unwrap()
        .layer(RetainedLayerId(20))
        .unwrap();
    assert!((mid_before.scroll_offset.y - 420.0).abs() < 1e-2);
    assert!(mid_before.translation.x > 1.0 && mid_before.translation.x < 199.0);
    assert!(mid_before.has_active_motion);

    // Trigger sibling relayout changing both `base_bounds.x` and `base_bounds.h`.
    rt.state.box_x = 30.0;
    rt.state.box_h = 260.0;
    rt.invalidate();
    let _ = rt.frame(0.016);
    let after = *rt
        .present_latest_frame()
        .unwrap()
        .layer(RetainedLayerId(20))
        .unwrap();
    assert!(
        (after.scroll_offset.y - 420.0).abs() < 1e-2,
        "bounds change must preserve scroll offset instead of resetting to 0 (got {})",
        after.scroll_offset.y
    );
    assert!(
        after.has_active_motion
            && after.translation.x < 199.0
            && after.translation.x >= mid_before.translation.x,
        "bounds change must keep active spring gliding (before={}, after={})",
        mid_before.translation.x,
        after.translation.x
    );
}

#[test]
fn b4_fallback_preserves_live_scroll_and_hides_zero_opacity_layer() {
    struct State {
        fallback: bool,
        opacity: f32,
        row_clicks: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut spec = RetainedLayerSpec::new(RetainedLayerId(30))
            .with_translation(Vec2::new(40.0, 0.0))
            .with_opacity(s.opacity)
            .with_scroll(ScrollConfig::vertical(
                PopulatedRange::vertical(0.0, 800.0),
                0.0,
            ));
        if s.fallback {
            spec = spec.with_traits(LayerTraits::SUPPORTED_2D.with_composing_ime());
        }
        el().w_full().h_full().fill(BG).child(
            el().key("pane")
                .absolute(10.0, 20.0)
                .size(160.0, 120.0)
                .child(
                    el().key("deep_btn")
                        .absolute(0.0, 300.0)
                        .size(160.0, 40.0)
                        .fill(RED)
                        .on_press(|s: &mut State| s.row_clicks += 1),
                )
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new(
        State {
            fallback: false,
            opacity: 0.6,
            row_clicks: 0,
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    // Scroll down 280 so deep_btn (local y=300..340) lands inside pane at window y=40..80, x=50..210.
    let _ = rt.present_send_property(PropertyUpdate::ScrollDelta {
        id: RetainedLayerId(30),
        delta: Vec2::new(0.0, 280.0),
    });

    // Trigger IME fallback: scrolled row MUST stay at window y=40..80, x=50..210 with opacity 0.6!
    rt.state.fallback = true;
    rt.invalidate();
    let _ = rt.frame(0.0);
    assert!(rt.present_layer_content(RetainedLayerId(30)).is_none());
    assert!(
        rt.instances
            .iter()
            .any(|i| i.kind() == Some(Kind::Layer) && (i.fill[3] - 0.6).abs() < 1e-3),
        "fallback must preserve isolated group opacity 0.6"
    );
    click_at(&mut rt, 100.0, 60.0);
    assert_eq!(
        rt.state.row_clicks, 1,
        "fallback must keep live scroll+translation hit position"
    );

    // Multi-frame fallback with opacity == 0.0 must emit no red rect and accept no clicks!
    rt.state.opacity = 0.0;
    rt.invalidate();
    let _ = rt.frame(0.0);
    assert!(
        !rt.instances
            .iter()
            .any(|i| (i.rect[2] - 160.0).abs() < 1e-2 && (i.rect[3] - 40.0).abs() < 1e-2),
        "opacity 0.0 fallback must never reveal hidden content"
    );
    click_at(&mut rt, 100.0, 60.0);
    assert_eq!(rt.state.row_clicks, 1);
}

#[test]
fn b5_hover_change_wheel_help_hit_regions_and_collect_hits_honor_presented_frame() {
    struct State {
        hover_events: Vec<bool>,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().fill(BG).child(
            el().key("ret_box")
                .absolute(10.0, 10.0)
                .size(100.0, 50.0)
                .fill(BLUE)
                .hit()
                .help("Retained tip")
                .on_hover_change(|s: &mut State, inside, _| s.hover_events.push(inside))
                .retained_layer(
                    RetainedLayerSpec::new(RetainedLayerId(40))
                        .with_translation(Vec2::new(150.0, 40.0)),
                ),
        )
    }

    let mut rt = Runtime::new(
        State {
            hover_events: Vec::new(),
        },
        view,
        (400.0, 240.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);

    // 1. `hit_regions()` reports live presented `.hit()` rect [160, 50, 260, 100] (not empty/base!).
    assert_eq!(rt.hit_regions(), &[[160.0, 50.0, 260.0, 100.0]]);

    // 2. `on_hover_change` fires at presented position (200, 70), NOT base (40, 30).
    rt.pointer_move(40.0, 30.0);
    let _ = rt.frame(0.0);
    assert!(rt.state.hover_events.is_empty());
    rt.pointer_move(200.0, 70.0);
    let _ = rt.frame(0.0);
    assert_eq!(rt.state.hover_events, vec![true]);

    // 3. `find_wheel_hit_at`, `top_help_at`, and `collect_hits_at(true, true)` find presented node.
    let ret_idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.path == "ret_box" || n.path.ends_with("/ret_box"))
        .unwrap();
    let ret_id = rt.core().tree.nodes[ret_idx].id;
    let (wheel_old, _, _) = rt.core().test_probe_presented_hits(40.0, 30.0);
    let (wheel_new, help_new, both) = rt.core().test_probe_presented_hits(200.0, 70.0);
    assert_ne!(wheel_old, Some(ret_id));
    assert_eq!(wheel_new, Some(ret_id));
    assert_eq!(help_new, Some(ret_id));
    assert!(
        both.contains(&ret_idx),
        "collect_hits_at(true, true) must include retained target"
    );

    // 4. Presenter-only recomposite updates `hit_regions()` without rebuilding view!
    let _ = rt.present_send_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(40),
        target: Vec2::new(200.0, 60.0),
        spring: None,
    });
    assert_eq!(rt.hit_regions(), &[[210.0, 70.0, 310.0, 120.0]]);
}

#[cfg(target_os = "windows")]
#[test]
fn b5_windows_titlebar_drag_hits_keep_retained_controls_in_htclient() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full().h_full().child(
            el().key("bar")
                .absolute(0.0, 0.0)
                .size(400.0, 44.0)
                .window_drag()
                .child(
                    el().key("btn")
                        .absolute(10.0, 6.0)
                        .size(60.0, 32.0)
                        .on_press(|_: &mut ()| {})
                        .retained_layer(
                            RetainedLayerSpec::new(RetainedLayerId(41))
                                .with_translation(Vec2::new(100.0, 0.0)),
                        ),
                ),
        )
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    let _ = rt.frame(0.0);
    let drag_hits = rt.core().window_drag_hits();
    assert!(
        drag_hits.iter().any(|h| !h.drag
            && (h.rect[0] - 110.0).abs() < 1e-2
            && (h.rect[2] - 170.0).abs() < 1e-2),
        "retained button translated over titlebar must emit non-drag HTCLIENT hit: {drag_hits:?}"
    );
}

#[test]
fn b6_overlay_occluders_past_512_fails_closed_and_topmost_popover_wins() {
    struct State {
        ret_clicks: u32,
        popover_clicks: u32,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        let mut root = el().w_full().h_full().fill(BG).child(
            el().key("ret")
                .absolute(20.0, 20.0)
                .size(120.0, 80.0)
                .fill(RED)
                .on_press(|s: &mut State| s.ret_clicks += 1)
                .retained_layer(RetainedLayerSpec::new(RetainedLayerId(50))),
        );
        // 600 distinct higher-z hit controls overflowing MAX_OVERLAY_OCCLUDERS (512).
        for i in 0..600usize {
            let x = 200.0 + (i % 30) as f32 * 4.0;
            let y = 10.0 + (i / 30) as f32 * 4.0;
            root = root.child(
                el().key(format!("occ_{i}"))
                    .absolute(x, y)
                    .size(3.0, 3.0)
                    .hit(),
            );
        }
        // Topmost popover directly over the retained layer at z=601.
        root.child(
            el().key("top_popover")
                .absolute(10.0, 10.0)
                .size(140.0, 100.0)
                .fill(BLUE)
                .on_press(|s: &mut State| s.popover_clicks += 1),
        )
    }

    let mut rt = Runtime::new(
        State {
            ret_clicks: 0,
            popover_clicks: 0,
        },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    let content = rt.present_layer_content(RetainedLayerId(50)).unwrap();
    assert!(
        content.occluders_overflowed,
        "600 distinct occluders must set fail-closed overflow flag"
    );
    assert_eq!(content.overlay_occluders.len(), 512);
    assert!(matches!(
        rt.present_hit_test(&HitQuery::press(Vec2::new(60.0, 50.0), rt.clock)),
        HitOutcome::Miss { .. }
    ));

    click_at(&mut rt, 60.0, 50.0);
    assert_eq!(rt.state.popover_clicks, 1);
    assert_eq!(rt.state.ret_clicks, 0);
}

#[test]
fn b7_settled_frame_re_presentation_preserves_first_confirm_target_and_sibling_discard() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full().h_full().fill(BG).child(
            el().key("card")
                .absolute(10.0, 10.0)
                .size(80.0, 40.0)
                .fill(GREEN)
                .retained_layer(RetainedLayerSpec::new(RetainedLayerId(60))),
        )
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    let _ = rt.frame(0.0);
    let fid = rt.present_latest_frame().unwrap().frame_id;
    let epoch = rt.core().paint.present.as_deref().unwrap().epoch();
    let t_first = epoch + Duration::from_millis(8);
    let t_later = epoch + Duration::from_millis(40);
    let t_scan1 = epoch + Duration::from_millis(12);
    let t_scan2 = epoch + Duration::from_millis(55);

    {
        let bridge = rt.core_mut().paint.present.as_deref_mut().unwrap();
        // Present same settled FrameId twice (drawable 201 and superseding drawable 202).
        bridge.note_host_frame_encoded(Some(1), Some(201), Some(t_first));
        bridge.note_host_frame_encoded(Some(2), Some(202), Some(t_later));
    }
    // Second encode must NOT push target_present_s forward to t_later!
    let target_s = rt.present_frame_timing(fid).unwrap().target_present_s;
    assert!(
        (target_s - 0.008).abs() < 1e-4,
        "target_present must stamp once per FrameId, got {target_s}"
    );

    // Wayland discards superseded drawable 201 while sibling 202 is still pending -> stays Submitted!
    assert!(
        !rt.core_mut()
            .paint
            .present
            .as_deref_mut()
            .unwrap()
            .apply_drawable_outcome(201, PresentedOutcome::Discarded)
    );
    assert_eq!(rt.present_frame_status(fid), Some(FrameStatus::Submitted));

    // Sibling 202 confirms at t_scan1 -> upgrades to Confirmed(0.012).
    assert!(
        rt.core_mut()
            .paint
            .present
            .as_deref_mut()
            .unwrap()
            .apply_drawable_outcome(202, PresentedOutcome::Presented(Some(t_scan1)))
    );
    assert_eq!(rt.present_frame_status(fid), Some(FrameStatus::Confirmed));
    let stats1 = rt.present_stats().unwrap().confirmed_frames;

    // Third drawable confirmation for same FrameId must keep first scanout time (0.012).
    assert!(!rt.present_confirm_frame(fid, t_scan2.saturating_duration_since(epoch).as_secs_f64()));
    let confirmed_s = rt
        .present_frame_timing(fid)
        .unwrap()
        .confirmed_present_s
        .unwrap();
    assert!(
        (confirmed_s - 0.012).abs() < 1e-4,
        "first confirm must win, got {confirmed_s}"
    );
    assert_eq!(rt.present_stats().unwrap().confirmed_frames, stats1);
}

#[test]
fn b8_surface_offset_preserves_video_before_retained_layer_at_equal_z_slot() {
    let shifts = CompositeShifts {
        entries: vec![CompositeShift {
            z_slot: 2,
            surface_slot: 1,
            inserted: 3,
        }],
    };
    // Video 0 emitted BEFORE retained layer (surface_idx=0 < surface_slot=1) stays at 2 (behind L).
    assert_eq!(shifts.surface_offset_for(0, 2), 2);
    // Video 1 emitted AFTER retained layer (surface_idx=1 >= surface_slot=1) shifts to 5 (above L).
    assert_eq!(shifts.surface_offset_for(1, 2), 5);
    // Video emitted after base instance 3 shifts regardless of surface_slot.
    assert_eq!(shifts.surface_offset_for(0, 3), 6);
    // ElementShader/LayerMask instance index at z_slot=2 sat after L, so `offset_for` shifts to 5.
    assert_eq!(shifts.offset_for(2), 5);
}

#[test]
fn b9_versioned_shape_fast_splice_bails_when_retained_layer_active() {
    use std::cell::Cell;
    use std::rc::Rc;
    let rev = Rc::new(Cell::new(1u64));
    struct State {
        rev: Rc<Cell<u64>>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                el().key("ret")
                    .absolute(10.0, 10.0)
                    .size(60.0, 40.0)
                    .fill(RED)
                    .retained_layer(
                        RetainedLayerSpec::new(RetainedLayerId(70))
                            .with_translation(Vec2::new(100.0, 0.0)),
                    ),
            )
            .child(
                el().key("vshape")
                    .absolute(10.0, 80.0)
                    .size(40.0, 40.0)
                    .shape_with_rev(Rc::clone(&s.rev), |_, _, sh| {
                        sh.rect([0.0, 0.0, 40.0, 40.0], BLUE)
                    }),
            )
    }

    let mut rt = Runtime::new(
        State {
            rev: Rc::clone(&rev),
        },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    rev.set(2);
    let repainted = rt.core_mut().repaint_dirty_versioned_shapes();
    assert!(repainted);
    // Full rebuild preserved translated retained layer at x=110 without index corruption!
    assert!(
        rt.instances
            .iter()
            .any(|i| (i.rect[0] - 110.0).abs() < 1e-2 && (i.rect[2] - 60.0).abs() < 1e-2)
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn b10_attach_host_waker_updates_in_place_without_respawning_worker() {
    struct State {
        moved: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let tx = if s.moved {
            Vec2::new(120.0, 0.0)
        } else {
            Vec2::ZERO
        };
        el().w_full().h_full().fill(BG).child(
            el().key("tw")
                .absolute(10.0, 10.0)
                .size(60.0, 40.0)
                .fill(GREEN)
                .retained_layer(
                    RetainedLayerSpec::new(RetainedLayerId(80))
                        .with_translation_spring(tx, Spring::new(0.2, 0.0))
                        .with_threaded(true),
                ),
        )
    }

    let mut rt = Runtime::new(
        State { moved: false },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    let f0 = rt.present_latest_frame().unwrap().frame_id;
    assert_eq!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .threaded_spawn_count(),
        1
    );

    let wakes = Arc::new(AtomicU32::new(0));
    let wakes_c = Arc::clone(&wakes);
    let waker: crate::runtime::Waker = Arc::new(move || {
        wakes_c.fetch_add(1, Ordering::Relaxed);
    });
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .attach_host_waker(&waker);

    assert_eq!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .threaded_spawn_count(),
        1,
        "attach_host_waker must NEVER destroy or respawn ThreadedPresenter"
    );
    assert_eq!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .last_composited_frame_id(),
        Some(f0),
        "attach_host_waker must preserve live frame and last_composited_frame_id"
    );

    rt.state.moved = true;
    rt.invalidate();
    let _ = rt.frame(0.0);
    assert!(
        wakes.load(Ordering::Relaxed) >= 1,
        "attached waker must fire on worker frame"
    );
    rt.present_shutdown();
}

#[test]
fn should_fixes_duplicate_id_rotated_sibling_to_local_edge_impulse_and_auto_rest() {
    struct State {
        active: bool,
        last_local: Option<[f32; 2]>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el().w_full().h_full().fill(BG).child(
            // Unrelated rotated sibling populates `paint.turn_scratch`.
            el().key("spinner")
                .absolute(260.0, 10.0)
                .size(20.0, 20.0)
                .fill(WHITE)
                .rotate(0.5),
        );
        if s.active {
            root = root
                .child(
                    el().key("first")
                        .absolute(10.0, 20.0)
                        .size(80.0, 40.0)
                        .fill(BLUE)
                        .on_drag(|s: &mut State, d, _| {
                            if d.phase == Phase::Down {
                                s.last_local = Some([d.x, d.y]);
                            }
                        })
                        .retained_layer(
                            RetainedLayerSpec::new(RetainedLayerId(90))
                                .with_translation(Vec2::new(100.0, 0.0)),
                        ),
                )
                .child(
                    // Duplicate RetainedLayerId(90): falls back without deleting "first".
                    el().key("dup")
                        .absolute(10.0, 90.0)
                        .size(50.0, 30.0)
                        .fill(RED)
                        .retained_layer(RetainedLayerSpec::new(RetainedLayerId(90))),
                )
                .child(
                    // clip_corners triggers NonRectangularClip fallback automatically.
                    el().key("corners")
                        .absolute(10.0, 140.0)
                        .size(40.0, 20.0)
                        .fill(GREEN)
                        .clip_corners([4.0, 8.0, 4.0, 8.0])
                        .retained_layer(RetainedLayerSpec::new(RetainedLayerId(91))),
                );
        }
        root
    }

    let mut rt = Runtime::new(
        State {
            active: true,
            last_local: None,
        },
        view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    assert!(
        rt.present_layer_content(RetainedLayerId(90)).is_some(),
        "first layer stays live"
    );
    assert!(
        rt.present_layer_content(RetainedLayerId(91)).is_none(),
        "clip_corners falls back"
    );
    let fb = rt.present_drain_feedback();
    assert!(fb.iter().any(|f| matches!(
        f,
        PresenterFeedback::LayerFallback(r) if r.layer == RetainedLayerId(90) && r.reason == FallbackReason::StickyOverlap
    )));
    assert!(fb.iter().any(|f| matches!(
        f,
        PresenterFeedback::LayerFallback(r) if r.layer == RetainedLayerId(91) && r.reason == FallbackReason::NonRectangularClip
    )));

    // `to_local` stays accurate even with unrelated rotated sibling in `turn_scratch`!
    click_at(&mut rt, 130.0, 35.0);
    assert_eq!(rt.state.last_local, Some([20.0, 15.0]));

    // Unmount WITHOUT manually calling `present_drain_feedback` / `present_drain_released_fences`:
    // `rest()` must still tear down the bridge automatically!
    rt.state.active = false;
    rt.invalidate();
    let _ = rt.frame(0.0);
    rt.rest();
    assert!(
        !rt.present_has_active_executor(),
        "rest() must drop unused bridge without manual drain"
    );

    // Verify `ScrollImpulse` immediately clamped at edge emits a `ScrollReport`!
    let vp = PresentRect::new(0.0, 0.0, 200.0, 100.0);
    let mut inline =
        super::InlinePresenter::new(super::PresenterConfig::default(), vp, 1.0);
    let _ = inline.apply_snapshot(
        super::SceneSnapshot::new(
            super::SceneGeneration(1),
            super::SurfaceGeneration(1),
            super::DeviceGeneration(1),
            1,
            vp,
            1.0,
            vec![
                super::RetainedLayerDesc::new(
                    RetainedLayerId(1),
                    super::TargetGeneration(1),
                    vp,
                    vp,
                )
                .with_scroll(ScrollConfig::vertical(
                    PopulatedRange::vertical(0.0, 300.0),
                    0.0,
                )),
            ],
        ),
        0.0,
    );
    let _ = inline.drain_feedback();
    let _ = inline
        .apply_patch(
            super::ScenePatch::new(
                1,
                super::SceneGeneration(2),
                super::SurfaceGeneration(1),
                super::DeviceGeneration(1),
            )
            .with_property(PropertyUpdate::ScrollImpulse {
                id: RetainedLayerId(1),
                velocity: Vec2::new(0.0, -500.0),
                decay: None,
            }),
            0.01,
        )
        .unwrap();
    let reports: Vec<ScrollReport> = inline
        .drain_feedback()
        .into_iter()
        .filter_map(|f| match f {
            PresenterFeedback::ScrollUpdated(r) => Some(r),
            _ => None,
        })
        .collect();
    assert!(!reports.is_empty() && reports[0].clamped_edges.top());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn dead_threaded_worker_falls_back_to_inline_without_dropping_content() {
    struct State {
        tx: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().fill(BG).child(
            el().key("card")
                .absolute(10.0, 10.0)
                .size(60.0, 40.0)
                .fill(RED)
                .retained_layer(
                    RetainedLayerSpec::new(RetainedLayerId(95))
                        .with_translation(Vec2::new(s.tx, 0.0))
                        .with_threaded(true),
                ),
        )
    }

    let mut rt = Runtime::new(
        State { tx: 20.0 },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    assert!(rt.present_is_threaded());
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .shutdown_worker_for_test();

    // Next update detects disconnected worker and falls back cleanly to InlinePresenter!
    rt.state.tx = 90.0;
    rt.invalidate();
    let _ = rt.frame(0.0);
    assert!(
        !rt.present_is_threaded(),
        "must recover onto InlinePresenter when worker exits"
    );
    assert!(
        rt.instances
            .iter()
            .any(|i| (i.rect[0] - 100.0).abs() < 1e-2 && (i.rect[2] - 60.0).abs() < 1e-2),
        "retained card must remain rendered after worker recovery"
    );
}

#[test]
fn retained_layer_replace_hit_regions_preserves_hover_cursor_and_tooltip_while_next_frame_unconfirmed()
{
    struct State {
        show_sibling: bool,
    }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.help_look(crate::HelpLook::system(true).delay(0.0).fade(0.08, 0.08, 1.0));
        let mut list = col().w_full().gap(8.0).child(
            crate::text("Dax Wrist + Smooth Cloth")
                .key("md")
                .selectable(true)
                .link(
                    crate::Link::new(0..24, "https://example.com/wrist.png")
                        .help("192.168.1.202:8092/baku-rig/wrist.png")
                        .hover(crate::LinkPaint::new().underline(BLUE)),
                ),
        );
        if s.show_sibling {
            list = list.child(
                el().key("sibling")
                    .size(80.0, 24.0)
                    .fill(GREEN)
                    .on_press(|_: &mut State| {}),
            );
        }
        el().w_full().h_full().fill(BG).child(
            el().key("timeline")
                .w_full()
                .h(200.0)
                .scroll(crate::ScrollSpec::default())
                .retained_layer(
                    RetainedLayerSpec::new(RetainedLayerId(96)).with_scroll(
                        ScrollConfig::vertical(PopulatedRange::vertical(0.0, 200.0), 0.0),
                    ),
                )
                .child(list),
        )
    }

    let mut rt = Runtime::new(
        State { show_sibling: false },
        view,
        (360.0, 220.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    let f1_id = rt.present_latest_frame().expect("frame 1 presented").frame_id;
    assert!(rt.present_confirm_frame(f1_id, 0.0));

    let (lx, ly) = rt
        .core()
        .find_link("https://example.com/wrist.png")
        .expect("link drawn inside retained timeline");
    rt.pointer_move(lx, ly);
    let _ = rt.frame(1.0 / 60.0);
    let f_hover_id = rt.present_latest_frame().expect("hover frame presented").frame_id;
    assert!(rt.present_confirm_frame(f_hover_id, 1.0 / 60.0));
    let _ = rt.frame(1.0 / 60.0);

    assert_eq!(rt.cursor(), crate::Cursor::Pointer, "baseline link cursor");
    assert!(rt.core().hovered_link().is_some(), "baseline link hover");
    assert_eq!(
        rt.help_tooltip().map(|(t, _)| t),
        Some("192.168.1.202:8092/baku-rig/wrist.png"),
        "baseline link tooltip open"
    );

    // Mutate an unrelated sibling target inside the same retained scrollport so
    // `commit_as_patch` emits `StructuralOp::ReplaceHitRegions`, leaving the new
    // frame `Submitted` (not yet scanout-confirmed by the host).
    rt.state.show_sibling = true;
    rt.invalidate();
    let _ = rt.frame(1.0 / 60.0);

    assert_eq!(
        rt.cursor(),
        crate::Cursor::Pointer,
        "cursor must stay Pointer (not flash Default arrow) while ReplaceHitRegions frame is unconfirmed"
    );
    assert!(
        rt.core().hovered_link().is_some(),
        "hovered link must stay active (underline must not flicker off) while ReplaceHitRegions frame is unconfirmed"
    );
    assert_eq!(
        rt.help_tooltip().map(|(t, _)| t),
        Some("192.168.1.202:8092/baku-rig/wrist.png"),
        "link tooltip must stay open instead of fading out while ReplaceHitRegions frame is unconfirmed"
    );
    assert!(
        !rt.core().pointer.help_leaving(),
        "link tooltip must not enter fade-out leaving state while ReplaceHitRegions frame is unconfirmed"
    );
}
