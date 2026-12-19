//! Engine-level unit and headless GPU tests for declarative scroll-chrome slot proofs,
//! `PaintKeep`-off fallback span tracking, discarded-frame event-time input rollback, late GPU
//! rejection reconciliation, and descendant `scroll_chrome` blocking.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;
use std::rc::Rc;

use crate::present::{
    LayerContentKey, POSE_CHROME_QUAD_BYTES, POSE_PROJECTION_UNIFORM_BYTES, PopulatedRange,
    PoseRejectReason, RetainedLayerId, RetainedLayerSpec, ScrollChromeDriver, ScrollConfig,
    VerticalNativeBarSnapshot, VerticalNativeChromeSpec,
};
use crate::{
    Anim, Color, Cx, Direction, Drag, El, Env, GesturePhase, Live, Phase, Runtime, ScrollPos,
    ScrollSpec, Spring, Tx, WheelEvent, col, el, text,
};

pub(super) const BG: Color = Color {
    r: 0.08,
    g: 0.10,
    b: 0.14,
    a: 1.0,
};
pub(super) const BOX_BG: Color = Color {
    r: 0.14,
    g: 0.17,
    b: 0.22,
    a: 1.0,
};
pub(super) const THUMB_C: Color = Color {
    r: 0.62,
    g: 0.72,
    b: 0.86,
    a: 0.90,
};

pub(super) struct TestNativeBar {
    pub(super) pos: Cell<ScrollPos>,
    track: Live<[f32; 4]>,
    slot: Live<[f32; 4]>,
    thumb: Live<[f32; 4]>,
    pub(super) fill: Live<Color>,
    opacity: Live<f32>,
    last_grabbed_offset: Cell<Option<f32>>,
}

impl TestNativeBar {
    pub(super) fn new() -> Rc<Self> {
        Rc::new(Self {
            pos: Cell::new(ScrollPos::default()),
            track: Live::new([0.0; 4]),
            slot: Live::new([0.0; 4]),
            thumb: Live::new([0.0; 4]),
            fill: Live::new(THUMB_C),
            opacity: Live::new(1.0),
            last_grabbed_offset: Cell::new(None),
        })
    }

    fn sync_rects(&self, mut at: ScrollPos) {
        at.viewport = at.drawn;
        self.pos.set(at);
        let len = (at.viewport[1] - 8.0).max(0.0);
        let shows = at.max[1] > 0.5 && len >= 32.0;
        let strip_len = if shows { len } else { 0.0 };
        self.track.snap([at.viewport[0] - 8.0, 4.0, 8.0, strip_len]);
        let raw_len = (len * at.viewport[1] / (at.viewport[1] + at.max[1]).max(1.0))
            .max(32.0)
            .min(len);
        let raw_top = if at.max[1] > 0.0 {
            (len - raw_len) * (at.offset[1] / at.max[1]).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let top = raw_top + 2.0;
        let h = if shows { (raw_len - 4.0).max(0.0) } else { 0.0 };
        self.slot.snap([2.0, top, 4.0, h]);
        self.thumb.snap([0.0, 0.0, 4.0, h]);
    }
}

pub(super) struct TestDriver(pub(super) Rc<TestNativeBar>);

impl ScrollChromeDriver for TestDriver {
    fn on_normal_scroll(&self, at: ScrollPos, _scrolled: bool, _instant: bool, _now: f64) {
        self.0.sync_rects(at);
    }

    fn snapshot_vertical_native(&self, _now: f64) -> Option<VerticalNativeBarSnapshot> {
        let at = self.0.pos.get();
        let len = at.viewport[1] - 8.0;
        let shows = at.max[1] > 0.5 && len >= 32.0;
        Some(VerticalNativeBarSnapshot {
            spec: VerticalNativeChromeSpec {
                viewport_size: at.viewport,
                max_scroll: at.max,
                strip_width: 8.0,
                thumb_width: 4.0,
                widest_width: 4.0,
                edge_gap: 2.0,
                top_offset: 0.0,
                end_offset: 0.0,
                inset: 4.0,
                min_thumb: 32.0,
                clear_border: 2.0,
                device_pixels: 0.0,
                gutter: false,
                centered: false,
                thumb_only: false,
                rtl: at.direction == Direction::Rtl,
            },
            visible: shows,
            overlay: false,
        })
    }

