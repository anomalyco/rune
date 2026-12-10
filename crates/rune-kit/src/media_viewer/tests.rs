use rune::{Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el};

use super::*;
use crate::Kit;

fn find_a11y<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn find_el_rect<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("expected element with key `{key}`"))
        .rect
}

#[test]
fn aspect_locked_fit_letterbox_pillarbox_and_bars() {
    // 16:9 inside 800x600 (taller than 16:9) -> letterboxed (top & bottom bars).
    let container = MediaRect::from_size([800.0, 600.0]);
    let fitted = fit_aspect_rect(container, AspectRatio::HD_16_9);
    assert!((fitted.width - 800.0).abs() < 1e-3);
    assert!((fitted.height - 450.0).abs() < 1e-3);
    assert!((fitted.x - 0.0).abs() < 1e-3);
    assert!((fitted.y - 75.0).abs() < 1e-3);
    assert!((fitted.width / fitted.height - AspectRatio::HD_16_9.ratio()).abs() < 1e-4);

    let bars = letterbox_bars(container, fitted);
    assert_eq!(bars.len(), 2);
    assert!((bars[0].height - 75.0).abs() < 1e-3);
    assert!((bars[1].height - 75.0).abs() < 1e-3);

    // 4:3 inside 1200x600 (wider than 4:3) -> pillarboxed (left & right bars).
    let wide = MediaRect::from_size([1200.0, 600.0]);
    let fit_43 = fit_aspect_rect(wide, AspectRatio::ACADEMY_4_3);
    assert!((fit_43.height - 600.0).abs() < 1e-3);
    assert!((fit_43.width - 800.0).abs() < 1e-3);
    assert!((fit_43.x - 200.0).abs() < 1e-3);
    assert!((fit_43.y - 0.0).abs() < 1e-3);

    let pbars = letterbox_bars(wide, fit_43);
    assert_eq!(pbars.len(), 2);
    assert!((pbars[0].width - 200.0).abs() < 1e-3);
    assert!((pbars[1].width - 200.0).abs() < 1e-3);

    // Exact match -> zero bars.
    let exact = MediaRect::from_size([1920.0, 1080.0]);
    let fit_exact = fit_aspect_rect(exact, AspectRatio::HD_16_9);
    assert!(letterbox_bars(exact, fit_exact).is_empty());

    // Scope 2.39:1 and vertical 9:16 maintain exact aspect ratios.
    for aspect in [
        AspectRatio::SCOPE_2_39,
        AspectRatio::DCI_1_85,
        AspectRatio::SQUARE_1_1,
        AspectRatio::VERTICAL_9_16,
        AspectRatio::from_dimensions(3840, 2160),
    ] {
        let r = fit_aspect_rect(MediaRect::from_size([1000.0, 700.0]), aspect);
        assert!(
            ((r.width / r.height) - aspect.ratio()).abs() < 1e-3,
            "aspect mismatch for {aspect:?}: got {}",
            r.width / r.height
        );
    }
}

