//! Unit and headless GPU parity tests for retained pose-only scroll glyph coverage and fixed
//! viewport backgrounds:
//! - Multi-screen wrapped paragraph glyph capture & `PoseOnly` pixel parity (no missing glyphs below
//!   1x window `vp`, and accurate narrowing when lines/paragraphs exceed the bounded capture window)
//! - Partially omitted glyph bands and unshaped waiting `ParagraphLayout` paragraphs never falsely
//!   claim full `PopulatedRange` coverage
//! - Fixed scroll viewport background, border, and root wheel hit box stay in the non-posed prefix
//!   (no sliding viewport background/border strip, no lost root wheel target after scrolling > 1 vp)
//! - Descendant `virtual_rows` lists intersect coverage with measured mounted extents (stripping
//!   virtual leading/trailing spacer padding) and block `PoseOnly` until virtual-window admission
//! - `.scroll_fade(...)` over a flat opaque backdrop certifies scrim-based retention, while
//!   when top fade is zero at `offset == 0`

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use rune_motion::Vec2;
use rune_paint::KIND_GLYPH;
use rune_present::POSE_MAX_CAPTURE_OVERSCAN_VP;

use crate::present::{
    FallbackReason, PopulatedRange, PoseRejectReason, PresenterFeedback, RetainedLayerId,
    RetainedLayerSpec, ScrollConfig,
};
use crate::{
    Color, Cx, El, Env, GrowthSpec, Runtime, ScrollFade, ScrollSpec, TextEdit, TextStyle,
    WheelEvent, col, el, text, text_input,
};

const WINDOW_BG: Color = Color {
    r: 0.06,
    g: 0.07,
    b: 0.10,
    a: 1.0,
};
const VIEWPORT_BG: Color = Color {
    r: 0.14,
    g: 0.20,
    b: 0.30,
    a: 1.0,
};
const VIEWPORT_BORDER: Color = Color {
    r: 0.88,
    g: 0.68,
    b: 0.22,
    a: 1.0,
};
const BACKING_CARD: Color = Color {
    r: 0.18,
    g: 0.25,
    b: 0.36,
    a: 1.0,
};

fn build_long_paragraph(lines: usize) -> String {
    let mut s = String::with_capacity(lines * 64);
    for i in 0..lines {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(&format!(
            "[Line-{i:04}: crisp retained GPU pose scroll glyph proof] "
        ));
    }
    s
}

