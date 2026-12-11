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