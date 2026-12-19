//! Regression tests for sole-eligible-capture splice gating, live thumb-fill memo invalidation,
//! hidden overlay input-sync occlusion suppression, and overlay opacity ramp hit/occluder sync.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;
use std::rc::Rc;

use crate::present::{
    PopulatedRange, PoseRejectReason, RetainedLayerId, RetainedLayerSpec, ScrollChromeDriver,
    ScrollConfig, VerticalNativeBarSnapshot, VerticalNativeChromeSpec,
};
use crate::{
    Anim, Color, Cx, Direction, Drag, El, Env, GesturePhase, Live, Runtime, ScrollPos, ScrollSpec,
    Spring, Tx, WheelEvent, col, el, text,
};

use super::chrome_tests::{
    BG, BOX_BG, HarnessState, THUMB_C, TestDriver, TestNativeBar, attach_test_bar_with,
    harness_view,
};

struct SkewedDriver(Rc<TestNativeBar>);

impl ScrollChromeDriver for SkewedDriver {
    fn on_normal_scroll(&self, at: ScrollPos, scrolled: bool, instant: bool, now: f64) {
        TestDriver(self.0.clone()).on_normal_scroll(at, scrolled, instant, now);
    }
    fn snapshot_vertical_native(&self, now: f64) -> Option<VerticalNativeBarSnapshot> {
        let mut snap = TestDriver(self.0.clone()).snapshot_vertical_native(now)?;
        snap.spec.edge_gap = 3.0;
        Some(snap)
    }
    fn commit_pose_scroll(
        &self,
        at: ScrollPos,
        slot: [f32; 4],
        thumb: [f32; 4],
        overlay: bool,
        now: f64,
    ) {
        TestDriver(self.0.clone()).commit_pose_scroll(at, slot, thumb, overlay, now);
    }
}

struct ThumbOnlyBar {
    pos: Cell<ScrollPos>,
    track: Live<[f32; 4]>,
    slot: Live<[f32; 4]>,
    slot_hit: Live<[f32; 4]>,
    thumb: Live<[f32; 4]>,
    fill: Live<Color>,
    opacity: Live<f32>,
    hit: Live<f32>,
    visible: Cell<bool>,
}

impl ThumbOnlyBar {
    fn new(visible: bool) -> Rc<Self> {
        Rc::new(Self {
            pos: Cell::new(ScrollPos::default()),
            track: Live::new([0.0; 4]),
            slot: Live::new([0.0; 4]),
            slot_hit: Live::new([0.0; 4]),
            thumb: Live::new([0.0; 4]),
            fill: Live::new(THUMB_C),
            opacity: Live::new(0.0),
            hit: Live::new(0.019),
            visible: Cell::new(visible),
        })
    }