#[test]
fn huge_mounted_paragraph_with_omitted_far_lines_never_claims_full_populated_range() {
    // Build a single mounted wrapped paragraph ~6,500+ pt tall inside a 200x120 scrollport with
    // `PopulatedRange::vertical(0.0, 7000.0)` AND a full-height 7000pt background box behind it so
    // the emitted rect union is non-empty across the full height while trailing glyph lines lie
    // outside the bounded capture window.
    struct HugeDoc {
        body: String,
    }
    fn view(s: &HugeDoc, _: &mut Cx<HugeDoc>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(1)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 7_000.0),
            0.0,
        ));
        el().w_full().h_full().fill(WINDOW_BG).child(
            col()
                .key("scroller")
                .absolute(20.0, 20.0)
                .size(200.0, 120.0)
                .fill(VIEWPORT_BG)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    el().key("backing-box").w_full().fill(BACKING_CARD).child(
                        text(s.body.clone())
                            .key("huge-para")
                            .font(TextStyle::new(14.0, 400.0))
                            .color(Color::WHITE)
                            .w_full()
                            .wrap(),
                    ),
                )
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new(
        HugeDoc {
            body: build_long_paragraph(360),
        },
        view,
        (280.0, 200.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);

    let content = rt
        .present_layer_content(RetainedLayerId(1))
        .expect("captured");
    let cov = content.painted_coverage;
    // The backing box spans the full multi-thousand-point height, so `painted_bounds.h > 4000`,
    // YET `painted_interval.max_y` MUST NOT claim 7000pt because far glyph lines were omitted!
    assert!(
        cov.painted_bounds.bottom() > 3_000.0,
        "full-height backing box makes painted_bounds extend deep ({:?})",
        cov.painted_bounds
    );
    let expected_cap = 120.0 + (120.0 * POSE_MAX_CAPTURE_OVERSCAN_VP).max(1_024.0);
    assert!(
        cov.painted_interval.max_y <= expected_cap + 1.0,
        "painted_interval.max_y ({}) must be bounded strictly to proven glyph coverage (<= {expected_cap}), never 7000",
        cov.painted_interval.max_y
    );
    // Glyphs well below the 200pt 1x window height (e.g. y = 400..900) WERE emitted inside the
    // bounded capture window so nearby PoseOnly scrolling has full glyph coverage!
    let deep_glyphs = content
        .instances
        .iter()
        .filter(|inst| inst.params[1] == KIND_GLYPH && inst.rect[1] > 350.0)
        .count();
    assert!(
        deep_glyphs > 20,
        "glyphs inside the bounded overscan window below window vp must be emitted (got {deep_glyphs})"
    );

    // Arm and verify: scrolling inside proven glyph coverage admits, while jumping into the
    // omitted tail (e.g. offset 2,500) rejects cleanly with `OutsidePaintedCoverage`!
    {
        let bridge = rt.core_mut().paint.present.as_deref_mut().unwrap();
        let frame = bridge.latest_frame().unwrap();
        let (armed, _) = bridge
            .plan_arm_single_layer(&frame, [280, 200], 1, 1)
            .expect("proven window covers initial [0, 120] viewport");
        let _ = bridge.commit_armed_pose(armed);
    }
    assert!(
        cov.covers_scroll_offset(Vec2::new(0.0, 300.0), Vec2::new(200.0, 120.0)),
        "offset 300 inside proven overscan must be covered"
    );
    assert!(
        !cov.covers_scroll_offset(Vec2::new(0.0, 2_500.0), Vec2::new(200.0, 120.0)),
        "offset 2500 where glyph lines were omitted must NOT be covered"
    );
    rt.wheel_event(WheelEvent::new(0.0, -2_500.0).at(80.0, 60.0).precise(true));
    assert_eq!(
        rt.present_pose_telemetry()
            .rejection_count(PoseRejectReason::OutsidePaintedCoverage),
        1
    );
}

