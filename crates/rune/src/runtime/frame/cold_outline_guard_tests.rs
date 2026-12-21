//! Source-attribute guard tests ensuring hot first-frame functions keep cold branches outlined
//! behind `#[inline(never)]` boundaries and never regress back to `#[inline(always)]` (#8077).

fn fn_header_window<'a>(src: &'a str, fn_needle: &str) -> &'a str {
    let pos = src
        .find(fn_needle)
        .unwrap_or_else(|| panic!("expected `{fn_needle}` in source"));
    let start = pos.saturating_sub(260);
    let boundary = (0..=4)
        .find_map(|d| src.is_char_boundary(start + d).then_some(start + d))
        .unwrap_or(pos);
    &src[boundary..pos]
}

fn assert_outlined_never(file_label: &str, src: &str, fn_needle: &str) {
    let hdr = fn_header_window(src, fn_needle);
    assert!(
        hdr.contains("#[inline(never)]"),
        "{file_label}: `{fn_needle}` must carry `#[inline(never)]` so it stays outlined out of hot frame/paint code",
    );
    assert!(
        !hdr.contains("#[inline(always)]"),
        "{file_label}: `{fn_needle}` must NOT carry `#[inline(always)]`",
    );
}

fn assert_not_inline_always(file_label: &str, src: &str, fn_needle: &str) {
    let hdr = fn_header_window(src, fn_needle);
    assert!(
        !hdr.contains("#[inline(always)]"),
        "{file_label}: `{fn_needle}` must NOT carry `#[inline(always)]`",
    );
}