    fn sync(&self, mut at: ScrollPos) {
        at.viewport = at.drawn;
        self.pos.set(at);
        let len = (at.viewport[1] - 16.0).max(0.0);
        let shows = at.max[1] > 0.5 && len >= 32.0;
        self.track
            .snap([at.viewport[0] - 12.0, 8.0, 12.0, if shows { len } else { 0.0 }]);
        let raw_len = (len * at.viewport[1] / (at.viewport[1] + at.max[1]).max(1.0))
            .max(32.0)
            .min(len);
        let raw_top = if at.max[1] > 0.0 {
            (len - raw_len) * (at.offset[1] / at.max[1]).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let h = if shows { raw_len } else { 0.0 };
        self.slot.snap([0.0, raw_top, 12.0, h]);
        self.slot_hit.snap([0.0, 0.0, 12.0, h]);
        self.thumb.snap([4.0, 0.0, 4.0, h]);
    }
}

struct ThumbOnlyDriver(Rc<ThumbOnlyBar>);

impl ScrollChromeDriver for ThumbOnlyDriver {
    fn on_normal_scroll(&self, at: ScrollPos, _scrolled: bool, _instant: bool, _now: f64) {
        self.0.sync(at);
    }
    fn snapshot_vertical_native(&self, _now: f64) -> Option<VerticalNativeBarSnapshot> {
        let at = self.0.pos.get();
        Some(VerticalNativeBarSnapshot {
            spec: VerticalNativeChromeSpec {
                viewport_size: at.viewport,
                max_scroll: at.max,
                strip_width: 12.0,
                thumb_width: 4.0,
                widest_width: 4.0,
                edge_gap: 4.0,
                top_offset: 0.0,
                end_offset: 0.0,
                inset: 8.0,
                min_thumb: 32.0,
                clear_border: 0.0,
                device_pixels: 0.0,
                gutter: false,
                centered: false,
                thumb_only: true,
                rtl: at.direction == Direction::Rtl,
            },
            visible: self.0.visible.get(),
            overlay: true,
        })
    }
    fn commit_pose_scroll(
        &self,
        mut at: ScrollPos,
        slot: [f32; 4],
        thumb: [f32; 4],
        _overlay: bool,
        _now: f64,
    ) {
        at.viewport = at.drawn;
        self.0.pos.set(at);
        self.0.slot.store_quiet(slot);
        self.0.slot_hit.store_quiet([0.0, 0.0, slot[2], slot[3]]);
        self.0.thumb.store_quiet(thumb);
    }
}

fn thumb_only_view(bar: &Rc<ThumbOnlyBar>, _: &mut Cx<Rc<ThumbOnlyBar>>) -> El {
    let vp = col()
        .key("to-vp")
        .absolute(16.0, 20.0)
        .size(200.0, 140.0)
        .fill(BOX_BG)
        .scroll(ScrollSpec { stick_bottom: false })
        .children((0..24usize).map(|i| {
            el().key(format!("to-r-{i}"))
                .w_full()
                .h(24.0)
                .child(text(format!("Row {i}")).color(Color::WHITE))
        }))
        .retained_layer(RetainedLayerSpec::new(RetainedLayerId(44)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, 900.0), 0.0),
        ));
    let (_area, key, outer, viewport) = vp.wrap_scroll_area(("chrome_splice_tests", 44, 1));
    let b_vp = bar.clone();
    let viewport = viewport.bind_path(move |_, patch| {
        patch.native_scroll_chrome(Rc::new(ThumbOnlyDriver(b_vp.clone())));
    });
    let b_tr = bar.clone();
    let area = outer
        .bind_path(move |area_path, patch| {
            let target = crate::child_path(area_path, &key);
            let press = el()
                .key("press-strip")
                .absolute(0.0, 0.0)
                .live_rect(b_tr.slot_hit.smooth(Spring::NONE))
                .live_opacity(b_tr.hit.smooth_with(Anim::INSTANT).rest_with(Anim::INSTANT))
                .on_drag_any(|_: &mut Drag, tx: &mut Tx| tx.live_only());
            let slot = el()
                .key("thumb-slot")
                .absolute(0.0, 0.0)
                .live_rect(b_tr.slot.smooth(Spring::NONE))
                .child(
                    el().key("thumb")
                        .absolute(0.0, 0.0)
                        .live_rect(b_tr.thumb.smooth(Spring::NONE))
                        .radius(2.0)
                        .live_fill(b_tr.fill.smooth(Spring::NONE)),
                )
                .child(press);
            let track = el()
                .key("scroll-bar")
                .absolute(0.0, 0.0)
                .live_rect(&b_tr.track)
                .live_opacity(b_tr.opacity.smooth_with(Anim::INSTANT).rest_with(Anim::INSTANT))
                .wheel_scrolls(target)
                .child(slot);
            patch.child(track);
        })
        .child(viewport);
    el().w_full().h_full().fill(BG).child(area)
}

#[test]
fn mixed_eligible_and_fallback_captures_splice_in_place() {
    #[derive(Clone)]
    struct Dual {
        a: Rc<TestNativeBar>,
        b: Rc<TestNativeBar>,
        fallback_first: bool,
        both_eligible: bool,
    }
    fn dual_view(s: &Dual, _: &mut Cx<Dual>) -> El {
        let make_vp = |key: &str, x: f32, id: u64| {
            col()
                .key(key)
                .absolute(x, 20.0)
                .size(200.0, 140.0)
                .fill(BOX_BG)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(el().w_full().h(600.0).fill(BOX_BG))
                .retained_layer(RetainedLayerSpec::new(RetainedLayerId(id)).with_scroll(
                    ScrollConfig::vertical(PopulatedRange::vertical(0.0, 900.0), 0.0),
                ))
        };
        let a = attach_test_bar_with(
            make_vp("vp-a", 16.0, 41),
            s.a.clone(),
            Rc::new(SkewedDriver(s.a.clone())),
            ("chrome_splice_tests", 41, 1),
            None,
        );
        // Filled non-thumb track rejects at open precheck, emitting `CapturedLayer::Fallback`.
        let b = attach_test_bar_with(
            make_vp("vp-b", 236.0, 42),
            s.b.clone(),
            Rc::new(TestDriver(s.b.clone())),
            ("chrome_splice_tests", 42, 1),
            (!s.both_eligible).then_some(BOX_BG),
        );
        if s.fallback_first {
            el().w_full().h_full().fill(BG).child(b).child(a)
        } else {
            el().w_full().h_full().fill(BG).child(a).child(b)
        }
    }
    for fallback_first in [false, true] {
        let mut rt = Runtime::new(
            Dual {
                a: TestNativeBar::new(),
                b: TestNativeBar::new(),
                fallback_first,
                both_eligible: false,
            },
            dual_view,
            (460.0, 190.0),
            Env::new(true, 1.0),
        );
        let _ = rt.frame(0.0);
        assert_eq!(
            rt.core().paint.keep.or_init().stats.retained_retry_frames,
            0,
            "sole eligible + sibling fallback (fallback_first={fallback_first}) must splice in place"
        );
        assert!(rt.present_layer_content(RetainedLayerId(41)).is_none());
        assert!(
            rt.core()
                .paint
                .keep
                .or_init()
                .retained
                .close_ineligible
                .iter()
                .flatten()
                .any(|m| m.id == RetainedLayerId(41))
        );
    }
    let mut rt_two = Runtime::new(
        Dual {
            a: TestNativeBar::new(),
            b: TestNativeBar::new(),
            fallback_first: false,
            both_eligible: true,
        },
        dual_view,
        (460.0, 190.0),
        Env::new(true, 1.0),
    );
    let _ = rt_two.frame(0.0);
    assert_eq!(
        rt_two.core().paint.keep.or_init().stats.retained_retry_frames,
        1,
        "two eligible captures must still fail closed to RetainedRetry"
    );
}