#[test]
fn direct_leaf_band_omission_inside_small_populated_range_shrinks_proven_interval() {
    // Even if `PopulatedRange` is small (e.g. 0..600, wholly inside POSE_MAX_CAPTURE_OVERSCAN_VP),
    // verify `record_captured_text_coverage` independently detects when `TextLeaf.shown` omitted
    // trailing glyph lines of a mounted `TextLayout::Single` paragraph and narrows `proven_interval`
    // right at the first omitted line!
    struct SmallDoc {
        body: String,
    }
    fn view(s: &SmallDoc, _: &mut Cx<SmallDoc>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(2)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 600.0),
            0.0,
        ));
        el().w_full().h_full().fill(WINDOW_BG).child(
            col()
                .key("scroller")
                .absolute(10.0, 10.0)
                .size(200.0, 120.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    text(s.body.clone())
                        .key("para")
                        .font(TextStyle::new(14.0, 400.0))
                        .w_full()
                        .wrap(),
                )
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new(
        SmallDoc {
            body: build_long_paragraph(45),
        },
        view,
        (240.0, 180.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);

    // Normally all 600pt of lines were emitted, so full [0, 600] is proven.
    let full_cov = rt
        .present_layer_content(RetainedLayerId(2))
        .unwrap()
        .painted_coverage;
    assert!(
        (full_cov.painted_interval.max_y - 600.0).abs() < 1.0,
        "when all lines emit, full 0..600 interval is proven: {:?}",
        full_cov.painted_interval
    );

    // Now simulate a narrower `shown = [10.0, 150.0]` on the mounted paragraph node during an
    // active capture: `record_captured_text_coverage` must detect omitted bottom glyph lines and
    // narrow `proven_interval.max_y` strictly below 600!
    let para_idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("para"))
        .unwrap();
    let para_drawn = rt.core().paint.drawn[para_idx];
    assert!(
        para_drawn[3] > 450.0,
        "paragraph must span > 450pt (got {})",
        para_drawn[3]
    );
    let r = [
        para_drawn[0],
        para_drawn[1],
        para_drawn[0] + para_drawn[2],
        para_drawn[1] + para_drawn[3],
    ];
    {
        let root_node = rt.core().tree.nodes[0].id;
        let core = rt.core_mut();
        let bridge = core.ensure_present_bridge(false);
        bridge.open_capture = Some(crate::present::OpenRetainedCapture {
            node_index: 0,
            root_node,
            spec: RetainedLayerSpec::new(RetainedLayerId(2)).with_scroll(ScrollConfig::vertical(
                PopulatedRange::vertical(0.0, 600.0),
                0.0,
            )),
            layer_depth: 0,
            inst_start: 0,
            surface_start: 0,
            hit_start: 0,
            wheel_start: 0,
            help_start: 0,
            drop_start: 0,
            overlay_start: 0,
            shader_start: 0,
            mask_start: 0,
            material_start: 0,
            base_bounds: crate::present::PresentRect::new(10.0, 10.0, 200.0, 120.0),
            base_clip: crate::present::PresentRect::new(0.0, 0.0, 240.0, 180.0),
            outer_clip_px: [10.0, 10.0, 210.0, 130.0],
            cull_rect_px: rune_paint::NO_CLIP,
            dpi_scale: 1.0,
            baked_scroll_offset: Vec2::ZERO,
            proven_interval: PopulatedRange::vertical(0.0, 600.0),
            scroll_axes_mask: rune_present::POSE_AXIS_Y,
            culled_any: false,
            fixed_viewport_box: true,
            children_active: true,
            cycles_active: false,
            budget_exceeded: false,
            early_traits: crate::present::LayerTraits::SUPPORTED_2D,
            has_pose_blocking_descendants: false,
            early_fallback: None,
            duplicate_id: false,
            stationary: Default::default(),
            scroll_fade: None,
        });
        let synth_leaf = crate::runtime::paint::content::TextLeaf {
            i: para_idx,
            text_start: 0,
            s: 1.0,
            srgb: true,
            now: 0.0,
            r,
            o: 1.0,
            color: Color::WHITE,
            tk: 1.0,
            raster: 1.0,
            scale_motion: crate::runtime::paint::ScaleMotion::Still,
            gliding: false,
            resting_image: true,
            place_masks: false,
            direct: false,
            ins: [0.0; 4],
            x0: r[0],
            x1: r[2],
            y0: r[1],
            y1: r[3],
            origin: [r[0], r[1]],
            rest_origin: [r[0], r[1]],
            still_origin: None,
            glide: [0.0; 2],
            off: [0.0; 2],
            clip: rune_paint::NO_CLIP,
            fade: [0.0; 4],
            shown: [10.0, 150.0],
            shown_x: [10.0, 210.0],
            text_fades: false,
            loop_vis: true,
            input_caret: None,
            caret: None,
            selected_ink: None,
            rows: 0.0..180.0,
            inline_image_wake: None, ca_caret_eligible: false, caret_mark: 0,
        };
        core.record_captured_text_coverage(&synth_leaf);
        let cap = core
            .paint
            .present
            .as_deref_mut()
            .unwrap()
            .open_capture
            .take()
            .unwrap();
        assert!(
            cap.culled_any,
            "omitted trailing lines must mark culled_any"
        );
        assert!(
            cap.proven_interval.max_y > 120.0 && cap.proven_interval.max_y < 240.0,
            "proven_interval.max_y must shrink to the first omitted glyph line (~170..200pt), got {:?}",
            cap.proven_interval
        );
    }
}

