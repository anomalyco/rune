//! End-to-end parity between `Runtime::frame_snapshot`'s painted `PaintCommand::Image` rectangle,
//! `El::pixels_fit` + `on_pointer_move_any` events, and `SurfaceFit::{placement_scaled,
//! source_point_scaled, source_point_clamped_scaled}` at fractional display scales.

use std::cell::RefCell;
use std::rc::Rc;

use rune::{
    Align, Cx, El, Env, PaintCommand, Pixels, PointerEvent, Runtime, SurfaceFit, SurfacePlace,
    col, el,
};

struct State {
    pixels: Pixels,
    fit: SurfaceFit,
    place: SurfacePlace,
    elem_size: [f32; 2],
    moves: Rc<RefCell<Vec<PointerEvent>>>,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let sink = Rc::clone(&s.moves);
    col().w_full().h_full().child(
        el().key("img")
            .size(s.elem_size[0], s.elem_size[1])
            .pixels_fit(&s.pixels, s.fit)
            .surface_anchor(s.place.anchor[0], s.place.anchor[1])
            .surface_unscaled(s.place.unscaled)
            .on_pointer_move_any(move |p, _| sink.borrow_mut().push(p)),
    )
}

fn approx_rect(got: [f32; 4], want: [f32; 4], tol: f32, label: &str) {
    for k in 0..4 {
        assert!(
            (got[k] - want[k]).abs() <= tol,
            "{label}: rect[{k}] got {}, want {} (full got={got:?}, want={want:?})",
            got[k],
            want[k],
        );
    }
}

fn approx_pt(got: Option<[f32; 2]>, want: [f32; 2], tol: f32, label: &str) {
    let got = got.unwrap_or_else(|| panic!("{label}: expected Some({want:?}), got None"));
    assert!(
        (got[0] - want[0]).abs() <= tol && (got[1] - want[1]).abs() <= tol,
        "{label}: got {got:?}, want {want:?} (tol {tol})",
    );
}

fn snapshot_image(rt: &mut Runtime<State>) -> ([f32; 4], [f32; 4], [f32; 4]) {
    let snap = rt.frame_snapshot(0.0).snapshot;
    let els = rt.elements();
    let img_idx = els
        .iter()
        .position(|e| e.key.as_deref() == Some("img"))
        .expect("missing img element");
    let elem_rect = els[img_idx].rect;
    let (rect, crop) = snap
        .commands
        .iter()
        .find_map(|c| match c {
            PaintCommand::Image { element_index: Some(idx), rect, crop, .. } if *idx == img_idx => {
                Some((*rect, *crop))
            }
            _ => None,
        })
        .expect("missing PaintCommand::Image for img");
    (elem_rect, rect, crop)
}

fn move_and_read(rt: &mut Runtime<State>, x: f32, y: f32) -> PointerEvent {
    rt.state.moves.borrow_mut().clear();
    rt.pointer_move(x, y);
    rt.frame(0.0);
    *rt.state
        .moves
        .borrow()
        .last()
        .unwrap_or_else(|| panic!("expected on_pointer_move_any at ({x}, {y})"))
}

