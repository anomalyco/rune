#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::el::{GrowthSpec, ScrollSpec};
use crate::{Color, Cx, El, Env, Runtime, WheelEvent, col, el, row, text};

fn whole(v: f32) -> bool {
    v.fract() == 0.0
}

fn fill_coord_by_alpha<S: 'static>(rt: &Runtime<S>, alpha: f32, axis: usize) -> f32 {
    rt.instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Rect) && (i.fill[3] - alpha).abs() < 0.02)
        .unwrap_or_else(|| panic!("missing KIND_RECT with alpha ~ {alpha}"))
        .rect[axis]
}

#[test]
fn wheel_glide_false_fractional_notch_lands_at_rest_with_zero_settling_frames() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..40).map(|i| {
                let alpha = if i == 6 { 0.85 } else { 0.35 };
                el().key(format!("r{i}"))
                    .size(180.0, 24.0)
                    .fill(Color::WHITE.alpha(alpha))
                    .child(text(format!("Row {i}")))
            }))
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.5));
    rt.set_system_reduced_motion(false);
    rt.set_wheel_glide(false);
    assert!(!rt.frame(0.0));
    rt.pointer_move(100.0, 100.0);
    assert!(!rt.frame(1.0 / 60.0));

    let scroll_idx = rt.tree.find_slot(|n| n.named("scroll")).unwrap();
    let scroll_id = rt.tree.node(scroll_idx).id;
    let y0 = fill_coord_by_alpha(&rt, 0.85, 1);

    // Fractional-pixel discrete wheel notch (400/3 pt @ 1.5x = 200 px, or 100/3 pt = 50 px;
    // use 125.0 / 3.0 pt @ 1.5x = 62.5 px — exact half-pixel landing).
    rt.wheel_event(WheelEvent::new(0.0, -(125.0 / 3.0)).at(100.0, 100.0).notch(true));
    assert!(
        !rt.frame(1.0 / 60.0),
        "set_wheel_glide(false) discrete notch must land immediately with 0 settling frames"
    );
    assert!(!rt.core().paint.pixel_snap.or_init().easing(), "pixel_snap must not enter RIGID_SETTLE");
    assert!(
        !rt.core().paint.pixel_snap.or_init().has_active_rigid(scroll_id),
        "scroll viewport must stay at RigidPhase::Rest"
    );
    let y1 = fill_coord_by_alpha(&rt, 0.85, 1);
    assert!(y1 < y0 - 20.0, "discrete notch must still scroll content: y0={y0} y1={y1}");
    assert!(whole(y1), "direct notch landing must be integer-pixel snapped: y1={y1}");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn wheel_glide_false_horizontal_fractional_notch_lands_at_rest_with_zero_settling_frames() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        row()
            .key("strip")
            .size(200.0, 80.0)
            .scroll_x()
            .children((0..20).map(|i| {
                let alpha = if i == 4 { 0.85 } else { 0.35 };
                el().key(format!("c{i}"))
                    .size(48.0, 60.0)
                    .fill(Color::WHITE.alpha(alpha))
            }))
    }

    let mut rt = Runtime::new((), view, (200.0, 80.0), Env::new(true, 1.5));
    rt.set_system_reduced_motion(false);
    rt.set_wheel_glide(false);
    assert!(!rt.frame(0.0));
    rt.pointer_move(100.0, 40.0);
    assert!(!rt.frame(1.0 / 60.0));

    let strip_idx = rt.tree.find_slot(|n| n.named("strip")).unwrap();
    let strip_id = rt.tree.node(strip_idx).id;
    let x0 = fill_coord_by_alpha(&rt, 0.85, 0);

    rt.wheel_event(WheelEvent::new(-(125.0 / 3.0), 0.0).at(100.0, 40.0).notch(true));
    assert!(
        !rt.frame(1.0 / 60.0),
        "horizontal set_wheel_glide(false) discrete notch must land with 0 settling frames"
    );
    assert!(!rt.core().paint.pixel_snap.or_init().easing());
    assert!(!rt.core().paint.pixel_snap.or_init().has_active_rigid(strip_id));
    let x1 = fill_coord_by_alpha(&rt, 0.85, 0);
    assert!(x1 < x0 - 20.0, "horizontal notch must scroll content: x0={x0} x1={x1}");
    assert!(whole(x1), "horizontal direct notch must snap to integer pixels: x1={x1}");
}