#[test]
fn unshaped_waiting_paragraphs_in_text_input_shrink_coverage_until_shaped() {
    // Unfocused multi-line `text_input` with hundreds of paragraphs leaves off-screen `Lazy`
    // paragraphs unshaped (`!q.is_shaped()`) on frame 0 (`fill_visible_by_line` skips `input.is_some()`).
    // Verify `record_captured_text_coverage` shrinks `painted_interval` strictly before the first
    // unshaped waiting paragraph instead of claiming full `PopulatedRange`!
    struct DraftState {
        edit: TextEdit,
    }
    fn view(s: &DraftState, _: &mut Cx<DraftState>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(3)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 12_000.0),
            0.0,
        ));
        el().w_full().h_full().fill(WINDOW_BG).child(
            col()
                .key("scroller")
                .absolute(10.0, 10.0)
                .size(220.0, 120.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    text_input(&s.edit, TextStyle::new(13.0, 400.0))
                        .key("draft")
                        .w_full()
                        .wrap(),
                )
                .retained_layer(spec),
        )
    }

    let mut lines = String::new();
    for i in 0..800 {
        lines.push_str(&format!(
            "Paragraph {i:04} waiting for background lazy text shaping\n"
        ));
    }
    let mut rt = Runtime::new(
        DraftState {
            edit: TextEdit::new(lines),
        },
        view,
        (260.0, 180.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);

    let draft_idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("draft"))
        .unwrap();
    let had_waiting = matches!(
        rt.core().tree.nodes[draft_idx].text_layout(),
        Some(crate::text::TextLayout::Paragraphs(p)) if p.waiting()
    );
    let cov = rt
        .present_layer_content(RetainedLayerId(3))
        .unwrap()
        .painted_coverage;
    assert!(
        cov.painted_interval.max_y < 2_000.0,
        "waiting/off-window paragraphs must never claim 12,000pt coverage (got {:?}, waiting={had_waiting})",
        cov.painted_interval
    );
    if had_waiting {
        assert!(
            cov.culled_any,
            "unshaped waiting paragraphs must set culled_any"
        );
    }
}