    fn commit_pose_scroll(
        &self,
        mut at: ScrollPos,
        slot_local_rect: [f32; 4],
        thumb_local_rect: [f32; 4],
        _overlay: bool,
        _now: f64,
    ) {
        at.viewport = at.drawn;
        self.0.pos.set(at);
        self.0.slot.store_quiet(slot_local_rect);
        self.0.thumb.store_quiet(thumb_local_rect);
    }
}

fn attach_test_bar(viewport: El, bar: Rc<TestNativeBar>) -> El {
    attach_test_bar_with(viewport, bar.clone(), Rc::new(TestDriver(bar)), ("chrome_tests", 1, 1), None)
}

pub(super) fn attach_test_bar_with(
    viewport: El,
    bar: Rc<TestNativeBar>,
    driver: Rc<dyn ScrollChromeDriver>,
    site: (&'static str, u32, u32),
    track_fill: Option<Color>,
) -> El {
    let (_area, key, outer, viewport) = viewport.wrap_scroll_area(site);
    let viewport = viewport.bind_path(move |_, patch| {
        patch.native_scroll_chrome(driver.clone());
    });
    outer
        .bind_path(move |area_path, patch| {
            let target = crate::child_path(area_path, &key);
            let drag_bar = bar.clone();
            let slot = el()
                .key("thumb-slot")
                .absolute(0.0, 0.0)
                .live_rect(bar.slot.smooth(Spring::NONE))
                .child(
                    el().key("thumb")
                        .absolute(0.0, 0.0)
                        .live_rect(bar.thumb.smooth(Spring::NONE))
                        .radius(2.0)
                        .live_fill(bar.fill.smooth(Spring::NONE)),
                );
            let track = el()
                .key("scroll-bar")
                .absolute(0.0, 0.0)
                .live_rect(&bar.track)
                .live_opacity(
                    bar.opacity
                        .smooth_with(Anim::INSTANT)
                        .rest_with(Anim::INSTANT),
                )
                .a11y_hidden()
                .wheel_scrolls(target)
                .on_drag_any(move |d: &mut Drag, tx: &mut Tx| {
                    tx.live_only();
                    if d.phase == Phase::Down {
                        drag_bar
                            .last_grabbed_offset
                            .set(Some(drag_bar.pos.get().offset[1]));
                    }
                })
                .child(slot);
            patch.child(match track_fill { Some(c) => track.fill(c), None => track });
        })
        .child(viewport)
}

#[derive(Clone)]
pub(super) struct HarnessState {
    pub(super) bar: Rc<TestNativeBar>,
    pub(super) retained: bool,
}

pub(super) fn harness_view(s: &HarnessState, _: &mut Cx<HarnessState>) -> El {
    let mut vp = col()
        .key("vp")
        .absolute(16.0, 20.0)
        .size(200.0, 140.0)
        .fill(BOX_BG)
        .padding(6.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .children((0..24usize).map(|i| {
            el().key(format!("r-{i}"))
                .w_full()
                .h(24.0)
                .child(text(format!("Line {i:02} content")).color(Color::WHITE))
        }));
    if s.retained {
        vp = vp.retained_layer(RetainedLayerSpec::new(RetainedLayerId(1)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, 900.0), 0.0),
        ));
    }
    el().w_full()
        .h_full()
        .fill(BG)
        .child(attach_test_bar(vp, s.bar.clone()))
        // Unrelated raised sibling exercises Pass 1 (`keep.in_lifted == true`) without blocking
        // Pass 0 suffix scrollbar slot certification!
        .child(
            el().key("unrelated-lifted-badge")
                .absolute(228.0, 8.0)
                .size(20.0, 16.0)
                .fill(BOX_BG)
                .raise(),
        )
}

#[test]
fn slot_proof_holds_when_paint_keep_off_and_discarded_pose_frame_rolls_back_on_input() {
    let bar = TestNativeBar::new();
    let mut rt = Runtime::new(
        HarnessState {
            bar: bar.clone(),
            retained: true,
        },
        harness_view,
        (260.0, 190.0),
        Env::new(true, 1.5),
    );
    let _ = rt.frame(0.0);

    // Force `PaintKeep::recording == false` (`off_once = true`) and rebuild to verify
    // `bridge.chrome_paint_spans` proves the exact suffix slot without `PaintKeep::recs`.
    rt.core_mut().paint.keep.or_insert().off_once = true;
    rt.core_mut().build();
    let arm_plan = rt
        .present_arm_pose_headless([390, 285])
        .expect("chrome_paint_spans must certify suffix thumb slot when PaintKeep is off");
    assert_eq!(arm_plan.chrome_count, 1);

    // Also verify normal `PaintKeep::recording == true` certification succeeds with the unrelated
    // `.raise()` sibling leaving `keep.in_lifted == true` after Pass 1!
    rt.core_mut().build();
    assert!(
        rt.core().paint.keep.or_init().in_lifted,
        "Pass 1 ran for raised sibling"
    );
    let _ = rt
        .present_arm_pose_headless([390, 285])
        .expect("unrelated raised sibling must not break Pass 0 suffix slot proof");

    // Step one valid PoseOnly scroll to y = 80 and settle it.
    rt.wheel_event(
        WheelEvent::new(0.0, -80.0)
            .at(100.0, 80.0)
            .phase(GesturePhase::Began)
            .precise(true)
            .notch(false),
    );
    let _ = rt.present_step_pose_headless([390, 285]).unwrap();
    assert_eq!(bar.pos.get().offset[1], 80.0);

    // Repeated pointer moves at the same presented frame must be an O(1) no-op (zero unbounded
    // `keep.moved` growth).
    let moved_before = rt.core().paint.keep.or_init().moved.len();
    for step in 0..10 {
        rt.pointer_move(40.0 + step as f32, 60.0);
    }
    assert_eq!(
        rt.core().paint.keep.or_init().moved.len(),
        moved_before,
        "repeated pointer moves at unchanged presented frame must not push to keep.moved"
    );

    // Step a second PoseOnly scroll to y = 180, then simulate GPU submit failure (`Discarded`)!
    rt.wheel_event(
        WheelEvent::new(0.0, -100.0)
            .at(100.0, 80.0)
            .phase(GesturePhase::Moved)
            .precise(true)
            .notch(false),
    );
    let failed_plan = rt
        .core_mut()
        .step_retained_pose_only([390, 285], 1, 1)
        .unwrap();
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .note_pose_submit_failed(failed_plan.encoded_frame_id, PoseRejectReason::SubmitFailed);

    // Right after submit failure (before any full frame runs), pointer press on the track MUST
    // resolve against the last non-discarded `PresentedFrame` on screen (`offset_y == 80.0`),
    // NOT the discarded `180.0` frame!
    rt.pointer_move(212.0, 40.0);
    rt.pointer_down(212.0, 40.0);
    rt.pointer_up(212.0, 40.0);
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(
        bar.last_grabbed_offset.get(),
        Some(80.0),
        "event-time input lookup must ignore discarded pose frames and roll back to 80.0"
    );
    assert_eq!(
        bar.pos.get().offset[1],
        180.0,
        "ensuing normal frame after rollback must re-run on_normal_scroll to authoritative 180.0"
    );
}

#[test]
fn nested_descendant_scroll_chrome_blocks_outer_pose_only_fail_closed() {
    fn nested_view(bar: &Rc<TestNativeBar>, _: &mut Cx<Rc<TestNativeBar>>) -> El {
        let inner = attach_test_bar(
            col()
                .key("inner")
                .size(160.0, 80.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(el().size(150.0, 300.0).fill(BOX_BG)),
            bar.clone(),
        );
        let outer_spec = RetainedLayerSpec::new(RetainedLayerId(1)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, 600.0), 0.0),
        );
        el().w_full().h_full().child(
            col()
                .key("outer")
                .size(220.0, 140.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(inner)
                .child(el().size(200.0, 500.0).fill(BOX_BG))
                .retained_layer(outer_spec),
        )
    }

    let mut rt = Runtime::new(TestNativeBar::new(), nested_view, (240.0, 160.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    let _ = rt.frame(0.0);
    assert!(
        rt.present_arm_pose_headless([240, 160]).is_ok(),
        "idle descendant scroll_chrome on stationary inner scroll must admit outer PoseOnly"
    );
    let bar_id = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("scroll-bar")).unwrap().id;
    rt.core_mut().scene.animate(
        bar_id,
        rune_motion::prop::OPACITY,
        0.5,
        Anim::new(rune_motion::Curve::linear(0.2)),
    );
    assert!(rt.core().scene.store().is_node_animating(bar_id));
    rt.core_mut().paint.keep.or_insert().off_once = true;
    rt.core_mut().build();
    assert_eq!(
        rt.present_arm_pose_headless([240, 160]),
        Err(PoseRejectReason::UnsupportedSubtree),
        "animating descendant scroll_chrome must block outer PoseOnly fail-closed"
    );
}

#[cfg(not(target_arch = "wasm32"))]
mod gpu_reconcile {
    use crate::render::pose::StagedPoseOp;
    use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};

    use super::*;

    fn diff_rgba(a: &[u8], b: &[u8]) -> usize {
        a.chunks_exact(4)
            .zip(b.chunks_exact(4))
            .filter(|(pa, pb)| pa != pb)
            .count()
    }

    #[test]
    fn late_gpu_pose_rejection_reconciles_both_content_and_chrome_with_zero_stale_suffix() {
        let Some(gpu) = Gpu::test_headless() else {
            return;
        };
        let mut rt = Runtime::new(
            HarnessState {
                bar: TestNativeBar::new(),
                retained: true,
            },
            harness_view,
            (260.0, 190.0),
            Env::new(true, 1.5),
        );
        let _ = rt.frame(0.0);
        let (px_w, px_h) = (390u32, 285u32);
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let target = Offscreen::new(&gpu.device, px_w, px_h);
        let _ = renderer
            .arm_retained_pose_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt)
            .unwrap();
        assert_eq!(
            rt.present_pose_telemetry().arms_committed,
            1,
            "compose::draw_default_ui ArmAndDraw must increment PoseTelemetry::arms_committed"
        );
        let child_uploads0 = renderer.upload_staging_stats().writes;

        // Step one clean PoseOnly frame and verify separate 16B content + 128B chrome accounting.
        rt.wheel_event(
            WheelEvent::new(0.0, -90.0)
                .at(100.0, 80.0)
                .phase(GesturePhase::Began)
                .precise(true)
                .notch(false),
        );
        let (_, sub1) = renderer
            .step_retained_pose_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt)
            .unwrap();
        assert!(sub1.wrote_projection);
        assert_eq!(
            renderer.upload_staging_stats().writes,
            child_uploads0,
            "0 child instance uploads during PoseOnly chrome patch"
        );
        assert_eq!(sub1.chrome_quads_written, 1);
        assert_eq!(sub1.chrome_bytes_written, POSE_CHROME_QUAD_BYTES);
        assert_eq!(
            rt.present_pose_telemetry().total_pose_payload_bytes(),
            POSE_PROJECTION_UNIFORM_BYTES + POSE_CHROME_QUAD_BYTES
        );