#[test]
fn screen_to_normalized_round_trip_and_4k_export_alignment() {
    let export_4k = [3840_u32, 2160_u32];
    let target_export_px = [1234.5_f32, 876.25_f32];
    let expected_norm = export_px_to_media(target_export_px, export_4k);

    let viewports: &[[f32; 2]] = &[
        [640.0, 480.0],   // letterboxed 4:3 window
        [1920.0, 600.0],  // ultra-wide pillarboxed window
        [500.0, 900.0],   // tall portrait letterboxed window
        [1280.0, 720.0],  // exact 16:9
        [1440.0, 900.0],  // 16:10
    ];
    let cameras: &[ViewerCamera] = &[
        ViewerCamera::FIT,
        ViewerCamera { zoom: 2.0, pan: [0.12, -0.08] },
        ViewerCamera { zoom: 4.5, pan: [-0.25, 0.2] },
        ViewerCamera { zoom: 12.0, pan: [0.4, -0.35] },
    ];

    for &vp in viewports {
        let stage = fit_aspect_rect(MediaRect::from_size(vp), AspectRatio::HD_16_9);
        for &raw_cam in cameras {
            let cam = clamp_camera(raw_cam, DEFAULT_MIN_ZOOM, DEFAULT_MAX_ZOOM);
            let screen = media_to_screen(expected_norm.xy(), stage, cam);
            let back_norm = screen_to_media(screen, stage, cam);

            assert!(
                (back_norm[0] - expected_norm.x).abs() < 1e-5
                    && (back_norm[1] - expected_norm.y).abs() < 1e-5,
                "round-trip drift at vp={vp:?} cam={cam:?}: got {back_norm:?}, expected {:?}",
                expected_norm.xy()
            );

            let exported = media_to_export_px(NormPoint::new(back_norm[0], back_norm[1]), export_4k);
            assert!(
                (exported[0] - target_export_px[0]).abs() < 0.05
                    && (exported[1] - target_export_px[1]).abs() < 0.05,
                "4K export alignment error at vp={vp:?} cam={cam:?}: got {exported:?}, expected {target_export_px:?}"
            );
        }
    }
}

#[test]
fn cursor_anchored_zoom_preserves_media_point_and_clamps_bounds() {
    let stage = fit_aspect_rect(MediaRect::from_size([1280.0, 800.0]), AspectRatio::HD_16_9);
    let mut cam = ViewerCamera::FIT;

    let steps: &[(f32, [f32; 2])] = &[
        (2.0, [stage.x + stage.width * 0.3, stage.y + stage.height * 0.4]),
        (3.5, [stage.x + stage.width * 0.65, stage.y + stage.height * 0.55]),
        (6.0, [stage.x + stage.width * 0.5, stage.y + stage.height * 0.25]),
        (2.5, [stage.x + stage.width * 0.4, stage.y + stage.height * 0.6]),
    ];

    for &(next_zoom, anchor) in steps {
        let before_norm = screen_to_media(anchor, stage, cam);
        let next = zoom_camera_at(cam, next_zoom, anchor, stage, 1.0, 16.0);
        let max_pan = max_camera_pan(next.zoom);
        let unclamped = next.pan[0].abs() < max_pan - 1e-4 && next.pan[1].abs() < max_pan - 1e-4;
        if unclamped {
            let after_screen = media_to_screen(before_norm, stage, next);
            assert!(
                (after_screen[0] - anchor[0]).abs() < 1e-2
                    && (after_screen[1] - anchor[1]).abs() < 1e-2,
                "anchor {anchor:?} drifted to {after_screen:?} at zoom={next_zoom}"
            );
        }
        cam = next;
    }

    // Fitting back to 1.0 resets pan cleanly to [0.0, 0.0].
    let fitted = zoom_camera_at(cam, 1.0, stage.center(), stage, 1.0, 16.0);
    assert_eq!(fitted, ViewerCamera::FIT);
}