#[test]
fn paint_build_and_stage_boundaries_stay_outlined() {
    let build = include_str!("../../../../rune-runtime-paint/src/runtime/paint/build.rs");
    let frame = include_str!("../../../../rune-runtime-paint/src/runtime/paint/build/finish/frame.rs");
    let finish = include_str!("../../../../rune-runtime-paint/src/runtime/paint/build/finish.rs");
    let finish_cold = include_str!("../../../../rune-runtime-paint/src/runtime/paint/build/finish/cold.rs");
    let build_cold = include_str!("../../../../rune-runtime-paint/src/runtime/paint/build/cold.rs");
    let layers_cold = include_str!("../../../../rune-runtime-paint/src/runtime/paint/build/layers/cold.rs");
    let prim_cold = include_str!("../../../../rune-runtime-paint/src/runtime/paint/build/primitives/cold.rs");
    let scroll_pose = include_str!("../../../../rune-runtime-paint/src/runtime/paint/build/scroll_pose.rs");
    let snapshot = include_str!("../../../../rune-runtime-paint/src/runtime/paint/build/snapshot.rs");
    let snap_node = include_str!("../../../../rune-runtime-paint/src/runtime/paint/build/snapshot/node.rs");
    let snap_headless = include_str!("../../../../rune-runtime-paint/src/runtime/paint/build/snapshot/headless_step.rs");
    let snap_text = include_str!("../../../../rune-runtime-paint/src/runtime/paint/build/snapshot/text.rs");
    let keep_copy = include_str!("../../../../rune-runtime-paint/src/runtime/paint/keep/copy.rs");
    let offscreen = include_str!("../../../../rune-runtime-paint/src/runtime/paint/keep/layout_shift/offscreen.rs");
    let growth_rows = include_str!("../../../../rune-runtime/src/runtime/motion/growth_rows.rs");
    let cache_layer = include_str!("../../../../rune-runtime-paint/src/runtime/paint/cache_layer.rs");
    let retained_fb = include_str!("../../../../rune-runtime-paint/src/runtime/paint/retained/fallback/fresh_paint.rs");
    let retained_latch = include_str!("../../../../rune-runtime-paint/src/runtime/paint/retained/latch.rs");
    let retained_cov = include_str!("../../../../rune-runtime-paint/src/runtime/paint/retained/coverage.rs");
    let shadow = include_str!("../../../../rune-runtime-paint/src/runtime/paint/shadow.rs");
    let slots = include_str!("../../../../rune-runtime-paint/src/runtime/paint/slots.rs");
    let rotate_box = include_str!("../../../../rune-runtime-paint/src/runtime/paint/shape/rotate_box.rs");
    let content_shape = include_str!("../../../../rune-runtime-paint/src/runtime/paint/content/shape.rs");
    let text_fill = include_str!("../../../../rune-runtime-paint/src/runtime/text_fill.rs");
    let hit_reg = include_str!("../../../../rune-runtime/src/runtime/input/hit/register.rs");

    assert!(
        build.contains("if row_h >= 0.0 && snaps"),
        "paint/build.rs must guard `growth_row_snapped_bottom_for` inline with `row_h >= 0.0`",
    );

    assert_outlined_never("finish/frame.rs", frame, "fn begin_paint_frame(");
    assert_outlined_never("finish/frame.rs", frame, "fn finish_paint_frame(");
    assert_not_inline_always("finish.rs", finish, "fn finish_node_paint(");
    assert_not_inline_always("snapshot.rs", snapshot, "fn paint_or_snapshot_node_box(");
    assert_not_inline_always("retained/latch.rs", retained_latch, "fn maybe_prepare_retained_fallback_paint(");

    for (label, src, fns) in [
        (
            "build/cold.rs",
            build_cold,
            &["fn rebase_screen_box(", "fn update_sticky_frame("][..],
        ),
        (
            "finish/cold.rs",
            finish_cold,
            &[
                "fn begin_sticky_paint_cold(",
                "fn apply_node_color_filters_cold(",
                "fn setup_node_inh_cold(",
                "fn store_slow_inh_cold(",
            ][..],
        ),
        (
            "layers/cold.rs",
            layers_cold,
            &[
                "fn prepare_dissolve_cold(",
                "fn check_node_cache_cold(",
                "fn open_cutout_layers_cold(",
                "fn open_linear_mask_layer_cold(",
                "fn open_motion_blur_layer_cold(",
                "fn open_isolating_layer_cold(",
            ][..],
        ),
        (
            "primitives/cold.rs",
            prim_cold,
            &[
                "fn paint_node_outer_shadows_cold(",
                "fn build_dashed_border_cold(",
                "fn paint_layered_fill_and_surface_cold(",
                "fn maybe_record_opacity_cycle_rect_cold(",
                "fn paint_focus_ring_or_outline_cold(",
                "fn resolve_moving_to_one_grid_cold(",
            ][..],
        ),
        (
            "scroll_pose.rs",
            scroll_pose,
            &[
                "fn apply_row_pose_active_cold(",
                "fn growth_row_snapped_bottom_for(",
                "fn resolve_scroll_pose_y_active(",
            ][..],
        ),
        (
            "snapshot/**",
            snapshot,
            &["fn snapshot_drag_preview(", "fn snapshot_tooltip("][..],
        ),
        ("snapshot/node.rs", snap_node, &["fn snapshot_node_box("][..]),
        (
            "snapshot/headless_step.rs",
            snap_headless,
            &["fn headless_step_node_box("][..],
        ),
        ("snapshot/text.rs", snap_text, &["fn snapshot_leaf_text("][..]),
        (
            "keep/copy.rs",
            keep_copy,
            &[
                "fn keep_replay_clean(",
                "fn try_keep_layout_shifted_cold(",
                "fn keep_copy(",
            ][..],
        ),
        (
            "keep/layout_shift/offscreen.rs",
            offscreen,
            &[
                "fn try_skip_offscreen_subtree_active(",
                "fn try_skip_deferred_cull_run(",
            ][..],
        ),
        ("motion/growth_rows.rs", growth_rows, &["fn place_growth_rows_cold("][..]),
        ("paint/cache_layer.rs", cache_layer, &["fn prepare_cache_layers_cold("][..]),
        (
            "retained/fallback/fresh_paint.rs",
            retained_fb,
            &["fn maybe_prepare_retained_fallback_paint_impl("][..],
        ),
        (
            "retained/coverage.rs",
            retained_cov,
            &["fn activate_retained_viewport_children_cold("][..],
        ),
        (
            "paint/shadow.rs",
            shadow,
            &["fn push_node_outer_shadows(", "fn push_node_inset_shadows("][..],
        ),
        (
            "paint/slots.rs",
            slots,
            &["fn push_effect(", "fn push_backdrop_effect(", "fn push_backdrop_blur("][..],
        ),
        ("paint/shape/rotate_box.rs", rotate_box, &["fn push_rotated_box("][..]),
        (
            "paint/content/shape.rs",
            content_shape,
            &[
                "fn begin_versioned_shape_frame_cold(",
                "fn finish_versioned_shape_frame_cold(",
                "fn paint_box_shape_and_pixels_cold(",
            ][..],
        ),
        ("text_fill.rs", text_fill, &["fn fill_visible_by_line_cold("][..]),
        ("input/hit/register.rs", hit_reg, &["fn register_node_hits_active("][..]),
    ] {
        for f in fns {
            assert_outlined_never(label, src, f);
        }
    }
}