        // Step a second PoseOnly frame to y = 180, then corrupt `content_key` on the staged plan
        // to force a LATE GPU rejection inside `Frame::draw_ui` (`draw_default_ui`)!
        rt.wheel_event(
            WheelEvent::new(0.0, -90.0)
                .at(100.0, 80.0)
                .phase(GesturePhase::Moved)
                .precise(true)
                .notch(false),
        );
        let (a, b) = renderer.pose_epochs();
        let mut bad_plan = rt
            .core_mut()
            .step_retained_pose_only([px_w, px_h], a, b)
            .unwrap();
        bad_plan.content_key = LayerContentKey(999_999);
        renderer.stage_pose_op(&gpu.device, StagedPoseOp::PoseOnly(bad_plan));

        let mut enc = gpu.device.create_command_encoder(&Default::default());
        {
            let mut frame = crate::compose::Frame {
                device: &gpu.device,
                queue: &gpu.queue,
                encoder: &mut enc,
                target: &target.view,
                format: OFFSCREEN_FORMAT,
                size: (px_w, px_h),
                dt: 0.0,
                update_ms: 0.0,
                rt: &mut rt,
                ui: &mut renderer,
            };
            frame.draw_ui();
        }
        target.copy(&mut enc);
        let _ = renderer.submit(&gpu.queue, enc);
        let reconciled_px = target.read(&gpu.device);
        assert!(!renderer.is_pose_armed(), "late GPU rejection disarms pose");