#[test]
fn two_up_and_split_wipe_layouts_partition_and_clip_cleanly() {
    // Two-Up mode: symmetric aspect-locked stages with exact gap and synchronized zoom/pan.
    let cam = clamp_camera(ViewerCamera { zoom: 2.0, pan: [0.1, -0.1] }, 1.0, 16.0);
    let two_up = compute_viewer_layout(
        [1008.0, 600.0],
        AspectRatio::HD_16_9,
        ViewerMode::TwoUp,
        cam,
        0.5,
        WipeOrientation::Vertical,
        8.0,
    );
    let sec = two_up.secondary.expect("TwoUp must have secondary pane");
    assert!((two_up.primary.outer.width - 500.0).abs() < 1e-3);
    assert!((sec.outer.x - 508.0).abs() < 1e-3);
    assert!((sec.outer.width - 500.0).abs() < 1e-3);
    assert!((two_up.primary.stage.width - sec.stage.width).abs() < 1e-3);
    assert!((two_up.primary.stage.height - sec.stage.height).abs() < 1e-3);
    assert!(two_up.primary.stage.right() + 8.0 <= sec.stage.x + 1e-3);

    // Same normalized point maps identically in both panes' relative stage coordinates.
    let norm = [0.35_f32, 0.65_f32];
    let pa = media_to_screen(norm, two_up.primary.stage, cam);
    let pb = media_to_screen(norm, sec.stage, cam);
    assert!(((pa[0] - two_up.primary.stage.x) - (pb[0] - sec.stage.x)).abs() < 1e-3);
    assert!(((pa[1] - two_up.primary.stage.y) - (pb[1] - sec.stage.y)).abs() < 1e-3);

    // Split/Wipe mode: exact disjoint clip partition for both Vertical & Horizontal orientations.
    for orient in [WipeOrientation::Vertical, WipeOrientation::Horizontal] {
        for pos in [0.0_f32, 0.25, 0.5, 0.78, 1.0] {
            let wipe = compute_viewer_layout(
                [1000.0, 700.0],
                AspectRatio::HD_16_9,
                ViewerMode::SplitWipe,
                cam,
                pos,
                orient,
                8.0,
            );
            let b = wipe.secondary.expect("SplitWipe must have secondary pane");
            assert_eq!(wipe.primary.stage, b.stage);
            assert_eq!(wipe.primary.media, b.media);

            match orient {
                WipeOrientation::Vertical => {
                    assert!((wipe.primary.clip.right() - b.clip.x).abs() < 1e-3);
                    assert!(
                        ((wipe.primary.clip.width + b.clip.width) - wipe.primary.stage.width).abs()
                            < 1e-3
                    );
                    assert_eq!(wipe.primary.clip.height, wipe.primary.stage.height);
                    assert_eq!(b.clip.height, wipe.primary.stage.height);
                }
                WipeOrientation::Horizontal => {
                    assert!((wipe.primary.clip.bottom() - b.clip.y).abs() < 1e-3);
                    assert!(
                        ((wipe.primary.clip.height + b.clip.height) - wipe.primary.stage.height)
                            .abs()
                            < 1e-3
                    );
                    assert_eq!(wipe.primary.clip.width, wipe.primary.stage.width);
                    assert_eq!(b.clip.width, wipe.primary.stage.width);
                }
            }

            let handle = wipe.wipe_handle.expect("wipe handle present");
            assert!(hit_test_wipe_handle(handle, &wipe, DEFAULT_WIPE_HIT_SLOP));
            let recovered = screen_to_wipe_position(handle, wipe.primary.stage, orient);
            assert!((recovered - pos).abs() < 1e-3);
        }
    }
}