#[test]
fn wheel_glide_true_fractional_notch_still_glides_and_settles_smoothly() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..40).map(|i| {
                let alpha = if i == 6 { 0.85 } else { 0.35 };
                el().key(format!("r{i}"))
                    .size(180.0, 24.0)
                    .fill(Color::WHITE.alpha(alpha))
            }))
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.5));
    rt.set_system_reduced_motion(false);
    rt.set_font_smoothing(crate::FontSmoothing::Windfoil);
    rt.text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
    rt.set_wheel_glide(true);
    assert!(!rt.frame(0.0));
    rt.pointer_move(100.0, 100.0);
    assert!(!rt.frame(1.0 / 60.0));

    let y0 = fill_coord_by_alpha(&rt, 0.85, 1);
    rt.wheel_event(WheelEvent::new(0.0, -(125.0 / 3.0)).at(100.0, 100.0).notch(true));

    let mut active_frames = 0usize;
    let mut saw_fractional = false;
    for _ in 0..120 {
        let moving = rt.frame(1.0 / 120.0);
        let y = fill_coord_by_alpha(&rt, 0.85, 1);
        if !whole(y) {
            saw_fractional = true;
        }
        if moving {
            active_frames += 1;
        } else {
            break;
        }
    }
    assert!(active_frames >= 3, "set_wheel_glide(true) must animate across multiple frames (got {active_frames})");
    assert!(saw_fractional, "set_wheel_glide(true) must glide smoothly through fractional device pixels");
    assert!(!rt.frame(1.0 / 120.0), "glide must eventually settle to rest");
    let landed = fill_coord_by_alpha(&rt, 0.85, 1);
    assert!(landed < y0 - 20.0, "glided notch must advance content: y0={y0} landed={landed}");
    assert!(whole(landed), "glided notch must land integer-snapped: landed={landed}");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn snap_rigid_x_and_snap_rigid_y_only_snap_their_own_axis() {
    let mut g = super::Glides::default();
    let id = rune_motion::NodeId(701);

    // Move both axes onto fractional half-pixels so both enter Settling once motion stops.
    g.begin_frame(0.0, [800.0, 600.0]);
    let _ = g.rigid_glide(id, [0.0, 0.0], [false, false], [false, false], true);

    g.begin_frame(1.0 / 60.0, [800.0, 600.0]);
    let (_, gl_move) = g.rigid_glide(id, [10.5, 20.5], [true, true], [false, false], true);
    assert_eq!(gl_move, [true, true]);

    g.begin_frame(2.0 / 60.0, [800.0, 600.0]);
    let (_, gl_settle) = g.rigid_glide(id, [10.5, 20.5], [false, false], [false, false], true);
    assert_eq!(gl_settle, [true, true]);
    assert!(g.easing());

    // Snapping Y only (vertical discrete notch) leaves X settling untouched while Y lands at Rest.
    g.snap_rigid_y(id);
    g.begin_frame(2.0 / 60.0 + super::RIGID_SETTLE * 0.5, [800.0, 600.0]);
    let (c_mid, gl_mid) = g.rigid_glide(id, [10.5, 62.5], [false, false], [false, false], true);
    assert_eq!(gl_mid, [true, false], "snap_rigid_y must not cancel X settling");
    assert!(g.easing(), "X axis must keep easing after snap_rigid_y");
    assert!(g.has_active_rigid(id));
    let shift_x = super::rigid_shift_px([10.5, 62.5], c_mid, gl_mid)[0];
    assert!(
        !whole(shift_x) && shift_x > 10.5 && shift_x < 11.0,
        "X axis must smoothstep toward 11.0 px at mid-settle: {shift_x}"
    );

    // Symmetrically, snapping X only leaves Y settling untouched.
    let id2 = rune_motion::NodeId(702);
    g.begin_frame(1.0, [800.0, 600.0]);
    let _ = g.rigid_glide(id2, [0.0, 0.0], [false, false], [false, false], true);
    g.begin_frame(1.0 + 1.0 / 60.0, [800.0, 600.0]);
    let _ = g.rigid_glide(id2, [10.5, 20.5], [true, true], [false, false], true);
    g.begin_frame(1.0 + 2.0 / 60.0, [800.0, 600.0]);
    let _ = g.rigid_glide(id2, [10.5, 20.5], [false, false], [false, false], true);
    g.snap_rigid_x(id2);
    g.begin_frame(1.0 + 2.0 / 60.0 + super::RIGID_SETTLE * 0.5, [800.0, 600.0]);
    let (c_mid2, gl_mid2) = g.rigid_glide(id2, [62.5, 20.5], [false, false], [false, false], true);
    assert_eq!(gl_mid2, [false, true], "snap_rigid_x must not cancel Y settling");
    assert!(g.easing(), "Y axis must keep easing after snap_rigid_x");
    let shift_y = super::rigid_shift_px([62.5, 20.5], c_mid2, gl_mid2)[1];
    assert!(
        !whole(shift_y) && shift_y > 20.5 && shift_y < 21.0,
        "Y axis must smoothstep toward 21.0 px at mid-settle: {shift_y}"
    );

    // Full snap_rigid still snaps both axes to Rest.
    g.snap_rigid(id2);
    g.begin_frame(1.0 + 3.0 / 60.0, [800.0, 600.0]);
    let (_, gl_both) = g.rigid_glide(id2, [100.5, 100.5], [false, false], [false, false], true);
    assert_eq!(gl_both, [false, false]);
    assert!(!g.easing());
    assert!(!g.has_active_rigid(id2));
}