        // Compare against a plain non-retained reference Runtime scrolled once to y = 180:
        // verifies ZERO stale suffix thumb and ZERO double scroll!
        let mut ref_rt = Runtime::new(
            HarnessState {
                bar: TestNativeBar::new(),
                retained: false,
            },
            harness_view,
            (260.0, 190.0),
            Env::new(true, 1.5),
        );
        let _ = ref_rt.frame(0.0);
        ref_rt.wheel_event(
            WheelEvent::new(0.0, -180.0)
                .at(100.0, 80.0)
                .phase(GesturePhase::Began)
                .precise(true)
                .notch(false),
        );
        let _ = ref_rt.frame(1.0 / 60.0);
        let mut ref_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let ref_target = Offscreen::new(&gpu.device, px_w, px_h);
        ref_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &ref_target, &mut ref_rt);
        let ref_px = ref_target.read(&gpu.device);

        assert_eq!(
            diff_rgba(&reconciled_px, &ref_px),
            0,
            "late GPU pose rejection must render authoritative full content AND chrome with 0 pixel diff"
        );
    }
}

#[test]
fn uncertifiable_scroll_chrome_routes_directly_to_passthrough_without_retry() {
    fn scaled_outer_view(bar: &Rc<TestNativeBar>, _: &mut Cx<Rc<TestNativeBar>>) -> El {
        let vp = col()
            .key("vp")
            .absolute(16.0, 20.0)
            .size(200.0, 140.0)
            .fill(BOX_BG)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..24usize).map(|i| {
                el().key(format!("r-{i}"))
                    .w_full()
                    .h(24.0)
                    .child(text(format!("Line {i:02}")).color(Color::WHITE))
            }))
            .retained_layer(RetainedLayerSpec::new(RetainedLayerId(9)).with_scroll(
                ScrollConfig::vertical(PopulatedRange::vertical(0.0, 900.0), 0.0),
            ));
        el().w_full()
            .h_full()
            .fill(BG)
            .child(attach_test_bar(vp, bar.clone()).scale(0.95))
    }

    let bar = TestNativeBar::new();
    let mut rt = Runtime::new(bar, scaled_outer_view, (260.0, 190.0), Env::new(true, 1.0));
    let _ = rt.frame(0.0);
    assert!(
        rt.present_layer_content(RetainedLayerId(9)).is_none(),
        "scaled outer scroll_chrome container must pass through instead of capturing eligible content"
    );
    let bridge = rt.core().paint.present.as_deref().expect("present bridge active");
    assert!(
        bridge.fallback_fresh_ids.is_empty(),
        "pre-paint scroll_chrome passthrough must not trigger post-paint fallback retries: {:?}",
        bridge.fallback_fresh_ids
    );
    let vp_idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("vp"))
        .expect("vp node");
    assert_eq!(
        rt.core().paint.keep.or_init().recs[vp_idx].capture_slot(),
        super::keep::BASE_CAPTURE_SLOT,
        "passthrough scrollport must stay on BASE_CAPTURE_SLOT = 0"
    );
}

