use std::cell::Cell;

use super::{SizingEdge, adjust_sizing_rect, sizing_target};

fn content_size(rect: [i32; 4], chrome: (i32, i32)) -> (i32, i32) {
    ((rect[2] - rect[0]) - chrome.0, (rect[3] - rect[1]) - chrome.1)
}

#[test]
fn wmsz_codes_map_all_eight_edges_and_reject_unknown() {
    assert_eq!(SizingEdge::from_wmsz(0), None);
    assert_eq!(SizingEdge::from_wmsz(1), Some(SizingEdge::Left));
    assert_eq!(SizingEdge::from_wmsz(2), Some(SizingEdge::Right));
    assert_eq!(SizingEdge::from_wmsz(3), Some(SizingEdge::Top));
    assert_eq!(SizingEdge::from_wmsz(4), Some(SizingEdge::TopLeft));
    assert_eq!(SizingEdge::from_wmsz(5), Some(SizingEdge::TopRight));
    assert_eq!(SizingEdge::from_wmsz(6), Some(SizingEdge::Bottom));
    assert_eq!(SizingEdge::from_wmsz(7), Some(SizingEdge::BottomLeft));
    assert_eq!(SizingEdge::from_wmsz(8), Some(SizingEdge::BottomRight));
    assert_eq!(SizingEdge::from_wmsz(9), None);
}

#[test]
fn horizontal_and_vertical_edges_preserve_content_ratio_with_chrome_and_anchors() {
    // 9:19.5 portrait device window with standard Win32 chrome (16px sides, 39px title+bottom).
    let chrome = (16, 39);
    let ratio = (9.0_f32, 19.5_f32);
    // Starting outer rect: left=100, top=50, right=476 (content 360), bottom=869 (content 780).
    let base = [100, 50, 476, 869];

    // Drag right edge out by +90px -> content width 450 -> content height 450 * 19.5 / 9 = 975.
    let proposed_right = [100, 50, 476 + 90, 869];
    let out = adjust_sizing_rect(proposed_right, SizingEdge::Right, chrome, ratio, None, None);
    assert_eq!(out[0], 100, "left stays anchored");
    assert_eq!(out[1], 50, "top stays anchored");
    assert_eq!(content_size(out, chrome), (450, 975));

    // Drag left edge out by -90px -> right & top stay anchored.
    let proposed_left = [100 - 90, 50, 476, 869];
    let out = adjust_sizing_rect(proposed_left, SizingEdge::Left, chrome, ratio, None, None);
    assert_eq!(out[2], base[2], "right stays anchored");
    assert_eq!(out[1], base[1], "top stays anchored");
    assert_eq!(content_size(out, chrome), (450, 975));

    // Drag bottom edge down to content height 975 -> content width becomes 450; left & top anchored.
    let proposed_bottom = [100, 50, 476, 50 + 975 + chrome.1];
    let out = adjust_sizing_rect(proposed_bottom, SizingEdge::Bottom, chrome, ratio, None, None);
    assert_eq!(out[0], base[0], "left stays anchored");
    assert_eq!(out[1], base[1], "top stays anchored");
    assert_eq!(content_size(out, chrome), (450, 975));

    // Drag top edge up to content height 975 -> content width becomes 450; left & bottom anchored.
    let proposed_top = [100, base[3] - (975 + chrome.1), 476, base[3]];
    let out = adjust_sizing_rect(proposed_top, SizingEdge::Top, chrome, ratio, None, None);
    assert_eq!(out[0], base[0], "left stays anchored");
    assert_eq!(out[3], base[3], "bottom stays anchored");
    assert_eq!(content_size(out, chrome), (450, 975));
}