#[test]
fn scroll_xy_vertical_discrete_notch_does_not_interrupt_horizontal_glide() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let grid = col().key("grid").children((0..20).map(|r| {
            row().key(format!("r{r}")).children((0..20).map(move |c| {
                let alpha = if r == 4 && c == 2 { 0.85 } else { 0.35 };
                el().key(format!("c{c}"))
                    .size(48.0, 24.0)
                    .fill(Color::WHITE.alpha(alpha))
            }))
        }));
        col().key("board").size(200.0, 200.0).scroll_xy().child(grid)
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.5));
    rt.set_system_reduced_motion(false);
    rt.set_font_smoothing(crate::FontSmoothing::Windfoil);
    rt.text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
    rt.set_wheel_glide(false);
    assert!(!rt.frame(0.0));
    rt.pointer_move(100.0, 100.0);
    assert!(!rt.frame(1.0 / 60.0));

    let board_idx = rt.tree.find_slot(|n| n.named("board")).unwrap();
    let board_id = rt.tree.node(board_idx).id;
    let y0 = fill_coord_by_alpha(&rt, 0.85, 1);

    // Start an independent horizontal glide ending on an exact half-pixel (41 pt @ 1.5x = 61.5 px)
    // and advance until the X axis enters RIGID_SETTLE.
    rt.update(|_, tx| tx.scroll_to("board", 41.0, 0.0));
    let mut entered_settle = false;
    for _ in 0..240 {
        let moving = rt.frame(1.0 / 60.0);
        if rt.core().paint.pixel_snap.or_init().easing() {
            entered_settle = true;
            break;
        }
        if !moving {
            break;
        }
    }
    assert!(entered_settle, "horizontal glide landing at 61.5 px must enter RIGID_SETTLE");
    let x_before_notch = fill_coord_by_alpha(&rt, 0.85, 0);
    assert!(
        !whole(x_before_notch),
        "X axis must still be at a fractional device pixel before the vertical notch: {x_before_notch}"
    );

    // Deliver a discrete vertical wheel notch while X is still settling: Y snaps immediately,
    // while X must continue its RIGID_SETTLE ease uninterrupted.
    rt.wheel_event(WheelEvent::new(0.0, -(125.0 / 3.0)).at(100.0, 100.0).notch(true));
    assert!(
        rt.frame(1.0 / 60.0),
        "vertical discrete notch must not interrupt an active horizontal RIGID_SETTLE"
    );
    assert!(rt.core().paint.pixel_snap.or_init().easing(), "pixel_snap must stay easing for X");
    assert!(
        rt.core().paint.pixel_snap.or_init().has_active_rigid(board_id),
        "board must keep its active X rigid glide after a vertical discrete notch"
    );
    let x_after = fill_coord_by_alpha(&rt, 0.85, 0);
    let y_after = fill_coord_by_alpha(&rt, 0.85, 1);
    assert!(
        !whole(x_after),
        "X axis must stay sub-pixel gliding across the vertical notch: x_after={x_after}"
    );
    assert!(y_after < y0 - 20.0, "vertical discrete notch must scroll Y: y0={y0} y_after={y_after}");
    assert!(
        whole(y_after),
        "vertical discrete notch must snap Y immediately to integer pixels: y_after={y_after}"
    );

    // Let X finish settling smoothly onto the integer pixel grid.
    let mut settle_frames = 0usize;
    for _ in 0..30 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
        settle_frames += 1;
    }
    assert!(settle_frames >= 2, "X axis must ease across multiple settling frames (got {settle_frames})");
    assert!(!rt.frame(1.0 / 60.0), "X axis must settle to rest");
    assert!(!rt.core().paint.pixel_snap.or_init().easing());
    assert!(!rt.core().paint.pixel_snap.or_init().has_active_rigid(board_id));
    let x_landed = fill_coord_by_alpha(&rt, 0.85, 0);
    let y_landed = fill_coord_by_alpha(&rt, 0.85, 1);
    assert!(whole(x_landed), "X axis must land integer-snapped after settling: {x_landed}");
    assert_eq!(y_landed, y_after, "Y axis must remain at its snapped landing while X settles");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn interrupt_scroll_coast_with_trackpad_momentum_off_only_snaps_interrupted_axis() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let grid = col().key("grid").children((0..20).map(|r| {
            row().key(format!("r{r}")).children((0..20).map(move |c| {
                let alpha = if r == 4 && c == 2 { 0.85 } else { 0.35 };
                el().key(format!("c{c}"))
                    .size(48.0, 24.0)
                    .fill(Color::WHITE.alpha(alpha))
            }))
        }));
        col().key("board").size(200.0, 200.0).scroll_xy().child(grid)
    }

    // 1. Vertical discrete notch taking over a vertical touch coast while X is in RIGID_SETTLE
    //    must snap only Y (via `snap_rigid_y`), leaving X to finish settling smoothly.
    {
        let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.5));
        rt.set_system_reduced_motion(false);
        rt.set_font_smoothing(crate::FontSmoothing::Windfoil);
        rt.text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
        rt.set_wheel_glide(false);
        rt.set_trackpad_momentum(false);
        assert!(!rt.frame(0.0));
        rt.pointer_move(100.0, 100.0);
        assert!(!rt.frame(1.0 / 60.0));

        let board_id = rt.tree.iter_nodes().find(|n| n.named("board")).unwrap().id;

        // Glide X to a half-pixel landing (41 pt @ 1.5x = 61.5 px) and advance until X enters
        // RIGID_SETTLE.
        rt.update(|_, tx| tx.scroll_to("board", 41.0, 0.0));
        let mut entered_settle = false;
        for _ in 0..240 {
            let moving = rt.frame(1.0 / 60.0);
            if rt.core().paint.pixel_snap.or_init().easing() {
                entered_settle = true;
                break;
            }
            if !moving {
                break;
            }
        }
        assert!(entered_settle, "horizontal glide landing at 61.5 px must enter RIGID_SETTLE");

        // Start a vertical touch coast on the same viewport while X is settling.
        let vertical = rt.touch_scroll_start(100.0, 100.0);
        assert_eq!(vertical, Some(board_id));
        assert_eq!(rt.touch_scroll_pan(100.0, 100.0, false, vertical), (Some(board_id), false));
        rt.touch_scroll_move(board_id, -10.0);
        rt.touch_scroll_end(Some(board_id), -600.0);
        assert!(rt.frame(1.0 / 120.0), "vertical touch coast must animate");
        assert!(
            matches!(
                rt.core().pointer.touch_scroll(),
                Some(crate::runtime::scroll_touch::TouchScroll::Coasting { id, horizontal: false, .. })
                    if id == board_id
            ),
            "vertical touch coast must be active before notch takeover"
        );
        let x_before_notch = fill_coord_by_alpha(&rt, 0.85, 0);
        let y_before_notch = fill_coord_by_alpha(&rt, 0.85, 1);
        assert!(
            !whole(x_before_notch),
            "X axis must remain fractional before vertical notch takeover: {x_before_notch}"
        );

        // Deliver a discrete vertical wheel notch with trackpad_momentum off:
        // `interrupt_scroll_coast(Some((board_id, false)))` takes over the vertical coast and must
        // snap only Y, leaving X's RIGID_SETTLE ease uninterrupted.
        rt.wheel_event(WheelEvent::new(0.0, -(125.0 / 3.0)).at(100.0, 100.0).notch(true));
        assert!(
            rt.core().pointer.touch_scroll().is_none(),
            "vertical notch must interrupt the same-axis vertical touch coast"
        );
        assert!(
            rt.frame(1.0 / 120.0),
            "vertical notch takeover must not snap orthogonal X RIGID_SETTLE"
        );
        assert!(rt.core().paint.pixel_snap.or_init().easing(), "pixel_snap must stay easing for X");
        assert!(rt.core().paint.pixel_snap.or_init().has_active_rigid(board_id));
        let x_after = fill_coord_by_alpha(&rt, 0.85, 0);
        let y_after = fill_coord_by_alpha(&rt, 0.85, 1);
        assert!(
            !whole(x_after),
            "X axis must stay sub-pixel gliding across vertical notch takeover: x_after={x_after}"
        );
        assert!(
            y_after < y_before_notch - 20.0,
            "vertical notch must advance Y: before={y_before_notch} after={y_after}"
        );
        assert!(
            whole(y_after),
            "vertical notch takeover must snap Y immediately to integer pixels: y_after={y_after}"
        );

        let mut settle_frames = 0usize;
        for _ in 0..60 {
            if !rt.frame(1.0 / 120.0) {
                break;
            }
            settle_frames += 1;
        }
        assert!(settle_frames >= 2, "X axis must ease across multiple frames (got {settle_frames})");
        assert!(!rt.frame(1.0 / 120.0));
        assert!(!rt.core().paint.pixel_snap.or_init().easing());
        assert!(!rt.core().paint.pixel_snap.or_init().has_active_rigid(board_id));
        let x_landed = fill_coord_by_alpha(&rt, 0.85, 0);
        let y_landed = fill_coord_by_alpha(&rt, 0.85, 1);
        assert!(whole(x_landed), "X axis must land integer-snapped after settling: {x_landed}");
        assert_eq!(y_landed, y_after, "Y axis must stay at its snapped landing while X settles");
        assert_eq!(rt.paint_keep_mismatches(), 0);
    }

    // 2. Symmetrically, a horizontal discrete notch taking over a horizontal touch coast while Y
    //    is in RIGID_SETTLE must snap only X (via `snap_rigid_x`), leaving Y settling smoothly.
    {
        let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.5));
        rt.set_system_reduced_motion(false);
        rt.set_font_smoothing(crate::FontSmoothing::Windfoil);
        rt.text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
        rt.set_wheel_glide(false);
        rt.set_trackpad_momentum(false);
        assert!(!rt.frame(0.0));
        rt.pointer_move(100.0, 100.0);
        assert!(!rt.frame(1.0 / 60.0));

        let board_id = rt.tree.iter_nodes().find(|n| n.named("board")).unwrap().id;

        // Glide Y to a half-pixel landing (41 pt @ 1.5x = 61.5 px) and advance until Y enters
        // RIGID_SETTLE.
        rt.update(|_, tx| tx.scroll_to("board", 0.0, 41.0));
        let mut entered_settle = false;
        for _ in 0..240 {
            let moving = rt.frame(1.0 / 60.0);
            if rt.core().paint.pixel_snap.or_init().easing() {
                entered_settle = true;
                break;
            }
            if !moving {
                break;
            }
        }
        assert!(entered_settle, "vertical glide landing at 61.5 px must enter RIGID_SETTLE");

        // Start a horizontal touch coast on the same viewport while Y is settling.
        let vertical = rt.touch_scroll_start(100.0, 100.0);
        assert_eq!(vertical, Some(board_id));
        assert_eq!(rt.touch_scroll_pan(100.0, 100.0, true, vertical), (Some(board_id), true));
        rt.touch_scroll_move(board_id, -10.0);
        rt.touch_scroll_end(Some(board_id), -600.0);
        assert!(rt.frame(1.0 / 120.0), "horizontal touch coast must animate");
        assert!(
            matches!(
                rt.core().pointer.touch_scroll(),
                Some(crate::runtime::scroll_touch::TouchScroll::Coasting { id, horizontal: true, .. })
                    if id == board_id
            ),
            "horizontal touch coast must be active before notch takeover"
        );
        let x_before_notch = fill_coord_by_alpha(&rt, 0.85, 0);
        let y_before_notch = fill_coord_by_alpha(&rt, 0.85, 1);
        assert!(
            !whole(y_before_notch),
            "Y axis must remain fractional before horizontal notch takeover: {y_before_notch}"
        );

        // Deliver a discrete horizontal wheel notch with trackpad_momentum off:
        // `interrupt_scroll_coast(Some((board_id, true)))` takes over the horizontal coast and
        // must snap only X, leaving Y's RIGID_SETTLE ease uninterrupted.
        rt.wheel_event(WheelEvent::new(-(125.0 / 3.0), 0.0).at(100.0, 100.0).notch(true));
        assert!(
            rt.core().pointer.touch_scroll().is_none(),
            "horizontal notch must interrupt the same-axis horizontal touch coast"
        );
        assert!(
            rt.frame(1.0 / 120.0),
            "horizontal notch takeover must not snap orthogonal Y RIGID_SETTLE"
        );
        assert!(rt.core().paint.pixel_snap.or_init().easing(), "pixel_snap must stay easing for Y");
        assert!(rt.core().paint.pixel_snap.or_init().has_active_rigid(board_id));
        let x_after = fill_coord_by_alpha(&rt, 0.85, 0);
        let y_after = fill_coord_by_alpha(&rt, 0.85, 1);
        assert!(
            !whole(y_after),
            "Y axis must stay sub-pixel gliding across horizontal notch takeover: y_after={y_after}"
        );
        assert!(
            x_after < x_before_notch - 20.0,
            "horizontal notch must advance X: before={x_before_notch} after={x_after}"
        );
        assert!(
            whole(x_after),
            "horizontal notch takeover must snap X immediately to integer pixels: x_after={x_after}"
        );

        let mut settle_frames = 0usize;
        for _ in 0..60 {
            if !rt.frame(1.0 / 120.0) {
                break;
            }
            settle_frames += 1;
        }
        assert!(settle_frames >= 2, "Y axis must ease across multiple frames (got {settle_frames})");
        assert!(!rt.frame(1.0 / 120.0));
        assert!(!rt.core().paint.pixel_snap.or_init().easing());
        assert!(!rt.core().paint.pixel_snap.or_init().has_active_rigid(board_id));
        let x_landed = fill_coord_by_alpha(&rt, 0.85, 0);
        let y_landed = fill_coord_by_alpha(&rt, 0.85, 1);
        assert!(whole(y_landed), "Y axis must land integer-snapped after settling: {y_landed}");
        assert_eq!(x_landed, x_after, "X axis must stay at its snapped landing while Y settles");
        assert_eq!(rt.paint_keep_mismatches(), 0);
    }
}