#[test]
fn splice_allows_external_versioned_shape_and_rejects_inner_versioned_shape() {
    #[derive(Clone)]
    struct State {
        bar: Rc<TestNativeBar>,
        rev: Rc<Cell<u64>>,
        inner: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rev = Rc::clone(&s.rev);
        let chart = el()
            .key("chart")
            .size(80.0, 20.0)
            .shape_with_rev(rev, |[w, h], _, sh| sh.rect([0.0, 0.0, w, h], THUMB_C));
        let mut vp = col()
            .key("vp-shape")
            .absolute(16.0, 20.0)
            .size(200.0, 140.0)
            .fill(BOX_BG)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().w_full().h(600.0).fill(BOX_BG));
        let mut root = el().w_full().h_full().fill(BG);
        if s.inner {
            vp = vp.child(chart);
        } else {
            root = root.child(chart.absolute(240.0, 20.0));
        }
        let vp = vp.retained_layer(RetainedLayerSpec::new(RetainedLayerId(45)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, 900.0), 0.0),
        ));
        let area = attach_test_bar_with(
            vp,
            s.bar.clone(),
            Rc::new(SkewedDriver(s.bar.clone())),
            ("chrome_splice_tests", 45, 1),
            None,
        );
        root.child(area)
    }
    let mut ext = Runtime::new(
        State { bar: TestNativeBar::new(), rev: Rc::new(Cell::new(1)), inner: false },
        view,
        (360.0, 190.0),
        Env::new(true, 1.0),
    );
    let _ = ext.frame(0.0);
    assert!(ext.core().tree.has_versioned_shapes());
    assert_eq!(
        ext.core().paint.keep.or_init().stats.retained_retry_frames,
        0,
        "versioned shape outside the scrollport must not block in-place splice"
    );

    let mut inside = Runtime::new(
        State { bar: TestNativeBar::new(), rev: Rc::new(Cell::new(1)), inner: true },
        view,
        (360.0, 190.0),
        Env::new(true, 1.0),
    );
    let _ = inside.frame(0.0);
    assert_eq!(
        inside.core().paint.keep.or_init().stats.retained_retry_frames,
        1,
        "versioned shape inside the spliced scrollport must fail closed to RetainedRetry"
    );
}