#[test]
fn fit_16_9_at_125_percent_matches_snapshot_and_pointer_events() {
    let scale = 1.25f32;
    let img_size = (1920u32, 1080u32);
    let pixels = Pixels::from_rgba(
        img_size.0,
        img_size.1,
        vec![0x80; (img_size.0 * img_size.1 * 4) as usize],
    );
    let place = SurfacePlace::CENTRED;
    let mut rt = Runtime::new(
        State {
            pixels,
            fit: SurfaceFit::Fit,
            place,
            elem_size: [480.0, 322.0],
            moves: Rc::new(RefCell::new(Vec::new())),
        },
        view,
        (520.0, 360.0),
        Env::new(true, scale),
    );

    let (_, painted_rect, painted_crop) = snapshot_image(&mut rt);
    let (helper_rect, helper_crop) = SurfaceFit::Fit
        .placement_scaled(place, [480.0, 322.0], img_size, scale)
        .expect("valid placement_scaled");
    approx_rect(painted_rect, [0.0, 26.4, 480.0, 270.4], 1e-4, "painted 1.25x Fit rect");
    approx_rect(helper_rect, painted_rect, 1e-4, "placement_scaled vs painted rect");
    approx_rect(helper_crop, painted_crop, 1e-5, "placement_scaled vs painted crop");

    // Pointer inside top and bottom letterbox bands must return None unclamped and clamp to edges.
    let top_bar = move_and_read(&mut rt, 240.0, 26.0);
    assert_eq!(
        SurfaceFit::Fit.source_point_scaled(place, [top_bar.w, top_bar.h], img_size, [top_bar.x, top_bar.y], scale),
        None,
    );
    approx_pt(
        SurfaceFit::Fit.source_point_clamped_scaled(place, [top_bar.w, top_bar.h], img_size, [top_bar.x, top_bar.y], scale),
        [960.0, 0.0],
        1e-4,
        "top letterbox clamp",
    );

    let bot_bar = move_and_read(&mut rt, 240.0, 297.2);
    assert_eq!(
        SurfaceFit::Fit.source_point_scaled(place, [bot_bar.w, bot_bar.h], img_size, [bot_bar.x, bot_bar.y], scale),
        None,
    );
    approx_pt(
        SurfaceFit::Fit.source_point_clamped_scaled(place, [bot_bar.w, bot_bar.h], img_size, [bot_bar.x, bot_bar.y], scale),
        [960.0, 1080.0],
        1e-4,
        "bottom letterbox clamp",
    );

    // First and last device-row centres map to the exact half-row offsets over 338 device rows.
    let first_row = move_and_read(&mut rt, 240.0, 26.8);
    approx_pt(
        SurfaceFit::Fit.source_point_scaled(place, [first_row.w, first_row.h], img_size, [first_row.x, first_row.y], scale),
        [960.0, 1080.0 * 0.5 / 338.0],
        1e-4,
        "first device-row centre",
    );
    let last_row = move_and_read(&mut rt, 240.0, 296.4);
    approx_pt(
        SurfaceFit::Fit.source_point_scaled(place, [last_row.w, last_row.h], img_size, [last_row.x, last_row.y], scale),
        [960.0, 1080.0 * 337.5 / 338.0],
        1e-4,
        "last device-row centre",
    );
}

#[test]
fn pixels_fit_matrix_matches_snapshot_and_pointer_helpers_across_fractional_scales() {
    let img_size = (180u32, 120u32);
    let pixels = Pixels::from_rgba(
        img_size.0,
        img_size.1,
        vec![0x80; (img_size.0 * img_size.1 * 4) as usize],
    );
    let elem = [101.3f32, 77.7];
    let scales = [1.1f32, 1.25, 1.333_333_4, 1.5, 1.75, 2.0];
    let fits = [SurfaceFit::Fit, SurfaceFit::Fill, SurfaceFit::Stretch, SurfaceFit::ScaleDown];
    let places = [
        SurfacePlace::anchored(Align::Start, Align::Start),
        SurfacePlace::CENTRED,
        SurfacePlace::anchored(Align::End, Align::End),
        SurfacePlace::anchored(Align::Start, Align::End),
        SurfacePlace::CENTRED.with_unscaled(true),
        SurfacePlace::anchored(Align::End, Align::Start).with_unscaled(true),
    ];

    for scale in scales {
        for fit in fits {
            for place in places {
                let label = format!("scale={scale} fit={fit:?} place={place:?}");
                let mut rt = Runtime::new(
                    State {
                        pixels: pixels.clone(),
                        fit,
                        place,
                        elem_size: elem,
                        moves: Rc::new(RefCell::new(Vec::new())),
                    },
                    view,
                    (160.0, 120.0),
                    Env::new(true, scale),
                );
                let (elem_rect, painted_rect, painted_crop) = snapshot_image(&mut rt);
                let (helper_rect, helper_crop) = fit
                    .placement_scaled(place, elem, img_size, scale)
                    .unwrap_or_else(|| panic!("{label}: placement_scaled returned None"));
                approx_rect(helper_rect, painted_rect, 1e-4, &format!("{label} rect"));
                approx_rect(helper_crop, painted_crop, 1e-5, &format!("{label} crop"));

                // Exact top-left and bottom-right corners of `placement_scaled` must round-trip
                // cleanly without 1-ULP rejection (including `[101.3, 77.7]` at 1.5x and 1.75x).
                let tl = [helper_rect[0], helper_rect[1]];
                let br = [helper_rect[0] + helper_rect[2], helper_rect[1] + helper_rect[3]];
                approx_pt(
                    fit.source_point_scaled(place, elem, img_size, tl, scale),
                    [helper_crop[0] * img_size.0 as f32, helper_crop[1] * img_size.1 as f32],
                    1e-3,
                    &format!("{label} top-left corner"),
                );
                approx_pt(
                    fit.source_point_scaled(place, elem, img_size, br, scale),
                    [helper_crop[2] * img_size.0 as f32, helper_crop[3] * img_size.1 as f32],
                    1e-3,
                    &format!("{label} bottom-right corner"),
                );

                // Probe the centre of the painted image through on_pointer_move_any.
                let cx = painted_rect[0] + painted_rect[2] * 0.5;
                let cy = painted_rect[1] + painted_rect[3] * 0.5;
                let p = move_and_read(&mut rt, cx, cy);
                let want_mid = [
                    (painted_crop[0] + painted_crop[2]) * 0.5 * img_size.0 as f32,
                    (painted_crop[1] + painted_crop[3]) * 0.5 * img_size.1 as f32,
                ];
                approx_pt(
                    fit.source_point_scaled(place, [p.w, p.h], img_size, [p.x, p.y], scale),
                    want_mid,
                    1e-2,
                    &format!("{label} centre unclamped"),
                );
                approx_pt(
                    fit.source_point_clamped_scaled(place, [p.w, p.h], img_size, [p.x, p.y], scale),
                    want_mid,
                    1e-2,
                    &format!("{label} centre clamped"),
                );

                // When vertically letterboxed inside the element, verify None unclamped and edge clamping.
                if painted_rect[1] >= 2.0 / scale {
                    let bar = move_and_read(&mut rt, cx, painted_rect[1] * 0.5);
                    assert_eq!(
                        fit.source_point_scaled(place, [bar.w, bar.h], img_size, [bar.x, bar.y], scale),
                        None,
                        "{label}: top letterbox must return None",
                    );
                    approx_pt(
                        fit.source_point_clamped_scaled(place, [bar.w, bar.h], img_size, [bar.x, bar.y], scale),
                        [want_mid[0], painted_crop[1] * img_size.1 as f32],
                        1e-2,
                        &format!("{label} top letterbox clamp"),
                    );
                } else if painted_rect[1] + painted_rect[3] + 2.0 / scale <= elem_rect[3] {
                    let y = painted_rect[1] + painted_rect[3] + 1.0 / scale;
                    let bar = move_and_read(&mut rt, cx, y);
                    assert_eq!(
                        fit.source_point_scaled(place, [bar.w, bar.h], img_size, [bar.x, bar.y], scale),
                        None,
                        "{label}: bottom letterbox must return None",
                    );
                    approx_pt(
                        fit.source_point_clamped_scaled(place, [bar.w, bar.h], img_size, [bar.x, bar.y], scale),
                        [want_mid[0], painted_crop[3] * img_size.1 as f32],
                        1e-2,
                        &format!("{label} bottom letterbox clamp"),
                    );
                }
            }
        }
    }
}