#[test]
fn frame_ghosting_visibility_hold_and_opacity_falloff() {
    let past_tint = Color { r: 1.0, g: 0.25, b: 0.25, a: 1.0 };
    let future_tint = Color { r: 0.25, g: 0.75, b: 1.0, a: 1.0 };
    let cfg = GhostConfig::symmetric(3)
        .with_opacity_range(0.6, 0.2)
        .with_tints(Some(past_tint), Some(future_tint));

    // Active frame (distance 0) -> full opacity, no tint.
    let active = evaluate_ghost_visibility(10, 0, 10, &cfg).expect("active visible");
    assert_eq!(active.kind, GhostKind::Active);
    assert!((active.opacity_scale - 1.0).abs() < 1e-6);
    assert_eq!(active.tint, None);

    // Past frames (-1, -2, -3) fall off linearly 0.6 -> 0.4 -> 0.2; -4 is hidden.
    let b1 = evaluate_ghost_visibility(10, 0, 11, &cfg).expect("-1 visible");
    let b2 = evaluate_ghost_visibility(10, 0, 12, &cfg).expect("-2 visible");
    let b3 = evaluate_ghost_visibility(10, 0, 13, &cfg).expect("-3 visible");
    assert_eq!(b1.kind, GhostKind::Before { distance: 1 });
    assert_eq!(b2.kind, GhostKind::Before { distance: 2 });
    assert_eq!(b3.kind, GhostKind::Before { distance: 3 });
    assert!((b1.opacity_scale - 0.6).abs() < 1e-5);
    assert!((b2.opacity_scale - 0.4).abs() < 1e-5);
    assert!((b3.opacity_scale - 0.2).abs() < 1e-5);
    assert_eq!(b1.tint, Some(past_tint));
    assert_eq!(evaluate_ghost_visibility(10, 0, 14, &cfg), None);

    // Future frames (+1, +2, +3) fall off linearly; +4 is hidden.
    let a1 = evaluate_ghost_visibility(10, 0, 9, &cfg).expect("+1 visible");
    let a3 = evaluate_ghost_visibility(10, 0, 7, &cfg).expect("+3 visible");
    assert_eq!(a1.kind, GhostKind::After { distance: 1 });
    assert_eq!(a3.kind, GhostKind::After { distance: 3 });
    assert!((a1.opacity_scale - 0.6).abs() < 1e-5);
    assert!((a3.opacity_scale - 0.2).abs() < 1e-5);
    assert_eq!(a1.tint, Some(future_tint));
    assert_eq!(evaluate_ghost_visibility(10, 0, 6, &cfg), None);

    // Hold frames keep annotation at full opacity across [10, 12], then ghost at 13, 14, 15.
    let held1 = evaluate_ghost_visibility(10, 2, 11, &cfg).expect("held age 1");
    let held2 = evaluate_ghost_visibility(10, 2, 12, &cfg).expect("held age 2");
    let after_hold = evaluate_ghost_visibility(10, 2, 13, &cfg).expect("ghost 1 past hold");
    assert_eq!(held1.kind, GhostKind::Held { age: 1 });
    assert_eq!(held2.kind, GhostKind::Held { age: 2 });
    assert!((held2.opacity_scale - 1.0).abs() < 1e-6);
    assert_eq!(after_hold.kind, GhostKind::Before { distance: 1 });
    assert!((after_hold.opacity_scale - 0.6).abs() < 1e-5);

    // Ghosting disabled hides past/future ghosts while keeping active + held annotations visible.
    let disabled = GhostConfig { enabled: false, ..cfg };
    assert!(evaluate_ghost_visibility(10, 2, 10, &disabled).is_some());
    assert!(evaluate_ghost_visibility(10, 2, 12, &disabled).is_some());
    assert_eq!(evaluate_ghost_visibility(10, 2, 13, &disabled), None);
    assert_eq!(evaluate_ghost_visibility(10, 0, 9, &disabled), None);

    // visible_annotations_for_frame orders distant ghosts underneath active strokes.
    let strokes = vec![
        AnnotationStroke::new(
            AnnotationId(1),
            10,
            AnnotationKind::Line { start: NormPoint::new(0.1, 0.1), end: NormPoint::new(0.9, 0.1) },
            Color::WHITE,
            0.005,
        ),
        AnnotationStroke::new(
            AnnotationId(2),
            8,
            AnnotationKind::Line { start: NormPoint::new(0.1, 0.5), end: NormPoint::new(0.9, 0.5) },
            Color::WHITE,
            0.005,
        ),
        AnnotationStroke::new(
            AnnotationId(3),
            11,
            AnnotationKind::Line { start: NormPoint::new(0.1, 0.8), end: NormPoint::new(0.9, 0.8) },
            Color::WHITE,
            0.005,
        ),
    ];
    let ordered = visible_annotations_for_frame(&strokes, 10, &cfg);
    assert_eq!(ordered.len(), 3);
    assert_eq!(ordered[0].0.id, AnnotationId(2)); // past ghost first
    assert_eq!(ordered[1].0.id, AnnotationId(3)); // future ghost second
    assert_eq!(ordered[2].0.id, AnnotationId(1)); // active stroke on top
}