#[test]
fn close_ineligible_memo_survives_unrelated_commit_and_invalidates_on_scrollport_mutation() {
    #[derive(Clone)]
    struct State {
        bar: Rc<TestNativeBar>,
        sibling_tick: u64,
        skewed: bool,
        wrap_opacity: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let bar = s.bar.clone();
        let skewed = s.skewed;
        let area = crate::memo("memo-chrome-area", skewed, move || {
            let vp = col()
                .key("vp-memo")
                .size(200.0, 140.0)
                .fill(BOX_BG)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(el().w_full().h(600.0).fill(BOX_BG))
                .retained_layer(RetainedLayerSpec::new(RetainedLayerId(46)).with_scroll(
                    ScrollConfig::vertical(PopulatedRange::vertical(0.0, 900.0), 0.0),
                ));
            let driver: Rc<dyn ScrollChromeDriver> = if skewed {
                Rc::new(SkewedDriver(bar.clone()))
            } else {
                Rc::new(TestDriver(bar.clone()))
            };
            attach_test_bar_with(vp, bar, driver, ("chrome_splice_tests", 46, 1), None)
        });
        let mut wrap = el().key("memo-wrap").absolute(16.0, 36.0).size(200.0, 140.0).child(area);
        if (s.wrap_opacity - 1.0).abs() > 1e-4 {
            wrap = wrap.opacity(s.wrap_opacity);
        }
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                el().key("sib-badge")
                    .absolute(16.0, 4.0)
                    .size(200.0, 24.0)
                    .child(text(format!("tick {}", s.sibling_tick)).color(Color::WHITE)),
            )
            .child(wrap)
    }
    let mut rt = Runtime::new(
        State { bar: TestNativeBar::new(), sibling_tick: 0, skewed: true, wrap_opacity: 1.0 },
        view,
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    // Frame 0: splices in place (sets `recording = false`) and populates memo + digest.
    let _ = rt.frame(0.0);
    assert_eq!(rt.core().paint.keep.or_init().stats.retained_retry_frames, 0);
    assert!(rt.present_layer_content(RetainedLayerId(46)).is_none());
    // Frame 1: hits memo via open-time pass-through and restores `PaintKeep::recording = true`.
    rt.core_mut().build();
    assert!(rt.core().paint.keep.or_init().is_recording());

    // Frame 2: unrelated sibling commit bumps `nodes_gen`; memo must survive without reopening,
    // splicing, or clearing `PaintKeep::recording`, and must refresh `entry.nodes_gen`.
    let ng1 = rt.core().tree.nodes_gen();
    rt.update(|s, tx| {
        s.sibling_tick += 1;
        tx.instant();
    });
    let _ = rt.frame(1.0 / 60.0);
    let ng2 = rt.core().tree.nodes_gen();
    assert_ne!(ng2, ng1, "sibling commit must bump nodes_gen");
    assert_eq!(rt.core().paint.keep.or_init().stats.retained_retry_frames, 0);
    assert!(
        rt.core().paint.keep.or_init().is_recording(),
        "memo hit across unrelated commit must skip capture/splice and keep PaintKeep recording"
    );
    assert!(
        rt.core()
            .paint
            .keep
            .or_init()
            .retained
            .close_ineligible
            .iter()
            .flatten()
            .any(|m| m.id == RetainedLayerId(46) && m.nodes_gen == ng2),
        "surviving memo must refresh stored nodes_gen"
    );

    // Ancestor visual change snaps via `tx.instant()` (a bare `Runtime` keeps `Commit::Animate`
    // motion, so default springs would otherwise stay `< 1.0` and keep an enclosing `Kind::Layer`
    // open past a single frame) and invalidates memo env without changing scrollport epochs.
    rt.update(|s, tx| {
        s.wrap_opacity = 0.6;
        tx.instant();
    });
    let _ = rt.frame(1.0 / 60.0);
    assert!(rt.present_layer_content(RetainedLayerId(46)).is_none());
    assert!(
        rt.core()
            .paint
            .keep
            .or_init()
            .retained
            .close_ineligible
            .iter()
            .flatten()
            .all(|m| m.id != RetainedLayerId(46)),
        "ancestor opacity change must invalidate close_ineligible_memo before layer_depth passthrough"
    );

    // Restoring ancestor opacity with the skewed driver still attached re-populates the memo.
    rt.update(|s, tx| {
        s.wrap_opacity = 1.0;
        tx.instant();
    });
    let _ = rt.frame(1.0 / 60.0);
    let ng4 = rt.core().tree.nodes_gen();
    assert!(rt.present_layer_content(RetainedLayerId(46)).is_none());
    assert!(
        rt.core()
            .paint
            .keep
            .or_init()
            .retained
            .close_ineligible
            .iter()
            .flatten()
            .any(|m| m.id == RetainedLayerId(46) && m.nodes_gen == ng4),
        "restoring ancestor opacity with skewed driver must re-populate close_ineligible_memo"
    );

    // Fixing the scrollport driver must invalidate the memo and certify immediately.
    rt.update(|s, tx| {
        s.skewed = false;
        tx.instant();
    });
    let _ = rt.frame(1.0 / 60.0);
    assert!(
        rt.present_layer_content(RetainedLayerId(46)).is_some(),
        "mutating the scrollport memo subtree must invalidate close_ineligible_memo and certify"
    );
}

#[test]
fn live_thumb_fill_recovery_invalidates_close_ineligible_memo() {
    let bar = TestNativeBar::new();
    bar.fill.snap(Color::TRANSPARENT);
    let mut rt = Runtime::new(
        HarnessState { bar: bar.clone(), retained: true },
        harness_view,
        (260.0, 190.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    assert!(rt.present_layer_content(RetainedLayerId(1)).is_none());
    assert!(
        rt.core()
            .paint
            .keep
            .or_init()
            .retained
            .close_ineligible
            .iter()
            .flatten()
            .any(|m| m.id == RetainedLayerId(1))
    );
    let vp_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("vp")).unwrap();
    let ng0 = rt.core().tree.nodes_gen();
    let key0 = rt.core().scroll_chrome_memo_key(vp_idx);

    bar.fill.snap(THUMB_C);
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().tree.nodes_gen(), ng0, "live fill update must not bump nodes_gen");
    assert_ne!(
        rt.core().scroll_chrome_memo_key(vp_idx),
        key0,
        "live thumb fill recovery must invalidate scroll_chrome_memo_key"
    );
    assert!(
        rt.present_layer_content(RetainedLayerId(1)).is_some(),
        "recovered opaque thumb must expire close_ineligible memo and certify"
    );
}