#[test]
fn fixed_viewport_background_border_and_root_wheel_target_stay_in_fixed_prefix() {
    struct ScrollerDoc;
    fn view(_: &ScrollerDoc, _: &mut Cx<ScrollerDoc>) -> El {
        let rows = (0..24).map(|i| {
            el().key(format!("r{i}"))
                .size(180.0, 32.0)
                .child(text(format!("Item {i}")).color(Color::WHITE))
        });
        let spec = RetainedLayerSpec::new(RetainedLayerId(4)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 900.0),
            0.0,
        ));
        el().w_full().h_full().fill(WINDOW_BG).child(
            col()
                .key("scroller")
                .absolute(20.0, 40.0)
                .size(200.0, 160.0)
                .fill(VIEWPORT_BG)
                .border(2.0, VIEWPORT_BORDER)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .gap(4.0)
                .children(rows)
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new(ScrollerDoc, view, (320.0, 240.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    let _ = rt.frame(0.0);
    rt.invalidate();
    let _ = rt.frame(0.016);
    assert_eq!(rt.paint_keep_mismatches(), 0);

    let scroller_idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("scroller"))
        .unwrap();
    let scroller_id = rt.core().tree.nodes[scroller_idx].id;

    {
        let bridge = rt.core().paint.present.as_deref().unwrap();
        let content = &bridge.contents[0];
        assert!(
            content.painted_coverage.fixed_viewport_box,
            "stationary retained scrollport must keep fixed_viewport_box == true"
        );
        // Scroller's own 200x160 background/border rect MUST sit in `base_instances[..z_slot]`
        // (fixed prefix) and MUST NOT sit inside `content.instances`!
        let prefix = &bridge.base_instances[..content.z_slot];
        assert!(
            prefix.iter().any(|q| (q.rect[0] - 20.0).abs() < 1e-2
                && (q.rect[1] - 40.0).abs() < 1e-2
                && (q.rect[2] - 200.0).abs() < 1e-2
                && (q.rect[3] - 160.0).abs() < 1e-2),
            "viewport background/border must live in fixed non-posed prefix"
        );
        assert!(
            !content
                .instances
                .iter()
                .any(|q| (q.rect[0] - 20.0).abs() < 1e-2
                    && (q.rect[1] - 40.0).abs() < 1e-2
                    && (q.rect[2] - 200.0).abs() < 1e-2
                    && (q.rect[3] - 160.0).abs() < 1e-2),
            "viewport background/border must never enter moving retained content"
        );
        assert!(
            !content
                .wheel_targets
                .iter()
                .any(|&(id, _)| id == scroller_id),
            "scroller's own stationary root wheel target must remain in base wheel_hits"
        );
    }

    // Arm and scroll 400pt (> 2.5 viewport heights!) purely via PoseOnly!
    {
        let bridge = rt.core_mut().paint.present.as_deref_mut().unwrap();
        let frame = bridge.latest_frame().unwrap();
        let (armed, _) = bridge
            .plan_arm_single_layer(&frame, [320, 240], 1, 1)
            .unwrap();
        let _ = bridge.commit_armed_pose(armed);
    }
    rt.wheel_event(WheelEvent::new(0.0, -400.0).at(210.0, 180.0).precise(true));
    let mut dummy_ov = Vec::new();
    let plan = rt
        .core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .try_begin_pose_frame(
            0.016,
            crate::present::PresentRect::new(0.0, 0.0, 320.0, 240.0),
            1.0,
            [320, 240],
            1,
            1,
            &mut dummy_ov,
        )
        .expect("400pt scroll inside 900pt coverage admits");
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .note_pose_submit_succeeded(plan.encoded_frame_id);

    // At offset_y = 400 (> 160pt viewport height!), probing `(210, 185)` (unoccupied right margin
    // inside the 200x160 scrollport where no 180pt-wide child row sits) MUST STILL hit `scroller_id`
    // for wheel routing, and `drawn_edges(scroller_idx)` MUST remain fixed at `[20, 40, 220, 200]`!
    let (wheel_hit, _, _) = rt.core().test_probe_presented_hits(210.0, 185.0);
    assert_eq!(
        wheel_hit,
        Some(scroller_id),
        "root scrollport wheel target must stay stationary after scrolling > 1 viewport height"
    );
    assert_eq!(
        rt.core().drawn_edges(scroller_idx),
        [20.0, 40.0, 220.0, 200.0],
        "fixed scrollport drawn_edges must not shift by -scroll_offset"
    );
}

#[test]
fn descendant_virtual_list_strips_spacer_padding_and_blocks_pose_while_scroll_fade_falls_back() {
    // 1. Observer-free child `virtual_rows` list inside a retained scrollport:
    //    - `painted_interval` must strip virtual leading/trailing spacer padding (never claiming
    //      the 12,000pt estimated document length)
    //    - `has_pose_blocking_descendants` must block `PoseOnly` arming with `UnsupportedSubtree`
    //      until virtual-window admission is enabled.
    struct VirtDoc;
    fn virt_view(_: &VirtDoc, _: &mut Cx<VirtDoc>) -> El {
        let list = col()
            .key("vlist")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                400,
                30.0,
                |_: &VirtDoc, i| format!("vr-{i}").into(),
                |_: &VirtDoc, i| {
                    el().size(180.0, 30.0)
                        .fill(BACKING_CARD)
                        .child(text(format!("Row {i}")))
                },
            );
        let spec = RetainedLayerSpec::new(RetainedLayerId(8)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 12_000.0),
            0.0,
        ));
        el().w_full().h_full().fill(WINDOW_BG).child(
            col()
                .key("scroller")
                .absolute(10.0, 10.0)
                .size(200.0, 150.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list)
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new(VirtDoc, virt_view, (260.0, 200.0), Env::new(true, 1.0));
    let _ = rt.frame(0.0);
    // Scroll mid-document so BOTH leading (`before > 0`) and trailing (`after > 0`) virtual
    // spacer paddings exist simultaneously.
    rt.update(|_, tx| tx.scroll_to_y("scroller", 3_000.0));
    for _ in 0..32 {
        if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
            break;
        }
    }

    let content = rt.present_layer_content(RetainedLayerId(8)).unwrap();
    let cov = content.painted_coverage;
    assert!(
        !cov.has_pose_blocking_descendants && content.virtual_window.is_some(),
        "single settled vertical virtual_rows list must attach a VirtualWindowCertificate"
    );
    assert!(
        cov.painted_interval.min_y > 1_500.0 && cov.painted_interval.max_y < 4_500.0,
        "virtual leading/trailing spacer padding must be excluded from painted_interval: {:?}",
        cov.painted_interval
    );
    {
        let bridge = rt.core().paint.present.as_deref().unwrap();
        let frame = bridge.latest_frame().unwrap();
        let (armed, _) = bridge
            .plan_arm_single_layer(&frame, [260, 200], 1, 1)
            .expect("settled single vertical virtual_rows list must arm within its certificate");
        assert!(armed.virtual_window.is_some());
    }

    // 2. Vertical `.scroll_fade(...)` over a flat opaque backdrop certifies with `scroll_fade`;
    //    over a translucent backdrop it falls back with `FallbackReason::NonRectangularClip`.
    fn faded_view(alpha: &f32, _: &mut Cx<f32>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(9)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 600.0),
            0.0,
        ));
        let bg = Color { a: *alpha, ..WINDOW_BG };
        el().w_full().h_full().fill(bg).child(
            col()
                .key("faded")
                .absolute(10.0, 10.0)
                .size(200.0, 120.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .scroll_fade(ScrollFade::strength(24.0))
                .child(el().size(180.0, 500.0).fill(BACKING_CARD))
                .retained_layer(spec),
        )
    }

    let mut rt_fade = Runtime::new(1.0, faded_view, (260.0, 180.0), Env::new(true, 1.0));
    let _ = rt_fade.frame(0.0);
    assert!(
        rt_fade.present_layer_content(RetainedLayerId(9)).is_some_and(|c| c.scroll_fade.is_some()),
        "vertical scroll_fade over flat opaque backdrop must certify scrim spec"
    );
    let mut rt_trans = Runtime::new(0.5, faded_view, (260.0, 180.0), Env::new(true, 1.0));
    let _ = rt_trans.frame(0.0);
    assert!(rt_trans.present_layer_content(RetainedLayerId(9)).is_none());
    let fb = rt_trans.present_drain_feedback();
    assert!(fb.iter().any(|item| matches!(
        item,
        PresenterFeedback::LayerFallback(r)
            if r.layer == RetainedLayerId(9) && r.reason == FallbackReason::NonRectangularClip
    )));

    // 3. Scrollport root carrying `.cache()` falls back cleanly (`StickyOverlap`, matching
    //    `in_cache`) without draining child instances out from under `close_cached_layer`.
    fn cached_root_view(_: &(), _: &mut Cx<()>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(10)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 400.0),
            0.0,
        ));
        el().w_full().h_full().fill(WINDOW_BG).child(
            col()
                .key("cached-scroller")
                .absolute(10.0, 10.0)
                .size(200.0, 120.0)
                .fill(VIEWPORT_BG)
                .cache()
                .scroll(ScrollSpec::default())
                .child(el().size(180.0, 60.0).fill(BACKING_CARD))
                .retained_layer(spec),
        )
    }

    let mut rt_cache = Runtime::new((), cached_root_view, (260.0, 180.0), Env::new(true, 1.0));
    let _ = rt_cache.frame(0.0);
    assert!(
        rt_cache
            .present_layer_content(RetainedLayerId(10))
            .is_none()
    );
    assert!(
        !rt_cache.instances.is_empty(),
        "cached root fallback must keep rendered instances intact"
    );
    let fb_cache = rt_cache.present_drain_feedback();
    assert!(fb_cache.iter().any(|item| matches!(
        item,
        PresenterFeedback::LayerFallback(r)
            if r.layer == RetainedLayerId(10) && r.reason == FallbackReason::StickyOverlap
    )));
}