#[test]
fn frame_step_and_step_motion_cold_boundaries_stay_outlined() {
    let frame_rs = include_str!("../../../../rune-runtime/src/runtime/frame.rs");
    let motion_rs = include_str!("../../../../rune-runtime/src/runtime/frame/motion.rs");
    let motion_cold = include_str!("../../../../rune-runtime/src/runtime/frame/motion/cold.rs");
    let step_cold = include_str!("../../../../rune-runtime/src/runtime/frame/step/cold.rs");
    let drain = include_str!("../../../../rune-runtime/src/runtime/frame/drain.rs");
    let mount = include_str!("../../../../rune-runtime/src/runtime/frame/mount.rs");
    let idle_paint = include_str!("../../../../rune-runtime/src/runtime/frame/idle_paint.rs");
    let host_bridge = include_str!("../../../../rune-runtime/src/runtime/frame/host_bridge.rs");
    let growth = include_str!("../../../../rune-runtime/src/runtime/motion/tracks/growth.rs");
    let loops = include_str!("../../../../rune-runtime/src/runtime/motion/tracks/loops.rs");
    let props = include_str!("../../../../rune-runtime/src/runtime/motion/props.rs");
    let completion = include_str!("../../../../rune-runtime/src/runtime/motion/completion.rs");
    let flights = include_str!("../../../../rune-runtime/src/runtime/motion/flights.rs");
    let tracks = include_str!("../../../../rune-runtime/src/runtime/motion/tracks.rs");
    let rewind = include_str!("../../../../rune-runtime/src/runtime/motion/rewind.rs");
    let latch = include_str!("../../../../rune-runtime/src/runtime/motion/live_latch/latch.rs");
    let exit_mask = include_str!("../../../../rune-runtime/src/runtime/paint/exit_mask.rs");
    let text_flights = include_str!("../../../../rune-runtime-paint/src/runtime/paint/text_flights.rs");
    let layout_reports = include_str!("../../../../rune-runtime/src/runtime/layout_read/reports.rs");
    let visible = include_str!("../../../../rune-runtime/src/runtime/visible.rs");
    let bottom_reports = include_str!("../../../../rune-runtime/src/runtime/scroll/bottom/reports.rs");
    let snap_settle = include_str!("../../../../rune-runtime/src/runtime/scroll/snap/settle.rs");
    let popup_fb = include_str!("../../../../rune-runtime/src/runtime/input/popup_fallback.rs");
    let highlight_reads = include_str!("../../../../rune-runtime/src/runtime/selection/highlight_reads.rs");
    let subtree_cap = include_str!("../../../../rune-runtime/src/runtime/subtree_capture.rs");

    for (label, src, fns) in [
        (
            "frame.rs",
            frame_rs,
            &[
                "fn poll_frame_staged(",
                "fn poll_playground_staged(",
                "fn poll_follow_ups_staged(",
                "fn flush_cancel_pointer_cold(",
                "fn settle_before_input(",
            ][..],
        ),
        ("frame/motion.rs", motion_rs, &["fn update_layer_paint_order("][..]),
        (
            "frame/motion/cold.rs",
            motion_cold,
            &[
                "fn follow_keeps_repaint_loop_cold(",
                "fn edge_scroll_repaint_cold(",
                "fn finish_motion_wakes_cold(",
                "fn recommit_after_scroll_reads_cold(",
                "fn scroll_reads_changed_after_tell_cold(",
            ][..],
        ),
        (
            "frame/step/cold.rs",
            step_cold,
            &[
                "fn fire_frame_input_timers_cold(",
                "fn release_pointer_for_popup_cold(",
                "fn deliver_end_of_frame_requests_cold(",
                "fn flush_pending_unprompted_scroll_read_cold(",
            ][..],
        ),
        ("frame/drain.rs", drain, &["fn run_action_queue_active("][..]),
        ("frame/mount.rs", mount, &["fn deliver_mounts_active("][..]),
        ("frame/idle_paint.rs", idle_paint, &["fn try_skip_idle_build_active("][..]),
        (
            "frame/host_bridge.rs",
            host_bridge,
            &["fn open_urls(", "fn apply_history_urls("][..],
        ),
        ("motion/tracks/growth.rs", growth, &["fn step_growth_cold("][..]),
        ("motion/tracks/loops.rs", loops, &["fn step_loops_into_scene_cold("][..]),
        (
            "motion/props.rs",
            props,
            &["fn land_group_fades_cold(", "fn land_shadow_fades_cold("][..],
        ),
        ("motion/completion.rs", completion, &["fn drain_motion_completions_cold("][..]),
        (
            "motion/flights.rs",
            flights,
            &["fn release_settled_gates_cold(", "fn step_placeholder_clearance_cold("][..],
        ),
        ("motion/tracks.rs", tracks, &["fn prune_landed_flights_cold("][..]),
        ("motion/rewind.rs", rewind, &["fn record_rewind_cold("][..]),
        ("motion/live_latch/latch.rs", latch, &["fn latch_live("][..]),
        ("paint/exit_mask.rs", exit_mask, &["fn begin_exit_mask_cold("][..]),
        ("paint/text_flights.rs", text_flights, &["fn draw_text_flights_cold("][..]),
        (
            "layout_read/reports.rs",
            layout_reports,
            &["fn report_rects(", "fn report_drawn_active("][..],
        ),
        ("visible.rs", visible, &["fn report_visible_active("][..]),
        (
            "scroll/bottom/reports.rs",
            bottom_reports,
            &["fn report_at_bottom_cold(", "fn report_near_top_cold("][..],
        ),
        (
            "scroll/snap/settle.rs",
            snap_settle,
            &["fn settle_scroll_snaps_cold(", "fn report_scroll_snap_cold("][..],
        ),
        (
            "input/popup_fallback.rs",
            popup_fb,
            &["fn deliver_popup_menu_fallback_after_paint_cold("][..],
        ),
        (
            "selection/highlight_reads.rs",
            highlight_reads,
            &["fn run_post_layout_highlight_reads("][..],
        ),
        (
            "subtree_capture.rs",
            subtree_cap,
            &["fn fulfill_headless_subtree_captures_cold("][..],
        ),
    ] {
        for f in fns {
            assert_outlined_never(label, src, f);
        }
    }
}