#[test]
fn hidden_input_sync_does_not_reinsert_occluder() {
    let bar = ThumbOnlyBar::new(false);
    let mut rt = Runtime::new(bar.clone(), thumb_only_view, (260.0, 190.0), Env::new(true, 1.0));
    let _ = rt.frame(0.0);
    let press_id = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("press-strip")).unwrap().id;
    rt.core_mut().paint.present.as_deref_mut().unwrap().request_lazy_pose_arm();
    rt.core_mut().build();
    let _ = rt.present_arm_pose_headless([260, 190]).expect("arm hidden thumb_only");
    assert!(rt.core().paint.present.as_deref().unwrap().contents[0].overlay_occluders.is_empty());

    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(100.0, 80.0).phase(GesturePhase::Began).precise(true).notch(false));
    let plan = rt.core_mut().step_retained_pose_only([260, 190], 1, 1).expect("step hidden");
    assert_eq!(bar.pos.get().offset[1], 40.0);
    assert!(rt.core().paint.present.as_deref().unwrap().contents[0].overlay_occluders.is_empty());

    // Discard the stepped frame so input sync rolls back to 0.0 without inserting an occluder.
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .note_pose_submit_failed(plan.encoded_frame_id, PoseRejectReason::SubmitFailed);
    rt.core_mut().sync_presented_scroll_chrome_for_input();
    assert_eq!(bar.pos.get().offset[1], 0.0);
    assert!(
        rt.core().paint.present.as_deref().unwrap().contents[0].overlay_occluders.is_empty(),
        "input-time sync must not reinsert occluder while effective press opacity <= 0.001"
    );
    assert!(!rt.core().hit.hits.iter().any(|&(id, _)| id == press_id));
}

#[test]
fn overlay_opacity_ramp_materializes_and_clears_hit_and_occluder() {
    let bar = ThumbOnlyBar::new(true);
    let mut rt = Runtime::new(bar, thumb_only_view, (260.0, 190.0), Env::new(true, 1.0));
    let _ = rt.frame(0.0);
    let node_id = |k: &str| rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(k)).unwrap().id;
    let (track_id, press_id) = (node_id("scroll-bar"), node_id("press-strip"));

    rt.core_mut().scene.animate(track_id, rune_motion::prop::OPACITY, 1.0, Anim::new(rune_motion::Curve::linear(0.2)));
    rt.core_mut().paint.present.as_deref_mut().unwrap().request_lazy_pose_arm();
    rt.core_mut().build();
    let arm = rt.present_arm_pose_headless([260, 190]).expect("arm t=0 thumb_only");
    assert_eq!(arm.chrome[0].instance.params[3], 0.0);
    assert!(!rt.core().hit.hits.iter().any(|&(id, _)| id == press_id));
    assert!(rt.core().paint.present.as_deref().unwrap().contents[0].overlay_occluders.is_empty());
    assert!(!rt.core().armed_chrome_hit_target_missing());

    fn step_ramp(rt: &mut Runtime<Rc<ThumbOnlyBar>>, phase: GesturePhase, dy: f32, dt: f64) -> crate::present::PosePlan {
        rt.wheel_event(WheelEvent::new(0.0, dy).at(100.0, 80.0).phase(phase).precise(true).notch(false));
        let plan = rt.core_mut().step_retained_pose_only_with_dt(Some(dt), [260, 190], 1, 1).expect("step ramp");
        rt.core_mut().paint.present.as_deref_mut().unwrap().note_pose_submit_succeeded(plan.encoded_frame_id);
        plan
    }

    let mid = step_ramp(&mut rt, GesturePhase::Began, -10.0, 0.05);
    assert!(mid.chrome[0].instance.params[3] > 0.1 && mid.chrome[0].instance.params[3] < 0.9);
    assert!(mid.chrome[0].instance.fill[3] > 0.0);
    assert!(rt.core().hit.hits.iter().any(|&(id, _)| id == press_id), "hit must materialize mid-ramp");
    assert!(!rt.core().paint.present.as_deref().unwrap().contents[0].overlay_occluders.is_empty());

    let mut full = mid;
    for _ in 0..4 {
        full = step_ramp(&mut rt, GesturePhase::Moved, -10.0, 0.05);
    }
    assert!((full.chrome[0].instance.params[3] - 1.0).abs() < 1e-3);
    assert!(rt.core().hit.hits.iter().any(|&(id, _)| id == press_id));
    assert!(!rt.core().paint.present.as_deref().unwrap().contents[0].overlay_occluders.is_empty());

    rt.core_mut().scene.animate(track_id, rune_motion::prop::OPACITY, 0.0, Anim::new(rune_motion::Curve::linear(0.1)));
    let mut zero = full;
    for _ in 0..3 {
        zero = step_ramp(&mut rt, GesturePhase::Moved, -10.0, 0.05);
    }
    assert_eq!(zero.chrome[0].instance.params[3], 0.0);
    assert_eq!(zero.chrome[0].instance.fill, [0.0; 4]);
    assert!(!rt.core().hit.hits.iter().any(|&(id, _)| id == press_id), "hit must vanish at 0.0");
    assert!(rt.core().paint.present.as_deref().unwrap().contents[0].overlay_occluders.is_empty(), "occluder must vanish at 0.0");
}