#[cfg(not(target_arch = "wasm32"))]
mod gpu_parity {
    use std::cell::Cell;
    use std::rc::Rc;

    use crate::GesturePhase;
    use crate::present::{
        PopulatedRange, PosePlan, RetainedLayerId, RetainedLayerSpec, ScrollConfig,
    };
    use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};

    use super::*;

    struct HtmlLikeState {
        views: Rc<Cell<u64>>,
        paragraph: String,
    }

    impl HtmlLikeState {
        fn new() -> Self {
            Self {
                views: Rc::new(Cell::new(0)),
                paragraph: build_long_paragraph(90),
            }
        }
    }

    fn html_like_view(s: &HtmlLikeState, _: &mut Cx<HtmlLikeState>) -> El {
        s.views.set(s.views.get() + 1);
        let spec = RetainedLayerSpec::new(RetainedLayerId(1)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 1_400.0),
            0.0,
        ));
        el().w_full().h_full().fill(WINDOW_BG).child(
            col()
                .key("html-scroller")
                .absolute(20.0, 24.0)
                .size(220.0, 150.0)
                .fill(VIEWPORT_BG)
                .border(2.0, VIEWPORT_BORDER)
                .padding(8.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    text(s.paragraph.clone())
                        .key("multi-screen-p")
                        .font(TextStyle::new(13.0, 400.0))
                        .color(Color::WHITE)
                        .w_full()
                        .wrap(),
                )
                .retained_layer(spec),
        )
    }

    fn plain_reference_view(s: &HtmlLikeState, _: &mut Cx<HtmlLikeState>) -> El {
        el().w_full().h_full().fill(WINDOW_BG).child(
            col()
                .key("html-scroller")
                .absolute(20.0, 24.0)
                .size(220.0, 150.0)
                .fill(VIEWPORT_BG)
                .border(2.0, VIEWPORT_BORDER)
                .padding(8.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    text(s.paragraph.clone())
                        .key("multi-screen-p")
                        .font(TextStyle::new(13.0, 400.0))
                        .color(Color::WHITE)
                        .w_full()
                        .wrap(),
                ),
        )
    }

    fn arm_gpu(
        gpu: &Gpu,
        renderer: &mut Renderer,
        target: &Offscreen,
        rt: &mut Runtime<HtmlLikeState>,
    ) -> PosePlan {
        let size = (target.width, target.height);
        let (atlas_epoch, binding_epoch) = renderer.pose_epochs();
        let (armed, plan, prefix, retained, suffix) = {
            let core = rt.core();
            let bridge = core.paint.present.as_deref().unwrap();
            let frame = bridge.latest_frame().unwrap();
            let (armed, plan) = bridge
                .plan_arm_single_layer(&frame, [size.0, size.1], atlas_epoch, binding_epoch)
                .unwrap();
            let z = bridge.contents[0].z_slot.min(bridge.base_instances.len());
            (
                armed,
                plan,
                bridge.base_instances[..z].to_vec(),
                bridge.contents[0].instances.to_vec(),
                bridge.base_instances[z..].to_vec(),
            )
        };
        let core = rt.core_mut();
        renderer.set_fade_stops(core.fade_stops());
        renderer.set_element_shaders(core.element_shaders());
        renderer.set_layer_masks(core.layer_masks()); renderer.set_layer_motion_blurs(core.layer_motion_blurs());
        renderer.set_layer_drop_shadows(core.layer_drop_shadows());
        assert!(renderer.arm_pose_ui(
            &gpu.device,
            &gpu.queue,
            &mut core.text.atlas,
            &prefix,
            &retained,
            &suffix,
            size,
            plan,
        ));
        let (a2, b2) = renderer.pose_epochs();
        let mut armed = armed;
        armed.atlas_epoch = a2;
        armed.binding_epoch = b2;
        let _ = core
            .paint
            .present
            .as_deref_mut()
            .unwrap()
            .commit_armed_pose(armed);
        let clear = core.clear_color();
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        assert!(renderer.draw_pose_only(
            &gpu.device,
            &gpu.queue,
            &mut enc,
            &target.view,
            clear,
            plan
        ));
        target.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        plan
    }

    fn render_plain_full_reference(gpu: &Gpu, scale: f32, offset_y: f32) -> Vec<u8> {
        let (vp_w, vp_h) = (280.0f32, 210.0f32);
        let (px_w, px_h) = ((vp_w * scale).round() as u32, (vp_h * scale).round() as u32);
        let mut ref_rt = Runtime::new(
            HtmlLikeState::new(),
            plain_reference_view,
            (vp_w, vp_h),
            Env::new(true, scale),
        );
        let _ = ref_rt.frame(0.0);
        if offset_y != 0.0 {
            ref_rt.wheel_event(
                WheelEvent::new(0.0, -offset_y).at(100.0, 90.0).phase(GesturePhase::Ended).precise(true),
            );
            for _ in 0..8 {
                if !ref_rt.frame(1.0 / 120.0) { break; }
            }
        }
        let mut ref_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let ref_target = Offscreen::new(&gpu.device, px_w, px_h);
        ref_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &ref_target, &mut ref_rt);
        ref_target.read(&gpu.device)
    }

    fn diff_rgba(a: &[u8], b: &[u8]) -> (usize, u8) {
        assert_eq!(a.len(), b.len());
        let mut count = 0usize;
        let mut worst = 0u8;
        for (pa, pb) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
            let d = (0..4).map(|c| pa[c].abs_diff(pb[c])).max().unwrap_or(0);
            if d > 0 {
                count += 1;
                worst = worst.max(d);
            }
        }
        (count, worst)
    }

    #[test]
    fn multi_screen_paragraph_and_fixed_viewport_bg_border_match_plain_full_paint_on_gpu() {
        let Some(gpu) = Gpu::test_headless() else {
            return;
        };
        for scale in [1.0f32, 1.5, 2.0] {
            let (vp_w, vp_h) = (280.0f32, 210.0f32);
            let (px_w, px_h) = ((vp_w * scale).round() as u32, (vp_h * scale).round() as u32);
            let mut rt = Runtime::new(
                HtmlLikeState::new(),
                html_like_view,
                (vp_w, vp_h),
                Env::new(true, scale),
            );
            let _ = rt.frame(0.0);

            let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
            let target = Offscreen::new(&gpu.device, px_w, px_h);
            let _ = arm_gpu(&gpu, &mut renderer, &target, &mut rt);
            let arm_px = target.read(&gpu.device);
            let ref0 = render_plain_full_reference(&gpu, scale, 0.0);
            assert_eq!(
                diff_rgba(&arm_px, &ref0),
                (0, 0),
                "scale={scale}: armed frame 0 must match plain non-retained full render"
            );

            let views0 = rt.state.views.get();
            let uploads0 = renderer.upload_staging_stats().writes;

            // Scroll deep past the 210pt window height (0 -> 140 -> 340 -> 560 -> 380) via 16 B
            // PoseOnly writes and compare against a NON-RETAINED plain Runtime rendered from
            // scratch at each offset! This proves BOTH:
            // 1. Newly exposed paragraph glyphs well below y=210pt were captured and render crisply
            // 2. The scrollport's own `.fill(VIEWPORT_BG)` and `.border(2.0, VIEWPORT_BORDER)`
            //    stayed stationary in the prefix with zero exposed blank strip!
            for (step, dy) in [-140.0f32, -200.0, -220.0, 180.0].into_iter().enumerate() {
                rt.wheel_event(
                    WheelEvent::new(0.0, dy)
                        .at(100.0, 90.0)
                        .phase(if step == 0 {
                            GesturePhase::Began
                        } else {
                            GesturePhase::Moved
                        })
                        .precise(true)
                        .notch(false),
                );
                assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
                let (a, b) = renderer.pose_epochs();
                let plan = rt
                    .core_mut()
                    .step_retained_pose_only([px_w, px_h], a, b)
                    .expect("deep paragraph scroll inside proven window must admit");
                let clear = rt.core().clear_color();
                let mut enc = gpu.device.create_command_encoder(&Default::default());
                assert!(renderer.draw_pose_only(
                    &gpu.device,
                    &gpu.queue,
                    &mut enc,
                    &target.view,
                    clear,
                    plan,
                ));
                target.copy(&mut enc);
                renderer.submit(&gpu.queue, enc);
                rt.core_mut()
                    .paint
                    .present
                    .as_deref_mut()
                    .unwrap()
                    .note_pose_submit_succeeded(plan.encoded_frame_id);

                let pose_px = target.read(&gpu.device);
                let live_y = rt
                    .present_latest_frame()
                    .and_then(|f| {
                        f.layer(RetainedLayerId(1))
                            .map(|l| l.snapped_scroll_offset.y)
                    })
                    .unwrap_or(0.0);
                let ref_px = render_plain_full_reference(&gpu, scale, live_y);
                let (diff_px, max_ch) = diff_rgba(&pose_px, &ref_px);
                assert_eq!(
                    diff_px, 0,
                    "scale={scale} step={step} offset_y={live_y}: PoseOnly pixels diverged from plain full render ({diff_px} px, max_ch={max_ch})"
                );
            }

            assert_eq!(
                rt.state.views.get(),
                views0,
                "0 view rebuilds during PoseOnly"
            );
            assert_eq!(
                renderer.upload_staging_stats().writes,
                uploads0,
                "0 child instance uploads during PoseOnly"
            );
        }
    }
}