#[test]
fn all_four_corners_anchor_opposite_corner_and_hold_ratio() {
    let chrome = (16, 8); // CustomFrame (App::titlebar): borders without titlebar.
    let ratio = (16.0_f32, 9.0_f32);
    // Starting content 800x450 -> outer 816x458 at [200, 100, 1016, 558].
    let base = [200, 100, 1016, 558];

    // Exact diagonal drag to 960x540 (outer 976x548) on each corner:
    let tl = adjust_sizing_rect(
        [base[2] - 976, base[3] - 548, base[2], base[3]],
        SizingEdge::TopLeft,
        chrome,
        ratio,
        None,
        None,
    );
    assert_eq!((tl[2], tl[3]), (base[2], base[3]), "TopLeft anchors bottom-right");
    assert_eq!(content_size(tl, chrome), (960, 540));

    let tr = adjust_sizing_rect(
        [base[0], base[3] - 548, base[0] + 976, base[3]],
        SizingEdge::TopRight,
        chrome,
        ratio,
        None,
        None,
    );
    assert_eq!((tr[0], tr[3]), (base[0], base[3]), "TopRight anchors bottom-left");
    assert_eq!(content_size(tr, chrome), (960, 540));

    let bl = adjust_sizing_rect(
        [base[2] - 976, base[1], base[2], base[1] + 548],
        SizingEdge::BottomLeft,
        chrome,
        ratio,
        None,
        None,
    );
    assert_eq!((bl[2], bl[1]), (base[2], base[1]), "BottomLeft anchors top-right");
    assert_eq!(content_size(bl, chrome), (960, 540));

    let br = adjust_sizing_rect(
        [base[0], base[1], base[0] + 976, base[1] + 548],
        SizingEdge::BottomRight,
        chrome,
        ratio,
        None,
        None,
    );
    assert_eq!((br[0], br[1]), (base[0], base[1]), "BottomRight anchors top-left");
    assert_eq!(content_size(br, chrome), (960, 540));

    // Off-diagonal corner drag (pulling BottomRight straight down by +180px with width unchanged)
    // still resizes smoothly and stays on the 16:9 ratio.
    let off_diag = adjust_sizing_rect(
        [base[0], base[1], base[2], base[3] + 180],
        SizingEdge::BottomRight,
        chrome,
        ratio,
        None,
        None,
    );
    let (cw, ch) = content_size(off_diag, chrome);
    assert!(cw > 800 && ch > 450, "pulling corner down grows both axes: ({cw}, {ch})");
    let got_ratio = cw as f64 / ch as f64;
    assert!((got_ratio - 16.0 / 9.0).abs() < 0.01, "ratio held: {got_ratio}");
}

#[test]
fn aspect_ratio_composes_with_min_and_max_content_limits() {
    let chrome = (16, 39);
    let ratio = (9.0_f32, 19.5_f32);
    let min = Some((180, 390)); // exact 9:19.5 floor
    let max = Some((450, 975)); // exact 9:19.5 ceiling

    // Dragging below min clamps both axes to min while preserving ratio.
    let too_small = adjust_sizing_rect([0, 0, 100 + chrome.0, 200 + chrome.1], SizingEdge::Right, chrome, ratio, min, max);
    assert_eq!(content_size(too_small, chrome), (180, 390));

    // Dragging above max clamps both axes to max while preserving ratio.
    let too_large = adjust_sizing_rect([0, 0, 900 + chrome.0, 2000 + chrome.1], SizingEdge::Right, chrome, ratio, min, max);
    assert_eq!(content_size(too_large, chrome), (450, 975));

    // Asymmetric limits: max height binds before max width (ratio 16:9, max 1000x450 -> max content 800x450).
    let asym = adjust_sizing_rect(
        [0, 0, 1000, 900],
        SizingEdge::Right,
        (0, 0),
        (16.0, 9.0),
        Some((160, 100)),
        Some((1000, 450)),
    );
    assert_eq!(content_size(asym, (0, 0)), (800, 450));

    // Asymmetric min: min height binds before min width (ratio 16:9, min 100x180 -> min content 320x180).
    let asym_min = adjust_sizing_rect(
        [0, 0, 120, 180],
        SizingEdge::Right,
        (0, 0),
        (16.0, 9.0),
        Some((100, 180)),
        Some((1000, 900)),
    );
    assert_eq!(content_size(asym_min, (0, 0)), (320, 180));

    // Incompatible min/max box (no 1:1 square fits inside [500..600] x [100..200]): never violates limits.
    let infeasible = adjust_sizing_rect(
        [0, 0, 550, 550],
        SizingEdge::Right,
        (0, 0),
        (1.0, 1.0),
        Some((500, 100)),
        Some((600, 200)),
    );
    let (cw, ch) = content_size(infeasible, (0, 0));
    assert!((500..=600).contains(&cw) && (100..=200).contains(&ch));
}

#[test]
fn invalid_ratio_leaves_rect_unchanged() {
    let rect = [10, 20, 410, 320];
    for bad in [(0.0, 1.0), (1.0, 0.0), (-9.0, 16.0), (f32::NAN, 1.0), (f32::INFINITY, 1.0)] {
        assert_eq!(adjust_sizing_rect(rect, SizingEdge::Right, (16, 39), bad, None, None), rect);
    }
}