#[test]
fn close_ineligible_memo_for_auto_matches_env_and_digest_across_unrelated_commits() {
    use super::virtual_window::auto_retained_layer_id;
    use crate::present::{FallbackReason, LayerTraits};

    #[derive(Clone)]
    struct State {
        sibling_tick: u64,
        inner_rev: u64,
        wrap_opacity: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rev = s.inner_rev;
        // Memoize the inner descendant rather than wrapping `"auto-vp"` itself: `crate::memo`
        // replaces its root child's key with the memo key, and keeping `"auto-vp"` outside the
        // memo lets `inner_rev` bump only the descendant epoch (isolating digest invalidation from
        // `vp_node.epoch` in `close_ineligible_memo_env`).
        let inner = crate::memo("auto-vp-inner", rev, move || {
            el().w_full()
                .h(600.0)
                .fill(if rev % 2 == 0 { BOX_BG } else { BG })
        });
        let vp = col()
            .key("auto-vp")
            .size(200.0, 140.0)
            .fill(BOX_BG)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(inner);
        let mut wrap = el().key("auto-wrap").absolute(16.0, 36.0).size(200.0, 140.0).child(vp);
        if (s.wrap_opacity - 1.0).abs() > 1e-4 {
            wrap = wrap.opacity(s.wrap_opacity);
        }
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                el().key("auto-sib")
                    .absolute(16.0, 4.0)
                    .size(200.0, 24.0)
                    .child(text(format!("tick {}", s.sibling_tick)).color(Color::WHITE)),
            )
            .child(wrap)
    }

    let mut rt = Runtime::new(
        State { sibling_tick: 0, inner_rev: 0, wrap_opacity: 1.0 },
        view,
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    let find_vp = |rt: &Runtime<State>| {
        rt.core()
            .tree
            .nodes
            .iter()
            .position(|n| n.key.as_deref() == Some("auto-vp"))
            .expect("auto-vp")
    };
    let vp_idx = find_vp(&rt);
    let auto_id = auto_retained_layer_id(rt.core().tree.nodes[vp_idx].id);
    let traits = LayerTraits::SUPPORTED_2D.with_non_rectangular_clip();
    let env = rt.core().close_ineligible_memo_env(vp_idx);
    let digest = rt.core().close_ineligible_memo_digest(vp_idx);
    rt.core_mut().record_close_ineligible_memo(
        auto_id,
        [0.0, 0.0],
        [200.0, 140.0],
        traits,
        FallbackReason::NonRectangularClip,
    );
    rt.core().record_close_memo_digest(auto_id, env, digest);
    assert_eq!(
        rt.core().close_ineligible_memo_for_auto(vp_idx),
        Some((traits, FallbackReason::NonRectangularClip))
    );

    // Same-`nodes_gen` environment change (e.g. DPI scale) invalidates immediately.
    rt.core_mut().env.scale = 2.0;
    assert_eq!(rt.core().close_ineligible_memo_for_auto(vp_idx), None);
    rt.core_mut().env.scale = 1.0;

    // Unrelated sibling commit bumps `nodes_gen` without invalidating the auto-pose memo.
    let ng0 = rt.core().tree.nodes_gen();
    rt.update(|s, tx| {
        s.sibling_tick += 1;
        tx.instant();
    });
    let _ = rt.frame(1.0 / 60.0);
    assert_ne!(rt.core().tree.nodes_gen(), ng0);
    let vp_idx = find_vp(&rt);
    assert_eq!(
        rt.core().close_ineligible_memo_for_auto(vp_idx),
        Some((traits, FallbackReason::NonRectangularClip))
    );

    // Ancestor visual change snaps via `tx.instant()` (avoiding mid-flight opacity springs on a
    // bare `Runtime`) and invalidates via env; because `close_ineligible_memo_for_auto` is
    // read-only, snapping `wrap_opacity` back to `1.0` restores the hit.
    rt.update(|s, tx| {
        s.wrap_opacity = 0.6;
        tx.instant();
    });
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().close_ineligible_memo_for_auto(find_vp(&rt)), None);

    rt.update(|s, tx| {
        s.wrap_opacity = 1.0;
        tx.instant();
    });
    let _ = rt.frame(1.0 / 60.0);
    let vp_idx = find_vp(&rt);
    assert_eq!(rt.core().close_ineligible_memo_env(vp_idx), env);
    assert_eq!(
        rt.core().close_ineligible_memo_for_auto(vp_idx),
        Some((traits, FallbackReason::NonRectangularClip))
    );

    // Inner descendant mutation keeps `vp_node.epoch` and env intact while invalidating via digest.
    rt.update(|s, tx| {
        s.inner_rev += 1;
        tx.instant();
    });
    let _ = rt.frame(1.0 / 60.0);
    let vp_idx = find_vp(&rt);
    assert_eq!(rt.core().close_ineligible_memo_env(vp_idx), env);
    assert_ne!(rt.core().close_ineligible_memo_digest(vp_idx), digest);
    assert_eq!(rt.core().close_ineligible_memo_for_auto(vp_idx), None);
}