#[test]
fn uncertified_scroll_chrome_memoizes_fallback_with_zero_repeated_retries() {
    struct SkewedThumbDriver(Rc<TestNativeBar>);
    impl ScrollChromeDriver for SkewedThumbDriver {
        fn on_normal_scroll(&self, at: ScrollPos, scrolled: bool, instant: bool, now: f64) {
            TestDriver(self.0.clone()).on_normal_scroll(at, scrolled, instant, now);
        }
        fn snapshot_vertical_native(&self, now: f64) -> Option<VerticalNativeBarSnapshot> {
            let mut snap = TestDriver(self.0.clone()).snapshot_vertical_native(now)?;
            // Shift `edge_gap` by 1 pt so open precheck passes and close byte-parity fails.
            snap.spec.edge_gap = 3.0;
            Some(snap)
        }
        fn commit_pose_scroll(&self, at: ScrollPos, slot: [f32; 4], thumb: [f32; 4], overlay: bool, now: f64) {
            TestDriver(self.0.clone()).commit_pose_scroll(at, slot, thumb, overlay, now);
        }
    }
    fn skewed_bar_view(bar: &Rc<TestNativeBar>, _: &mut Cx<Rc<TestNativeBar>>) -> El {
        let vp = col()
            .key("vp")
            .absolute(16.0, 20.0)
            .size(200.0, 140.0)
            .fill(BOX_BG)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..24usize).map(|i| {
                el().key(format!("r-{i}"))
                    .w_full()
                    .h(24.0)
                    .fill(BOX_BG)
                    .on_drag_any(|_: &mut Drag, tx: &mut Tx| tx.live_only())
                    .child(text(format!("Line {i:02}")).color(Color::WHITE))
            }))
            .retained_layer(RetainedLayerSpec::new(RetainedLayerId(11)).with_scroll(
                ScrollConfig::vertical(PopulatedRange::vertical(0.0, 900.0), 0.0),
            ));
        let drv = Rc::new(SkewedThumbDriver(bar.clone()));
        el().w_full().h_full().fill(BG).child(attach_test_bar_with(vp, bar.clone(), drv, ("chrome_tests", 99, 1), None))
    }

    let bar = TestNativeBar::new();
    let mut rt = Runtime::new(bar, skewed_bar_view, (260.0, 190.0), Env::new(true, 1.0));
    let _ = rt.frame(0.0);
    assert!(
        rt.present_layer_content(RetainedLayerId(11)).is_none(),
        "uncertified scroll chrome must splice back to fallback"
    );
    assert_eq!(rt.core().paint.keep.or_init().stats.retained_retry_frames, 0, "stationary splice must avoid RetainedRetry");
    let row_id = |k: &str| rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(k)).unwrap().id;
    let (r0, r5, r20) = (row_id("r-0"), row_id("r-5"), row_id("r-20"));
    assert!(rt.core().hit.hits.iter().any(|&(id, _)| id == r0));
    let r5_hit = rt.core().hit.hits.iter().find(|&&(id, _)| id == r5).map(|&(_, r)| r).expect("r-5 hit");
    assert!(r5_hit[3] <= 160.0 + 1e-3, "straddling row hit must clip to viewport bottom: {r5_hit:?}");
    assert!(!rt.core().hit.hits.iter().any(|&(id, _)| id == r20), "overscan row hit must be clipped out");
    let spliced_rows: Vec<_> = rt.core().instances.iter()
        .filter(|q| q.kind() == Some(rune_paint::Kind::Rect) && (q.rect[0] - 16.0).abs() < 0.5 && (q.rect[2] - 200.0).abs() < 0.5 && (q.rect[3] - 24.0).abs() < 0.5)
        .collect();
    assert!(spliced_rows.len() >= 6 && spliced_rows.iter().all(|q| q.clip[0] >= 16.0 && q.clip[1] >= 20.0 && q.clip[2] <= 216.0 && q.clip[3] <= 160.0));
    assert!(
        rt.core()
            .paint
            .keep.or_init()
            .retained
            .close_ineligible
            .iter()
            .flatten()
            .any(|m| m.id == RetainedLayerId(11)),
        "uncertified scroll chrome retry must populate close_ineligible memo"
    );

    // Subsequent builds at the same commit/nodes gen and viewport span must take open-time
    // passthrough directly with 0 repeated `RetainedRetry` passes!
    for _ in 0..3 {
        rt.core_mut().build();
        let bridge = rt.core().paint.present.as_deref().expect("bridge");
        assert!(
            !bridge.retry_fallback_build && bridge.fallback_fresh_ids.is_empty(),
            "memoized uncertified chrome must not trigger repeated RetainedRetry double-paints"
        );
    }
}