#[test]
fn wheel_glide_false_growth_virtual_rows_keeps_hot_with_zero_phantom_rigid_glide() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(300.0, 300.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("vlist")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        200,
                        24.0,
                        |_: &(), i| format!("vr-{i}").into(),
                        |_: &(), i| {
                            row()
                                .key(format!("vr-{i}"))
                                .size(280.0, 24.0)
                                .fill(Color::WHITE.alpha(if i % 2 == 0 { 0.35 } else { 0.45 }))
                                .child(el().key(format!("dot-{i}")).size(8.0, 8.0).fill(Color::WHITE))
                                .child(text(format!("Row {i}")))
                        },
                    ),
            )
    }

    for copies_mode in [false, true] {
        let mut rt = Runtime::new((), view, (300.0, 300.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(false);
        rt.set_wheel_glide(false);
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(copies_mode);
        rt.frame(0.0);
        rt.pointer_move(150.0, 150.0);
        for _ in 0..24 {
            if !rt.frame(1.0 / 60.0) {
                break;
            }
        }

        let scroll_id = rt.tree.iter_nodes().find(|n| n.named("scroll")).unwrap().id;
        let list_id = rt.tree.iter_nodes().find(|n| n.named("vlist")).unwrap().id;

        // Frame 0..1: fractional `-400.0 / 3.0` pt notches (-133.333... px at 1x) must land
        // immediately at `RigidPhase::Rest` on both the scroll viewport and its `.growth()` child.
        for step in 0..2 {
            rt.wheel_event(WheelEvent::new(0.0, -(400.0 / 3.0)).at(150.0, 150.0).notch(true));
            let _ = rt.frame(1.0 / 60.0);
            assert!(!rt.core().paint.pixel_snap.or_init().easing(), "copies={copies_mode} step={step}: pixel_snap must stay idle");
            assert!(!rt.core().paint.pixel_snap.or_init().has_active_rigid(scroll_id), "copies={copies_mode} step={step}: scroll viewport must stay at Rest");
            assert!(!rt.core().paint.pixel_snap.or_init().has_active_rigid(list_id), "copies={copies_mode} step={step}: idle .growth() child must stay at Rest");
            assert_eq!(rt.paint_keep_mismatches(), 0);
        }
        // Drain deferred unpinned overscan fill from the two large notches before measuring
        // non-entering PaintKeep reuse on small subsequent steps 2..10.
        for _ in 0..24 {
            let moving = rt.frame(1.0 / 60.0);
            assert!(!rt.core().paint.pixel_snap.or_init().easing());
            assert!(!rt.core().paint.pixel_snap.or_init().has_active_rigid(scroll_id));
            assert!(!rt.core().paint.pixel_snap.or_init().has_active_rigid(list_id));
            assert_eq!(rt.paint_keep_mismatches(), 0);
            if !moving {
                break;
            }
        }

        // Frames 2..9: non-entering fractional notches must keep PaintKeep hot across the
        // scrolled `.growth()` + `virtual_rows` subtree (zero phantom settle, zero inh_base churn).
        let mut non_entering = 0usize;
        for step in 2..10 {
            let prev_gen = rt.core().tree.nodes_gen();
            let notch = if step == 2 { -(10.0 / 3.0) } else { -(11.0 / 3.0) };
            rt.wheel_event(WheelEvent::new(0.0, notch).at(150.0, 150.0).notch(true));
            let moving = rt.frame(1.0 / 60.0);
            assert!(!rt.core().paint.pixel_snap.or_init().easing(), "copies={copies_mode} step={step}: pixel_snap must stay idle");
            assert!(!rt.core().paint.pixel_snap.or_init().has_active_rigid(scroll_id));
            assert!(!rt.core().paint.pixel_snap.or_init().has_active_rigid(list_id));
            assert_eq!(rt.paint_keep_mismatches(), 0);

            let total_nodes = rt.core().tree.live_len();
            if rt.core().tree.nodes_gen() == prev_gen {
                assert!(
                    !moving,
                    "copies={copies_mode} step={step}: non-entering fractional notch must land with 0 settling frames"
                );
                non_entering += 1;
                let kept = rt.paint_keep_last_kept();
                assert!(
                    kept * 100 >= total_nodes * 75,
                    "copies={copies_mode} step={step}: PaintKeep must stay hot on non-entering frame (kept {kept} / {total_nodes})"
                );
            }
        }
        assert!(
            non_entering >= 6,
            "copies={copies_mode}: expected at least 6 non-entering frames in 2..10, got {non_entering}"
        );
    }
}

#[test]
fn growth_track_motion_still_settles_smoothly_while_idle_growth_ignores_ancestor_jumps() {
    // 1. Direct `Glides::rigid_glide` contract for `.growth()` stacks:
    //    `reflow_only = [true, !stack_moving]`, `wake_direct = stack_moving`.
    {
        let mut g = super::Glides::default();
        let scroll_id = rune_motion::NodeId(801);
        let growth_id = rune_motion::NodeId(802);

        g.begin_frame(0.0, [800.0, 600.0]);
        let _ = g.rigid_glide(scroll_id, [0.0, 0.0], [false, false], [false, false], true);
        let _ = g.rigid_glide(growth_id, [0.0, 0.0], [false, false], [true, true], false);

        // Ancestor snapped wheel jump (and horizontal notch on X) while growth stack is idle:
        // stays at Rest on both axes with zero easing, and survives a same-frame `reset_pass()`.
        g.snap_rigid_y(scroll_id);
        g.begin_frame(1.0 / 60.0, [800.0, 600.0]);
        let (_, gl_s) = g.rigid_glide(scroll_id, [0.0, -133.34375], [false, false], [false, false], true);
        assert_eq!(gl_s, [false, false]);
        assert!(g.any_snapped_y_this_frame() && g.snapped_y_this_frame(scroll_id));
        g.reset_pass();
        assert!(g.any_snapped_y_this_frame() && g.snapped_y_this_frame(scroll_id));
        let (_, gl_g) = g.rigid_glide(growth_id, [-42.34375, -133.34375], [false, false], [true, true], false);
        assert_eq!(gl_g, [false, false]);
        assert!(!g.easing(), "idle growth stack must not wake easing on ancestor scroll jump");
        assert!(!g.has_active_rigid(growth_id));

        // Genuine `GrowTrack` animation (`stack_moving = true`) moves to a half-pixel and settles
        // smoothly once `stack_moving` returns to `false`.
        g.begin_frame(2.0 / 60.0, [800.0, 600.0]);
        assert!(!g.any_snapped_y_this_frame());
        let (_, gl_move) = g.rigid_glide(growth_id, [-42.34375, -150.5], [false, true], [true, false], true);
        assert_eq!(gl_move, [false, true]);
        assert!(g.has_active_rigid(growth_id));

        g.begin_frame(3.0 / 60.0, [800.0, 600.0]);
        let (_, gl_settle0) = g.rigid_glide(growth_id, [-42.34375, -150.5], [false, false], [true, true], false);
        assert_eq!(gl_settle0, [false, true], "finished GrowTrack must enter RIGID_SETTLE");
        assert!(g.easing());

        g.begin_frame(3.0 / 60.0 + super::RIGID_SETTLE * 0.5, [800.0, 600.0]);
        let (c_mid, gl_mid) = g.rigid_glide(growth_id, [-42.34375, -150.5], [false, false], [true, true], false);
        assert_eq!(gl_mid, [false, true]);
        let shift_mid = super::rigid_shift_px([-42.34375, -150.5], c_mid, gl_mid)[1];
        assert!(!whole(shift_mid), "GrowTrack settle must ease through fractional pixels: {shift_mid}");

        // If an ancestor scroll snaps Y while the growth stack is settling, snapping the growth
        // stack lands it immediately at Rest with zero remaining settle frames.
        g.snap_rigid_y(growth_id);
        g.begin_frame(3.0 / 60.0 + super::RIGID_SETTLE * 0.6, [800.0, 600.0]);
        let (_, gl_snapped) = g.rigid_glide(growth_id, [-42.34375, -283.84375], [false, false], [true, true], false);
        assert_eq!(gl_snapped, [false, false]);
        assert!(!g.easing());
        assert!(!g.has_active_rigid(growth_id));
    }

    // 2. End-to-end `Runtime` check: genuine `GrowTrack` climb inside a `stick_bottom: true`
    //    scrollport still glides through fractional pixels and lands integer-snapped.
    struct State {
        grow_h: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut stack = col().key("stack").w_full().growth(GrowthSpec::default());
        for i in 0..12 {
            let row_el = if i == 7 {
                el().key("above").w_full().h(24.0).fill(Color::WHITE.alpha(0.85))
            } else if i == 8 {
                el().key("growing").w_full().h(s.grow_h).fill(Color::WHITE.alpha(0.35))
            } else {
                el().key(format!("pad-{i}")).w_full().h(24.0)
            };
            stack = stack.child(row_el);
        }
        col()
            .key("scroll")
            .size(240.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(stack)
    }

    let mut rt = Runtime::new(State { grow_h: 24.0 }, view, (240.0, 200.0), Env::new(true, 1.5));
    rt.set_font_smoothing(crate::FontSmoothing::Windfoil);
    rt.text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
    rt.set_system_reduced_motion(false);
    rt.set_wheel_glide(false);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    let y0 = fill_coord_by_alpha(&rt, 0.85, 1);
    assert!(whole(y0));

    // +41.0 pt @ 1.5x = +61.5 px (half-pixel target requiring smooth RIGID_SETTLE landing).
    rt.update(|s, _| s.grow_h = 65.0);
    let mut saw_fractional = false;
    let mut active_frames = 0usize;
    for _ in 0..180 {
        let moving = rt.frame(1.0 / 120.0);
        let y = fill_coord_by_alpha(&rt, 0.85, 1);
        if !whole(y) {
            saw_fractional = true;
        }
        if moving {
            active_frames += 1;
        } else {
            break;
        }
    }
    assert!(active_frames >= 5, "genuine GrowTrack climb must animate smoothly (got {active_frames})");
    assert!(saw_fractional, "genuine GrowTrack climb must glide through fractional device pixels");
    assert!(!rt.frame(1.0 / 120.0), "GrowTrack climb must settle cleanly to rest");
    let landed = fill_coord_by_alpha(&rt, 0.85, 1);
    assert!(landed < y0 - 40.0, "GrowTrack climb must move row above up: y0={y0} landed={landed}");
    assert!(whole(landed), "GrowTrack climb must land integer-snapped: landed={landed}");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn parent_eq_bits_distinguishes_signed_zero_and_rejects_nan() {
    let base = super::Parent {
        rest: super::Rest { exact: [0.0, 1.0, 10.0, 20.0], at: [0.0, 1.0, 10.0, 20.0] },
        now: super::Rest { exact: [0.0, 1.0, 10.0, 20.0], at: [0.0, 1.0, 10.0, 20.0] },
        left: [0.0; 4],
    };
    assert!(base.eq_bits(&base));

    let mut neg_zero = base;
    neg_zero.left[0] = -0.0;
    assert!(!base.eq_bits(&neg_zero), "Parent::eq_bits must distinguish -0.0 from +0.0");

    let mut with_nan = base;
    with_nan.rest.exact[2] = f32::NAN;
    assert!(!with_nan.eq_bits(&with_nan), "Parent::eq_bits must reject NaN");
}

#[test]
fn reset_pass_restores_rigid_tracks_to_start_of_frame() {
    let mut g = super::Glides::default();
    let int_id = rune_motion::NodeId(901);
    let frac_id = rune_motion::NodeId(902);
    let snap_id = rune_motion::NodeId(903);
    let new_id = rune_motion::NodeId(904);

    g.begin_frame(0.0, [400.0, 200.0]);
    for id in [int_id, frac_id, snap_id] {
        let _ = g.rigid_glide(id, [0.0, 0.0], [false, false], [false, false], true);
    }

    g.snap_rigid_y(snap_id);
    g.begin_frame(1.0 / 60.0, [400.0, 200.0]);

    let step_all = |g: &mut super::Glides| {
        let r_int = g.rigid_glide(int_id, [0.0, -150.0], [false, false], [false, false], true);
        let r_frac = g.rigid_glide(frac_id, [0.0, -150.25], [false, false], [false, false], true);
        let r_snap = g.rigid_glide(snap_id, [0.0, -150.25], [false, false], [false, false], true);
        let r_new = g.rigid_glide(new_id, [0.0, -40.0], [false, false], [false, false], true);
        (r_int, r_frac, r_snap, r_new, g.easing())
    };

    let first = step_all(&mut g);
    assert_eq!(first.0.1, [false, true], "integer jump starts gliding on pass 0");
    assert_eq!(first.1.1, [false, true], "fractional jump starts gliding on pass 0");
    assert_eq!(first.2.1, [false, false], "snapped jump lands at rest on pass 0");
    assert_eq!(first.3.1, [false, false], "new resting track starts at rest");
    assert!(first.4, "fractional untracked jump requests easing");
    assert!(g.has_rigid_track(new_id));

    for retry in 1..=2 {
        g.reset_pass();
        assert!(!g.has_rigid_track(new_id), "retry {retry}: track added in aborted pass removed");
        assert!(g.snapped_y_this_frame(snap_id), "retry {retry}: snapped_y_this_frame preserved");
        let again = step_all(&mut g);
        assert_eq!(again, first, "retry {retry}: rigid glide results must match pass 0");
    }
}