#[test]
fn motion_blocks_open_skips_retained_retry_during_live_width_and_frame_springs() {
    use super::keep::BASE_CAPTURE_SLOT;
    use crate::runtime::AnimSource;
    use crate::{ScrollFade, row};

    const ID: RetainedLayerId = RetainedLayerId(47);
    struct State {
        side_w: Live<f32>,
        open: bool,
        use_live_width: bool,
        overlap: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let side = if s.use_live_width {
            el().key("side").live_width(s.side_w.smooth(Spring::new(0.15, 0.0))).h_full()
        } else {
            el().key("side").w(if s.open { 140.0 } else { 40.0 }).h_full()
        };
        let mut vp = col()
            .key("vp")
            .grow(1.0)
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_fade(ScrollFade::strength(16.0))
            .child(el().key("a").w_full().h(500.0).fill(BOX_BG));
        if s.overlap {
            vp = vp.child(
                el().key("b").absolute(20.0, 10.0).size(120.0, 200.0).radius(8.0).fill(THUMB_C),
            );
        }
        let spec = RetainedLayerSpec::new(ID)
            .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 800.0), 0.0));
        el().w_full()
            .h_full()
            .fill(BG)
            .child(row().w_full().h_full().child(side).child(vp.retained_layer(spec)))
    }
    let has_memo = |rt: &Runtime<State>| {
        rt.core()
            .paint
            .keep
            .or_init()
            .retained
            .close_ineligible
            .iter()
            .flatten()
            .any(|m| m.id == ID)
    };
    let retries = |rt: &Runtime<State>| rt.core().paint.keep.or_init().stats.retained_retry_frames;
    let mk = |side_w, use_live_width, overlap| {
        Runtime::new(
            State { side_w, open: false, use_live_width, overlap },
            view,
            (360.0, 200.0),
            Env::new(true, 1.0),
        )
    };

    // 1. Overlapping rounded child under root `scroll_fade` triggers a single `RetainedRetry`
    //    (`paintPasses = 2`) at rest, then stays on open-time pass-through (`paintPasses = 1`,
    //    `0` additional retries, no stale memo) on every tick of a `live_width` spring.
    let side_w = Live::new(40.0_f32);
    let mut rt_bad = mk(side_w.clone(), true, true);
    let _ = rt_bad.frame(0.0);
    assert_eq!(rt_bad.core().last_frame_paint_passes(), 2);
    assert_eq!(retries(&rt_bad), 1);

    side_w.set(140.0);
    let mut live_frames = 0usize;
    for _ in 0..300 {
        let animating = rt_bad.frame(1.0 / 60.0);
        if rt_bad.core().frame.live_size_springs {
            live_frames += 1;
            assert_eq!(rt_bad.core().last_frame_paint_passes(), 1);
            assert_eq!(retries(&rt_bad), 1);
            assert!(rt_bad.present_layer_content(ID).is_none());
            assert!(!has_memo(&rt_bad));
        }
        if !animating {
            break;
        }
    }
    assert!(live_frames >= 5, "expected live_width spring frames, got {live_frames}");

    // 2. Layout `prop::FRAME` spring on the scrollport itself also skips `RetainedRetry`.
    let mut rt_frame = mk(Live::new(40.0_f32), false, true);
    let _ = rt_frame.frame(0.0);
    assert_eq!(retries(&rt_frame), 1);
    let vp_id =
        rt_frame.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("vp")).unwrap().id;
    rt_frame.update(|s, _| s.open = true);
    let mut frame_ticks = 0usize;
    for _ in 0..300 {
        let animating = rt_frame.frame(1.0 / 60.0);
        if rt_frame.core().scene.store().is_moving(vp_id, rune_motion::prop::FRAME) {
            frame_ticks += 1;
            assert_eq!(rt_frame.core().last_frame_paint_passes(), 1);
            assert_eq!(retries(&rt_frame), 1);
        }
        if !animating {
            break;
        }
    }
    assert!(frame_ticks >= 3, "expected prop::FRAME spring ticks, got {frame_ticks}");

    // 3. Eligible scrollport passes through on `BASE_CAPTURE_SLOT` during `live_width` spring
    //    motion (disarming cleanly if already armed), writes no `close_ineligible` memo, and
    //    immediately re-arms `PoseOnly` once the spring and `AnimSource::LIVE` settle.
    let ok_w = Live::new(40.0_f32);
    let mut rt_ok = mk(ok_w.clone(), true, false);
    let _ = rt_ok.frame(0.0);
    assert!(rt_ok.present_arm_pose_headless([360, 200]).is_ok());
    let vp_idx =
        rt_ok.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("vp")).unwrap();

    ok_w.set(140.0);
    let mut ok_frames = 0usize;
    for _ in 0..300 {
        let animating = rt_ok.frame(1.0 / 60.0);
        if rt_ok.core().frame.live_size_springs {
            ok_frames += 1;
            assert_eq!(rt_ok.core().last_frame_paint_passes(), 1);
            assert_eq!(retries(&rt_ok), 0);
            assert!(rt_ok.present_layer_content(ID).is_none());
            assert!(rt_ok.core().paint.present.as_deref().unwrap().armed_pose_layer().is_none());
            assert_eq!(
                rt_ok.core().paint.keep.or_init().recs[vp_idx].capture_slot(),
                BASE_CAPTURE_SLOT
            );
            assert!(!has_memo(&rt_ok));
        }
        if !animating {
            break;
        }
    }
    assert!(ok_frames >= 5);
    assert!(!rt_ok.core().frame.live_size_springs);
    assert!(!has_memo(&rt_ok));
    assert!(rt_ok.present_arm_pose_headless([360, 200]).is_ok());

    rt_ok.core_mut().motion.add_anim_sources(AnimSource::LIVE);
    rt_ok.core_mut().build();
    assert!(rt_ok.present_layer_content(ID).is_none());
    assert!(!has_memo(&rt_ok));
    let cleared = rt_ok.core().motion.anim_sources() & !AnimSource::LIVE;
    rt_ok.core_mut().motion.set_anim_sources(cleared);
    rt_ok.core_mut().build();
    assert!(rt_ok.present_arm_pose_headless([360, 200]).is_ok());
    assert_eq!(retries(&rt_ok), 0);
}

