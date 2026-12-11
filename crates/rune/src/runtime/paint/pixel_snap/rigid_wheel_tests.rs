use crate::el::ScrollSpec;
use crate::render::KIND_RECT;
use crate::{Color, Cx, El, Env, Runtime, WheelEvent, col, el, row, text};

fn whole(v: f32) -> bool {
    v.fract() == 0.0
}

fn fill_coord_by_alpha<S: 'static>(rt: &Runtime<S>, alpha: f32, axis: usize) -> f32 {
    rt.instances
        .iter()
        .find(|i| i.params[1] == KIND_RECT && (i.fill[3] - alpha).abs() < 0.02)
        .unwrap_or_else(|| panic!("missing KIND_RECT with alpha ~ {alpha}"))
        .rect[axis]
}

#[test]
fn wheel_glide_false_fractional_notch_lands_at_rest_with_zero_settling_frames() {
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

    let scroll_idx = rt.tree.nodes.iter().position(|n| n.named("scroll")).unwrap();
    let scroll_id = rt.tree.nodes[scroll_idx].id;
    let y0 = fill_coord_by_alpha(&rt, 0.85, 1);

    // Fractional-pixel discrete wheel notch (400/3 pt @ 1.5x = 200 px, or 100/3 pt = 50 px;
    // use 125.0 / 3.0 pt @ 1.5x = 62.5 px — exact half-pixel landing).
    rt.wheel_event(WheelEvent::new(0.0, -(125.0 / 3.0)).at(100.0, 100.0).notch(true));
    assert!(
        !rt.frame(1.0 / 60.0),
        "set_wheel_glide(false) discrete notch must land immediately with 0 settling frames"
    );
    assert!(!rt.core().paint.pixel_snap.easing(), "pixel_snap must not enter RIGID_SETTLE");
    assert!(
        !rt.core().paint.pixel_snap.has_active_rigid(scroll_id),
        "scroll viewport must stay at RigidPhase::Rest"
    );
    let y1 = fill_coord_by_alpha(&rt, 0.85, 1);
    assert!(y1 < y0 - 20.0, "discrete notch must still scroll content: y0={y0} y1={y1}");
    assert!(whole(y1), "direct notch landing must be integer-pixel snapped: y1={y1}");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn wheel_glide_false_horizontal_fractional_notch_lands_at_rest_with_zero_settling_frames() {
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

    let strip_idx = rt.tree.nodes.iter().position(|n| n.named("strip")).unwrap();
    let strip_id = rt.tree.nodes[strip_idx].id;
    let x0 = fill_coord_by_alpha(&rt, 0.85, 0);

    rt.wheel_event(WheelEvent::new(-(125.0 / 3.0), 0.0).at(100.0, 40.0).notch(true));
    assert!(
        !rt.frame(1.0 / 60.0),
        "horizontal set_wheel_glide(false) discrete notch must land with 0 settling frames"
    );
    assert!(!rt.core().paint.pixel_snap.easing());
    assert!(!rt.core().paint.pixel_snap.has_active_rigid(strip_id));
    let x1 = fill_coord_by_alpha(&rt, 0.85, 0);
    assert!(x1 < x0 - 20.0, "horizontal notch must scroll content: x0={x0} x1={x1}");
    assert!(whole(x1), "horizontal direct notch must snap to integer pixels: x1={x1}");
}

#[test]
fn wheel_glide_true_fractional_notch_still_glides_and_settles_smoothly() {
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
    rt.set_wheel_glide(false);
    assert!(!rt.frame(0.0));
    rt.pointer_move(100.0, 100.0);
    assert!(!rt.frame(1.0 / 60.0));

    let board_idx = rt.tree.nodes.iter().position(|n| n.named("board")).unwrap();
    let board_id = rt.tree.nodes[board_idx].id;
    let y0 = fill_coord_by_alpha(&rt, 0.85, 1);

    // Start an independent horizontal glide ending on an exact half-pixel (41 pt @ 1.5x = 61.5 px)
    // and advance until the X axis enters RIGID_SETTLE.
    rt.update(|_, tx| tx.scroll_to("board", 41.0, 0.0));
    let mut entered_settle = false;
    for _ in 0..240 {
        let moving = rt.frame(1.0 / 60.0);
        if rt.core().paint.pixel_snap.easing() {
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
    assert!(rt.core().paint.pixel_snap.easing(), "pixel_snap must stay easing for X");
    assert!(
        rt.core().paint.pixel_snap.has_active_rigid(board_id),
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
    assert!(!rt.core().paint.pixel_snap.easing());
    assert!(!rt.core().paint.pixel_snap.has_active_rigid(board_id));
    let x_landed = fill_coord_by_alpha(&rt, 0.85, 0);
    let y_landed = fill_coord_by_alpha(&rt, 0.85, 1);
    assert!(whole(x_landed), "X axis must land integer-snapped after settling: {x_landed}");
    assert_eq!(y_landed, y_after, "Y axis must remain at its snapped landing while X settles");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn interrupt_scroll_coast_with_trackpad_momentum_off_only_snaps_interrupted_axis() {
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
        rt.set_wheel_glide(false);
        rt.set_trackpad_momentum(false);
        assert!(!rt.frame(0.0));
        rt.pointer_move(100.0, 100.0);
        assert!(!rt.frame(1.0 / 60.0));

        let board_id = rt.tree.nodes.iter().find(|n| n.named("board")).unwrap().id;

        // Glide X to a half-pixel landing (41 pt @ 1.5x = 61.5 px) and advance until X enters
        // RIGID_SETTLE.
        rt.update(|_, tx| tx.scroll_to("board", 41.0, 0.0));
        let mut entered_settle = false;
        for _ in 0..240 {
            let moving = rt.frame(1.0 / 60.0);
            if rt.core().paint.pixel_snap.easing() {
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
                Some(crate::runtime::scroll_touch::TouchScroll::Coasting { id, horizontal: false })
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
        assert!(rt.core().paint.pixel_snap.easing(), "pixel_snap must stay easing for X");
        assert!(rt.core().paint.pixel_snap.has_active_rigid(board_id));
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
        assert!(!rt.core().paint.pixel_snap.easing());
        assert!(!rt.core().paint.pixel_snap.has_active_rigid(board_id));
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
        rt.set_wheel_glide(false);
        rt.set_trackpad_momentum(false);
        assert!(!rt.frame(0.0));
        rt.pointer_move(100.0, 100.0);
        assert!(!rt.frame(1.0 / 60.0));

        let board_id = rt.tree.nodes.iter().find(|n| n.named("board")).unwrap().id;

        // Glide Y to a half-pixel landing (41 pt @ 1.5x = 61.5 px) and advance until Y enters
        // RIGID_SETTLE.
        rt.update(|_, tx| tx.scroll_to("board", 0.0, 41.0));
        let mut entered_settle = false;
        for _ in 0..240 {
            let moving = rt.frame(1.0 / 60.0);
            if rt.core().paint.pixel_snap.easing() {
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
                Some(crate::runtime::scroll_touch::TouchScroll::Coasting { id, horizontal: true })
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
        assert!(rt.core().paint.pixel_snap.easing(), "pixel_snap must stay easing for Y");
        assert!(rt.core().paint.pixel_snap.has_active_rigid(board_id));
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
        assert!(!rt.core().paint.pixel_snap.easing());
        assert!(!rt.core().paint.pixel_snap.has_active_rigid(board_id));
        let x_landed = fill_coord_by_alpha(&rt, 0.85, 0);
        let y_landed = fill_coord_by_alpha(&rt, 0.85, 1);
        assert!(whole(y_landed), "Y axis must land integer-snapped after settling: {y_landed}");
        assert_eq!(x_landed, x_after, "X axis must stay at its snapped landing while Y settles");
        assert_eq!(rt.paint_keep_mismatches(), 0);
    }
}