#[test]
fn every_edge_holds_the_ratio_within_limits_and_anchors_the_opposite_sides() {
    let chrome = (16, 39);
    let ratio = (16.0_f32, 9.0_f32);
    let (min, max) = (Some((320, 180)), Some((1280, 720)));
    let base = [200, 100, 200 + 640 + chrome.0, 100 + 360 + chrome.1];
    for wmsz in 1..=8 {
        let edge = SizingEdge::from_wmsz(wmsz).expect("WMSZ_* edge");
        let left = matches!(
            edge,
            SizingEdge::Left | SizingEdge::TopLeft | SizingEdge::BottomLeft
        );
        let right = matches!(
            edge,
            SizingEdge::Right | SizingEdge::TopRight | SizingEdge::BottomRight
        );
        let top = matches!(
            edge,
            SizingEdge::Top | SizingEdge::TopLeft | SizingEdge::TopRight
        );
        let bottom = matches!(
            edge,
            SizingEdge::Bottom | SizingEdge::BottomLeft | SizingEdge::BottomRight
        );
        // Drags inward past the minimum, not at all, outward, and far past the maximum.
        for delta in [-1000, -200, 0, 200, 4000] {
            let mut proposed = base;
            if left {
                proposed[0] -= delta;
            }
            if right {
                proposed[2] += delta;
            }
            if top {
                proposed[1] -= delta;
            }
            if bottom {
                proposed[3] += delta;
            }
            let out = adjust_sizing_rect(proposed, edge, chrome, ratio, min, max);
            let (cw, ch) = content_size(out, chrome);
            assert!(
                (320..=1280).contains(&cw) && (180..=720).contains(&ch),
                "{edge:?} {delta}: content ({cw}, {ch}) within limits"
            );
            let got = f64::from(cw) / f64::from(ch);
            assert!(
                (got - 16.0 / 9.0).abs() < 0.01,
                "{edge:?} {delta}: ratio held ({got})"
            );
            let x_anchor = if left {
                (out[2], base[2])
            } else {
                (out[0], base[0])
            };
            let y_anchor = if top {
                (out[3], base[3])
            } else {
                (out[1], base[1])
            };
            assert_eq!(
                x_anchor.0, x_anchor.1,
                "{edge:?} {delta}: opposite side stays"
            );
            assert_eq!(
                y_anchor.0, y_anchor.1,
                "{edge:?} {delta}: opposite side stays"
            );
        }
    }
}

#[test]
fn sizing_target_forwards_inactive_unknown_null_and_maximized_messages() {
    let ratio = Some((16.0_f32, 9.0_f32));
    let zoom_checks = Cell::new(0);
    let not_zoomed = || {
        zoom_checks.set(zoom_checks.get() + 1);
        false
    };

    // No active ratio, an edge outside `WMSZ_*` or a null rect pointer: forward without asking
    // whether the window is maximized.
    assert_eq!(sizing_target(None, 2, 0x1000, not_zoomed), None);
    for wmsz in [0, 9, usize::MAX] {
        assert_eq!(
            sizing_target(ratio, wmsz, 0x1000, not_zoomed),
            None,
            "{wmsz}"
        );
    }
    assert_eq!(sizing_target(ratio, 2, 0, not_zoomed), None, "null lParam");
    assert_eq!(zoom_checks.get(), 0);

    // A maximized window forwards too.
    assert_eq!(sizing_target(ratio, 2, 0x1000, || true), None);

    // Every `WMSZ_*` edge of a restored window with a ratio and a rect is handled.
    for wmsz in 1..=8_u32 {
        let edge = SizingEdge::from_wmsz(wmsz).expect("WMSZ_* edge");
        assert_eq!(
            sizing_target(ratio, wmsz as usize, 0x1000, not_zoomed),
            Some((edge, (16.0, 9.0)))
        );
    }
    assert_eq!(zoom_checks.get(), 8);
}

#[cfg(target_os = "windows")]
#[test]
#[allow(unsafe_code)]
fn sizing_lparam_rewrites_the_os_rect_by_raw_read_and_write() {
    use windows_sys::Win32::Foundation::{LPARAM, RECT};

    let chrome = (16, 39);
    let ratio = (16.0_f32, 9.0_f32);
    let (min, max) = (Some((320, 180)), Some((1280, 720)));
    let proposed = [200, 100, 1200, 900];
    for wmsz in 1..=8 {
        let edge = SizingEdge::from_wmsz(wmsz).expect("WMSZ_* edge");
        let mut rect = RECT {
            left: proposed[0],
            top: proposed[1],
            right: proposed[2],
            bottom: proposed[3],
        };
        let lparam = (&raw mut rect).expose_provenance() as LPARAM;
        let mut seen = None;
        // SAFETY: `lparam` addresses `rect`, live and aligned for the whole call, as the `lParam`
        // of a `WM_SIZING` message would.
        unsafe {
            super::native::adjust_sizing_lparam(lparam, |r| {
                seen = Some(r);
                adjust_sizing_rect(r, edge, chrome, ratio, min, max)
            });
        }
        assert_eq!(seen, Some(proposed), "{edge:?}: reads the OS rect");
        assert_eq!(
            [rect.left, rect.top, rect.right, rect.bottom],
            adjust_sizing_rect(proposed, edge, chrome, ratio, min, max),
            "{edge:?}: writes the adjusted rect back"
        );
    }
}