#[test]
fn open_motion_gate_preserves_overlay_chrome_opacity_track_exemption() {
    use crate::present::{FallbackReason, LayerTraits};
    use crate::runtime::AnimSource;

    const ID: RetainedLayerId = RetainedLayerId(44);
    let mut rt = Runtime::new(
        ThumbOnlyBar::new(true),
        thumb_only_view,
        (260.0, 190.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    let node_id =
        |k: &str| rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(k)).unwrap().id;
    let (track_id, row_id) = (node_id("scroll-bar"), node_id("to-r-0"));
    let seed_stale_memo = |rt: &mut Runtime<Rc<ThumbOnlyBar>>| {
        rt.core_mut().record_close_ineligible_memo(
            ID,
            [0.0, 0.0],
            [200.0, 140.0],
            LayerTraits::SUPPORTED_2D,
            FallbackReason::StickyOverlap,
        );
        rt.core().record_close_memo_digest(ID, 0xdead, 0xbeef);
    };
    let linear = Anim::new(rune_motion::Curve::linear(0.2));

    // Overlay scrollbar opacity fade alone stays exempt from `AnimSource::TRACKS` even when a
    // stale `close_ineligible` memo is evicted on the same build.
    rt.core_mut().scene.animate(track_id, rune_motion::prop::OPACITY, 1.0, linear);
    seed_stale_memo(&mut rt);
    rt.core_mut().motion.add_anim_sources(AnimSource::TRACKS);
    rt.core_mut().paint.present.as_deref_mut().unwrap().request_lazy_pose_arm();
    rt.core_mut().build();
    assert!(rt.present_arm_pose_headless([260, 190]).is_ok());

    // Any non-chrome opacity track breaks the exemption once a stale memo is evicted.
    rt.core_mut().scene.animate(row_id, rune_motion::prop::OPACITY, 0.5, linear);
    seed_stale_memo(&mut rt);
    rt.core_mut().paint.present.as_deref_mut().unwrap().request_lazy_pose_arm();
    rt.core_mut().build();
    assert!(rt.present_layer_content(ID).is_none());
    assert!(
        rt.core()
            .paint
            .keep
            .or_init()
            .retained
            .close_ineligible
            .iter()
            .flatten()
            .all(|m| m.id != ID)
    );

    // `AnimSource::LIVE` still passes through even when only overlay chrome opacity is animating.
    rt.core_mut().scene.snap(row_id, rune_motion::prop::OPACITY, 1.0);
    rt.core_mut().motion.add_anim_sources(AnimSource::LIVE);
    rt.core_mut().paint.present.as_deref_mut().unwrap().request_lazy_pose_arm();
    rt.core_mut().build();
    assert!(rt.present_layer_content(ID).is_none());

    let cleared = rt.core().motion.anim_sources() & !(AnimSource::TRACKS | AnimSource::LIVE);
    rt.core_mut().motion.set_anim_sources(cleared);
    rt.core_mut().paint.present.as_deref_mut().unwrap().request_lazy_pose_arm();
    rt.core_mut().build();
    assert!(rt.present_arm_pose_headless([260, 190]).is_ok());
}