#[test]
fn grid_round_trip_parity_at_175_percent_matches_painted_snapshot() {
    let scale = 1.75f32;
    let img_size = (180u32, 90u32);
    let elem = [17.71f32, 40.0];
    let pixels = Pixels::from_rgba(
        img_size.0,
        img_size.1,
        vec![0x80; (img_size.0 * img_size.1 * 4) as usize],
    );
    let place = SurfacePlace::CENTRED;
    let mut rt = Runtime::new(
        State {
            pixels,
            fit: SurfaceFit::Fit,
            place,
            elem_size: elem,
            moves: Rc::new(RefCell::new(Vec::new())),
        },
        view,
        (60.0, 60.0),
        Env::new(true, scale),
    );

    let (_, painted_rect, painted_crop) = snapshot_image(&mut rt);
    let (helper_rect, helper_crop) = SurfaceFit::Fit
        .placement_scaled(place, elem, img_size, scale)
        .expect("valid placement_scaled");
    let want_rect = [0.0, 28.0 / scale, 31.0 / scale, 15.0 / scale];
    approx_rect(painted_rect, want_rect, 1e-4, "painted 1.75x [17.71, 40.0] rect");
    approx_rect(helper_rect, painted_rect, 1e-4, "placement_scaled vs painted rect");
    approx_rect(helper_crop, painted_crop, 1e-5, "placement_scaled vs painted crop");

    let tl = [helper_rect[0], helper_rect[1]];
    let br = [helper_rect[0] + helper_rect[2], helper_rect[1] + helper_rect[3]];
    approx_pt(
        SurfaceFit::Fit.source_point_scaled(place, elem, img_size, tl, scale),
        [0.0, 0.0],
        1e-3,
        "1.75x top-left corner",
    );
    approx_pt(
        SurfaceFit::Fit.source_point_scaled(place, elem, img_size, br, scale),
        [180.0, 90.0],
        1e-3,
        "1.75x bottom-right corner",
    );
}