#[test]
fn vector_eraser_splits_freehand_and_removes_shapes_with_undo_redo() {
    let mut state = MediaViewerState::new();
    state.set_playhead(5);
    let stroke_pts: Vec<NormPoint> = (0..=10)
        .map(|i| NormPoint::new(0.1 + 0.08 * (i as f32), 0.5))
        .collect();
    state.add_annotation(AnnotationStroke::new(
        AnnotationId(1),
        5,
        AnnotationKind::Freehand(stroke_pts),
        Color::WHITE,
        0.005,
    ));
    state.add_annotation(AnnotationStroke::new(
        AnnotationId(2),
        5,
        AnnotationKind::Rect { min: NormPoint::new(0.2, 0.2), max: NormPoint::new(0.4, 0.35) },
        Color::WHITE,
        0.005,
    ));
    // Stroke on another frame must never be touched by erasing frame 5.
    state.add_annotation(AnnotationStroke::new(
        AnnotationId(3),
        6,
        AnnotationKind::Line { start: NormPoint::new(0.0, 0.5), end: NormPoint::new(1.0, 0.5) },
        Color::WHITE,
        0.005,
    ));

    // Segment erase through the middle of the freehand horizontal line splits it into two runs.
    let mut anns = state.annotations().to_vec();
    let mut next_id = 10;
    let changed = erase_annotations_along_segment(
        &mut anns,
        5,
        MediaSlot::Shared,
        [0.5, 0.45],
        [0.5, 0.55],
        0.03,
        AspectRatio::HD_16_9,
        EraseMode::Segment,
        &mut next_id,
    );
    assert!(changed);
    // Original 3 strokes -> 2 split freehand segments + untouched rect + untouched frame-6 line = 4.
    let frame5_freehand_count = anns
        .iter()
        .filter(|a| a.frame == 5 && matches!(a.kind, AnnotationKind::Freehand(_)))
        .count();
    assert_eq!(frame5_freehand_count, 2, "erasing centre must split freehand stroke cleanly");
    assert!(anns.iter().any(|a| a.id == AnnotationId(2)), "untouched rect survives");
    assert!(anns.iter().any(|a| a.id == AnnotationId(3)), "other frame stroke survives");

    // WholeStroke erase touching the rect border removes the rect completely.
    let hit_rect = erase_annotations_along_segment(
        &mut anns,
        5,
        MediaSlot::Shared,
        [0.3, 0.19],
        [0.3, 0.21],
        0.02,
        AspectRatio::HD_16_9,
        EraseMode::WholeStroke,
        &mut next_id,
    );
    assert!(hit_rect);
    assert!(!anns.iter().any(|a| a.id == AnnotationId(2)));

    // State undo / redo stack sanity.
    assert!(state.can_undo());
    assert_eq!(state.annotations().len(), 3);
    assert!(state.undo());
    assert_eq!(state.annotations().len(), 2);
    assert!(state.can_redo());
    assert!(state.redo());
    assert_eq!(state.annotations().len(), 3);
}

#[test]
fn locked_playhead_and_secondary_frame_offset() {
    let mut state = MediaViewerState::new().with_mode(ViewerMode::TwoUp);
    state.set_playhead(100);
    assert_eq!(state.playhead(), 100);
    assert_eq!(state.secondary_frame(), 100);

    // Outgoing tail vs incoming head trim comparison (-12 frames offset on secondary).
    state.set_secondary_frame_offset(-12);
    assert_eq!(state.secondary_frame(), 88);
    state.step_playhead(5);
    assert_eq!(state.playhead(), 105);
    assert_eq!(state.secondary_frame(), 93);

    // Clamps safely at 0.
    state.set_playhead(4);
    assert_eq!(state.secondary_frame(), 0);
}