#[test]
fn project_kept_chrome_reseeds_bar_after_clear_retained_pose_chrome_watch() {
    let bar = TestNativeBar::new();
    let mut rt = Runtime::new(
        HarnessState {
            bar: bar.clone(),
            retained: true,
        },
        harness_view,
        (260.0, 190.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    let vp_id = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("vp"))
        .expect("vp node")
        .id;

    // Simulate disarm clearing `st.chrome_watch.told = None`, then an anchor keep updating `st.offset`.
    rt.core_mut().clear_retained_pose_chrome_watch();
    rt.core_mut().scroll.scrolls.get_mut(&vp_id).unwrap().offset = 64.0;
    assert!(
        rt.core_mut().project_kept_chrome(false),
        "project_kept_chrome must re-seed Bar::pos when chrome_watch.told is None"
    );
    assert_eq!(
        bar.pos.get().offset[1],
        64.0,
        "Bar::pos must match authoritative ScrollState after clear_retained_pose_chrome_watch"
    );
}

#[test]
fn pose_telemetry_records_no_armed_subreasons_and_arms_committed() {
    use rune_present::PoseNoArmedReason;

    let bar = TestNativeBar::new();
    let mut rt = Runtime::new(
        HarnessState {
            bar,
            retained: true,
        },
        harness_view,
        (260.0, 190.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    let tel0 = rt.present_pose_telemetry();

    // Wheeling an unarmed captured retained viewport increments `NoArmedLayer` + `NotYetCommitted`.
    rt.wheel_event(
        WheelEvent::new(0.0, -24.0)
            .at(100.0, 80.0)
            .phase(GesturePhase::Began)
            .precise(true)
            .notch(false),
    );
    let tel1 = rt.present_pose_telemetry();
    assert_eq!(
        tel1.rejection_count(PoseRejectReason::NoArmedLayer),
        tel0.rejection_count(PoseRejectReason::NoArmedLayer) + 1
    );
    assert_eq!(
        tel1.no_armed_subreason_count(PoseNoArmedReason::NotYetCommitted),
        tel0.no_armed_subreason_count(PoseNoArmedReason::NotYetCommitted) + 1,
        "unarmed captured wheel must increment NotYetCommitted subreason"
    );

    let sub_sum: u64 = tel1.no_armed_subreasons.iter().sum();
    assert_eq!(
        sub_sum,
        tel1.rejection_count(PoseRejectReason::NoArmedLayer),
        "every NoArmedLayer rejection must map 1-to-1 to a matching PoseNoArmedReason subreason"
    );

    // Committing an arm through PresentBridge::commit_armed_pose directly increments arms_committed.
    let _ = rt.present_arm_pose_headless([260, 190]).expect("arm headless");
    let tel2 = rt.present_pose_telemetry();
    assert_eq!(tel2.arms_committed, tel1.arms_committed + 1);
    assert!(tel2.is_monotonic_from(&tel1));
}

#[test]
fn transient_chrome_memo_invalidates_once_scrollbar_state_settles() {
    let bar = TestNativeBar::new();
    let mut rt = Runtime::new(
        HarnessState {
            bar: bar.clone(),
            retained: true,
        },
        harness_view,
        (260.0, 190.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    let vp_idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("vp"))
        .expect("vp");
    let track_id = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("scroll-bar"))
        .expect("scroll-bar")
        .id;

    // Simulate a transient animation on the scrollbar track and record a close-time chrome memo.
    rt.core_mut().scene.animate(
        track_id,
        rune_motion::prop::OPACITY,
        0.5,
        Anim::new(rune_motion::Curve::linear(0.2)),
    );
    let key_anim = rt.core().scroll_chrome_memo_key(vp_idx);
    rt.core_mut().record_close_ineligible_memo(
        RetainedLayerId(1),
        [0.0, 0.0],
        [200.0, 140.0],
        crate::present::LayerTraits::SUPPORTED_2D,
        crate::present::FallbackReason::StickyOverlap,
    );
    rt.core().record_chrome_memo_key(RetainedLayerId(1), key_anim);

    // Once the transient scrollbar animation settles, the memo key changes and invalidates
    // `close_ineligible_memo` so `PoseOnly` re-evaluates and certifies cleanly!
    rt.core_mut()
        .scene
        .snap(track_id, rune_motion::prop::OPACITY, 1.0);
    let key_settled = rt.core().scroll_chrome_memo_key(vp_idx);
    assert_ne!(key_anim, key_settled, "settling scrollbar animation must change memo key");
    rt.core_mut().build();
    assert!(
        rt.present_layer_content(RetainedLayerId(1)).is_some(),
        "settled scrollbar must invalidate transient chrome memo and re-admit PoseOnly"
    );
}

#[test]
fn glide_suppression_is_scoped_strictly_to_the_gesturing_scrollport() {
    struct RecDriver {
        bar: Rc<TestNativeBar>,
        last_suppress: Cell<Option<bool>>,
    }
    impl ScrollChromeDriver for RecDriver {
        fn on_normal_scroll(&self, at: ScrollPos, scrolled: bool, _instant: bool, _now: f64) {
            self.last_suppress.set(Some(scrolled));
            self.bar.sync_rects(at);
        }
        fn snapshot_vertical_native(&self, now: f64) -> Option<VerticalNativeBarSnapshot> {
            TestDriver(self.bar.clone()).snapshot_vertical_native(now)
        }
        fn commit_pose_scroll(
            &self,
            at: ScrollPos,
            slot: [f32; 4],
            thumb: [f32; 4],
            overlay: bool,
            now: f64,
        ) {
            TestDriver(self.bar.clone()).commit_pose_scroll(at, slot, thumb, overlay, now);
        }
    }
    #[derive(Clone)]
    struct DualState {
        drv_a: Rc<RecDriver>,
        drv_b: Rc<RecDriver>,
        h_b: f32,
    }
    fn dual_view(s: &DualState, _: &mut Cx<DualState>) -> El {
        let (da, db) = (s.drv_a.clone(), s.drv_b.clone());
        let pa = col()
            .key("pane-a")
            .absolute(0.0, 0.0)
            .size(120.0, 140.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .bind_path(move |_, p| {
                p.native_scroll_chrome(da.clone());
            })
            .child(el().w_full().h(600.0))
            .retained_layer(RetainedLayerSpec::new(RetainedLayerId(21)).with_scroll(
                ScrollConfig::vertical(PopulatedRange::vertical(0.0, 600.0), 0.0),
            ));
        let pb = col()
            .key("pane-b")
            .absolute(130.0, 0.0)
            .size(120.0, 140.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .bind_path(move |_, p| {
                p.native_scroll_chrome(db.clone());
            })
            .child(el().w_full().h(s.h_b));
        el().w_full().h_full().child(pa).child(pb)
    }
    let drv_a = Rc::new(RecDriver { bar: TestNativeBar::new(), last_suppress: Cell::new(None) });
    let drv_b = Rc::new(RecDriver { bar: TestNativeBar::new(), last_suppress: Cell::new(None) });
    let mut rt = Runtime::new(
        DualState { drv_a: drv_a.clone(), drv_b: drv_b.clone(), h_b: 500.0 },
        dual_view,
        (260.0, 160.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    drv_a.last_suppress.set(None);
    drv_b.last_suppress.set(None);

    // Phased scroll on Pane A + idle content growth on Pane B: Pane A suppresses glide, Pane B does NOT!
    rt.wheel_event(WheelEvent::new(0.0, -30.0).at(50.0, 50.0).phase(GesturePhase::Began).precise(true));
    rt.update(|s, _| s.h_b = 900.0);
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(drv_a.last_suppress.get(), Some(true), "gesturing Pane A must suppress length glide");
    assert_eq!(drv_b.last_suppress.get(), Some(false), "unrelated Pane B must preserve idle growth glide");
}

#[test]
fn stale_bar_pos_and_visible_track_rejected_in_precheck_without_retry() {
    let bar = TestNativeBar::new();
    let mut rt = Runtime::new(HarnessState { bar: bar.clone(), retained: true }, harness_view, (260.0, 190.0), Env::new(true, 1.0));
    let _ = rt.frame(0.0);
    assert!(rt.present_layer_content(RetainedLayerId(1)).is_some());
    let vp_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("vp")).expect("vp");

    // Stale `Bar::pos` `max_scroll[1]` mismatch blocks at open precheck with zero retry or memo.
    let orig = bar.pos.get();
    let key_before = rt.core().scroll_chrome_memo_key(vp_idx);
    let mut stale = orig;
    stale.max[1] += 200.0;
    bar.pos.set(stale);
    assert_eq!(rt.core().scroll_chrome_memo_key(vp_idx), key_before, "max_scroll[1] drift with unchanged visibility must not churn memo key");
    assert!(rt.core().scroll_chrome_blocks_open(vp_idx), "stale max_scroll[1] must reject in precheck");
    let retries0 = rt.core().paint.keep.or_init().stats.retained_retry_frames;
    rt.core_mut().build();
    assert!(rt.present_layer_content(RetainedLayerId(1)).is_none());
    let bridge = rt.core().paint.present.as_deref().expect("bridge");
    assert!(!bridge.retry_fallback_build && bridge.fallback_fresh_ids.is_empty());
    assert_eq!(rt.core().paint.keep.or_init().stats.retained_retry_frames, retries0);
    assert!(!rt.core().paint.keep.or_init().retained.close_ineligible.iter().flatten().any(|m| m.id == RetainedLayerId(1)));

    // Stale viewport height also rejects before capture; restoring admits.
    let mut bad_vp = orig;
    bad_vp.viewport[1] += 40.0;
    bar.pos.set(bad_vp);
    assert!(rt.core().scroll_chrome_blocks_open(vp_idx));
    bar.pos.set(orig);
    assert!(!rt.core().scroll_chrome_blocks_open(vp_idx));
    rt.core_mut().build();
    assert!(rt.present_layer_content(RetainedLayerId(1)).is_some());

    // Non-thumb visible fill inside `"scroll-bar"` also rejects in open precheck without retry/memo.
    let fbar = TestNativeBar::new();
    let mut frt = Runtime::new(fbar, |b, _| {
        let vp = col().key("fvp").absolute(16.0, 20.0).size(200.0, 140.0).fill(BOX_BG)
            .scroll(ScrollSpec { stick_bottom: false }).child(el().w_full().h(600.0))
            .retained_layer(RetainedLayerSpec::new(RetainedLayerId(12)).with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 900.0), 0.0)));
        el().w_full().h_full().fill(BG).child(attach_test_bar_with(vp, b.clone(), Rc::new(TestDriver(b.clone())), ("chrome_tests", 12, 1), Some(BOX_BG)))
    }, (260.0, 190.0), Env::new(true, 1.0));
    let _ = frt.frame(0.0);
    assert!(frt.present_layer_content(RetainedLayerId(12)).is_none());
    assert_eq!(frt.core().paint.keep.or_init().stats.retained_retry_frames, 0);
    assert!(!frt.core().paint.keep.or_init().retained.close_ineligible.iter().flatten().any(|m| m.id == RetainedLayerId(12)));
}

#[test]
fn lazy_pose_arm_admits_hidden_and_pulsing_t0_overlay_scrollbar_with_zero_hit() {
    struct OverlayDriver {
        bar: Rc<TestNativeBar>,
        visible: Rc<Cell<bool>>,
    }
    impl ScrollChromeDriver for OverlayDriver {
        fn on_normal_scroll(&self, at: ScrollPos, _scrolled: bool, _instant: bool, _now: f64) {
            self.bar.sync_rects(at);
        }
        fn snapshot_vertical_native(&self, now: f64) -> Option<VerticalNativeBarSnapshot> {
            let mut snap = TestDriver(self.bar.clone()).snapshot_vertical_native(now)?;
            snap.overlay = true;
            snap.visible = self.visible.get();
            Some(snap)
        }
        fn commit_pose_scroll(&self, at: ScrollPos, slot: [f32; 4], thumb: [f32; 4], overlay: bool, now: f64) {
            TestDriver(self.bar.clone()).commit_pose_scroll(at, slot, thumb, overlay, now);
        }
    }
    #[derive(Clone)]
    struct OverlayState { bar: Rc<TestNativeBar>, visible: Rc<Cell<bool>> }
    fn overlay_view(s: &OverlayState, _: &mut Cx<OverlayState>) -> El {
        let vp = col().key("ov-vp").absolute(16.0, 20.0).size(200.0, 140.0).fill(BOX_BG)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..24usize).map(|i| el().key(format!("ov-r-{i}")).w_full().h(24.0).child(text(format!("Row {i}")).color(Color::WHITE))))
            .retained_layer(RetainedLayerSpec::new(RetainedLayerId(31)).with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 900.0), 0.0)));
        let drv = Rc::new(OverlayDriver { bar: s.bar.clone(), visible: s.visible.clone() });
        el().w_full().h_full().fill(BG).child(attach_test_bar_with(vp, s.bar.clone(), drv, ("chrome_tests", 31, 1), None))
    }

    let bar = TestNativeBar::new();
    bar.opacity.snap(0.0);
    let visible = Rc::new(Cell::new(false));
    let mut rt = Runtime::new(
        OverlayState { bar: bar.clone(), visible: visible.clone() },
        overlay_view,
        (260.0, 190.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    let vp_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("ov-vp")).unwrap();
    let track_id = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("scroll-bar")).unwrap().id;
    assert_eq!(rt.present_arm_pose_headless([260, 190]), Err(PoseRejectReason::UnsupportedSubtree));
    assert!(rt.present_layer_content(RetainedLayerId(31)).is_none());

    // Frame 1 lazy arm for `Phase::Hidden` (visible = false, opacity = 0) and `t = 0` `Phase::Pulsing`.
    for is_pulsing in [false, true] {
        visible.set(is_pulsing);
        if is_pulsing {
            rt.core_mut().paint.present.as_deref_mut().unwrap().clear_lazy_pose_arm();
            rt.core_mut().scene.animate(track_id, rune_motion::prop::OPACITY, 1.0, Anim::new(rune_motion::Curve::linear(0.2)));
            assert!(rt.core().scroll_chrome_blocks_open(vp_idx), "t=0 pulsing without lazy arm must stay blocked");
        }
        rt.core_mut().paint.present.as_deref_mut().unwrap().request_lazy_pose_arm();
        let retries0 = rt.core().paint.keep.or_init().stats.retained_retry_frames;
        rt.core_mut().build();
        assert_eq!(rt.core().paint.keep.or_init().stats.retained_retry_frames, retries0);
        let plan = rt.present_arm_pose_headless([260, 190]).expect("lazy arm accepts hidden/t=0 overlay");
        assert_eq!(plan.chrome_count, 1);
        assert_eq!(plan.chrome[0].instance.kind(), Some(rune_paint::Kind::Rect));
        assert_eq!(plan.chrome[0].instance.fill, [0.0; 4]);
        assert_eq!(plan.chrome[0].instance.params[3], 0.0);
        assert!(!rt.core().hit.hits.iter().any(|&(id, _)| id == track_id));
        assert!(!rt.core().armed_chrome_hit_target_missing());
    }
}