#[test]
fn headless_runtime_split_wipe_drag_and_escape_cancel() {
    struct App {
        viewer: MediaViewerState,
        wipe_events: Vec<f32>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().size(1000.0, 700.0).child(
            MediaViewer::new(|s: &mut App| &mut s.viewer, el().fill(Color { r: 0.2, g: 0.4, b: 0.8, a: 1.0 }))
                .secondary(el().fill(Color { r: 0.8, g: 0.3, b: 0.2, a: 1.0 }))
                .key("mv")
                .label("Shot A/B review")
                .on_wipe_change(|s: &mut App, pos, _| s.wipe_events.push(pos))
                .build(&s.viewer, [1000.0, 700.0], &k),
        )
    }

    let viewer = MediaViewerState::new()
        .with_aspect(AspectRatio::HD_16_9)
        .with_mode(ViewerMode::SplitWipe);
    let mut rt = Runtime::new(
        App { viewer, wipe_events: Vec::new() },
        view,
        (1000.0, 700.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Verify a11y metadata and disjoint initial 50/50 clip rects.
    let a11y = rt.accessibility_json();
    let node = find_a11y(&a11y, "mv").expect("viewer a11y node");
    assert_eq!(node["role"], "group");
    assert_eq!(node["name"], "Shot A/B review");

    let clip_a0 = find_el_rect(&rt, "mv:wipe-clip-a");
    let clip_b0 = find_el_rect(&rt, "mv:wipe-clip-b");
    assert!((clip_a0[2] - 500.0).abs() < 1.0);
    assert!((clip_b0[2] - 500.0).abs() < 1.0);
    assert!(((clip_a0[0] + clip_a0[2]) - clip_b0[0]).abs() < 1.0);

    // Drag wipe handle from centre (x=500, y=350) to x=750 (wipe_position = 0.75).
    let handle = rt.state.viewer.layout().wipe_handle.expect("wipe handle");
    rt.pointer_down(handle[0], handle[1]);
    rt.frame(0.016);
    rt.pointer_move(750.0, handle[1]);
    rt.frame(0.016);
    rt.pointer_up(750.0, handle[1]);
    rt.frame(0.016);

    assert!((rt.state.viewer.wipe_position() - 0.75).abs() < 0.01);
    assert!(!rt.state.wipe_events.is_empty());

    let clip_a1 = find_el_rect(&rt, "mv:wipe-clip-a");
    let clip_b1 = find_el_rect(&rt, "mv:wipe-clip-b");
    assert!((clip_a1[2] - 750.0).abs() < 1.5);
    assert!((clip_b1[2] - 250.0).abs() < 1.5);

    // Start dragging again and cancel with Escape -> restores 0.75.
    let handle2 = rt.state.viewer.layout().wipe_handle.expect("wipe handle 2");
    rt.pointer_down(handle2[0], handle2[1]);
    rt.frame(0.016);
    rt.pointer_move(200.0, handle2[1]);
    rt.frame(0.016);
    assert!((rt.state.viewer.wipe_position() - 0.20).abs() < 0.02);

    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.016);
    assert!(
        (rt.state.viewer.wipe_position() - 0.75).abs() < 0.01,
        "Escape must cancel wipe drag back to 0.75, got {}",
        rt.state.viewer.wipe_position()
    );
}

#[test]
fn headless_runtime_draw_erase_undo_and_keyboard_shortcuts() {
    struct App {
        viewer: MediaViewerState,
        playheads: Vec<i64>,
        modes: Vec<ViewerMode>,
        ann_changes: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().size(800.0, 600.0).child(
            MediaViewer::new(|s: &mut App| &mut s.viewer, el().fill(Color { r: 0.1, g: 0.1, b: 0.1, a: 1.0 }))
                .secondary(el().fill(Color { r: 0.2, g: 0.2, b: 0.2, a: 1.0 }))
                .ghost_frame(-1, 0.35, el().fill(Color { r: 0.9, g: 0.2, b: 0.2, a: 1.0 }))
                .key("mv")
                .on_playhead(|s: &mut App, f, _| s.playheads.push(f))
                .on_mode_change(|s: &mut App, m, _| s.modes.push(m))
                .on_annotation_change(|s: &mut App, _| s.ann_changes += 1)
                .build(&s.viewer, [800.0, 600.0], &k),
        )
    }

    // 800x600 window with 16:9 media -> stage is [0, 75, 800, 450].
    let mut viewer = MediaViewerState::new()
        .with_aspect(AspectRatio::HD_16_9)
        .with_tool(AnnotationTool::Pen)
        .with_ghost(GhostConfig::symmetric(2));
    viewer.set_zoom(2.0); // zoomed 2x around centre (visible normalized range [0.25, 0.75]).

    let mut rt = Runtime::new(
        App { viewer, playheads: Vec::new(), modes: Vec::new(), ann_changes: 0 },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Draw a horizontal pen stroke across the zoomed letterboxed stage centre (y = 300 -> v = 0.5).
    // At zoom 2.0 centred: x=200 maps to u=0.375; x=600 maps to u=0.625.
    rt.pointer_down(200.0, 300.0);
    rt.frame(0.016);
    rt.pointer_move(400.0, 300.0);
    rt.frame(0.016);
    rt.pointer_move(600.0, 300.0);
    rt.frame(0.016);
    rt.pointer_up(600.0, 300.0);
    rt.frame(0.016);

    assert_eq!(rt.state.ann_changes, 1);
    assert_eq!(rt.state.viewer.annotations().len(), 1);
    let AnnotationKind::Freehand(pts) = &rt.state.viewer.annotations()[0].kind else {
        panic!("expected freehand stroke");
    };
    let first = pts.first().expect("first point");
    let last = pts.last().expect("last point");
    assert!((first.x - 0.375).abs() < 1e-3 && (first.y - 0.5).abs() < 1e-3);
    assert!((last.x - 0.625).abs() < 1e-3 && (last.y - 0.5).abs() < 1e-3);

    // Verify exact 4K export pixel coordinates for the drawn endpoints.
    let export_first = media_to_export_px(*first, [3840, 2160]);
    let export_last = media_to_export_px(*last, [3840, 2160]);
    assert!((export_first[0] - 1440.0).abs() < 1.0 && (export_first[1] - 1080.0).abs() < 1.0);
    assert!((export_last[0] - 2400.0).abs() < 1.0 && (export_last[1] - 1080.0).abs() < 1.0);

    // Switch to Eraser (WholeStroke) and drag across the centre -> erases the stroke.
    rt.state.viewer.set_tool(AnnotationTool::Eraser);
    rt.state.viewer.set_erase_mode(EraseMode::WholeStroke);
    rt.frame(0.016);
    rt.pointer_down(400.0, 280.0);
    rt.frame(0.016);
    rt.pointer_move(400.0, 320.0);
    rt.frame(0.016);
    rt.pointer_up(400.0, 320.0);
    rt.frame(0.016);
    assert!(rt.state.viewer.annotations().is_empty());
    assert_eq!(rt.state.ann_changes, 2);

    // Undo via Cmd+Z restores the erased stroke; Redo via Cmd+Shift+Z removes it again.
    rt.key(KeyEvent { key: Key::Command('z'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(0.016);
    assert_eq!(rt.state.viewer.annotations().len(), 1);
    rt.key(KeyEvent {
        key: Key::Command('z'),
        mods: Mods { cmd: true, shift: true, ..Mods::default() },
    });
    rt.frame(0.016);
    assert!(rt.state.viewer.annotations().is_empty());

    // Keyboard shortcuts: Right/Shift+Right step frames, 2 switches to TwoUp, G toggles ghosting.
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(0.016);
    rt.key(KeyEvent { key: Key::Right, mods: Mods { shift: true, ..Mods::default() } });
    rt.frame(0.016);
    assert_eq!(rt.state.viewer.playhead(), 11);
    assert_eq!(rt.state.playheads, vec![1, 11]);

    rt.key(KeyEvent { key: Key::Text("2".into()), mods: Mods::default() });
    rt.frame(0.016);
    assert_eq!(rt.state.viewer.mode(), ViewerMode::TwoUp);
    assert_eq!(rt.state.modes, vec![ViewerMode::TwoUp]);
    // Both stages mounted in TwoUp.
    let _pa = find_el_rect(&rt, "mv:primary-stage");
    let _pb = find_el_rect(&rt, "mv:secondary-stage");

    assert!(rt.state.viewer.ghost_config().enabled);
    rt.key(KeyEvent { key: Key::Text("g".into()), mods: Mods::default() });
    rt.frame(0.016);
    assert!(!rt.state.viewer.ghost_config().enabled);
}