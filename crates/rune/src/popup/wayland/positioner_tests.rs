//! Unit tests for `#7998` non-zero clamped `xdg_positioner` anchor rectangle normalization across
//! all `xdg_shell` protocol versions (`v1..=v6`).

use super::positioner::{
    ParentGeometry, XdgPositionerParams, anchor_axis_point, normalize_anchor_axis,
};
use crate::popup::{AxisSide, PopupAnchorEdge, PopupAnchorRect, PopupGravity, PopupPlacement};

/// Computes the exact anchor point that wlroots / KWin / Weston derive from wire
/// `xdg_positioner` anchor rectangle + offset (using truncating integer division for center).
fn compositor_anchor_point(params: &XdgPositionerParams) -> (i32, i32) {
    let ax = anchor_axis_point(params.anchor_x, params.anchor_width, params.anchor.axis_x())
        + params.offset_x;
    let ay = anchor_axis_point(params.anchor_y, params.anchor_height, params.anchor.axis_y())
        + params.offset_y;
    (ax, ay)
}

fn assert_clamped_non_zero(params: &XdgPositionerParams, parent_w: i32, parent_h: i32) {
    assert!(
        params.anchor_x >= 0,
        "anchor_x must be >= 0, got {}",
        params.anchor_x
    );
    assert!(
        params.anchor_y >= 0,
        "anchor_y must be >= 0, got {}",
        params.anchor_y
    );
    assert!(
        params.anchor_width >= 1,
        "anchor_width must be >= 1, got {}",
        params.anchor_width
    );
    assert!(
        params.anchor_height >= 1,
        "anchor_height must be >= 1, got {}",
        params.anchor_height
    );
    assert!(
        params.anchor_x + params.anchor_width <= parent_w.max(1),
        "anchor_x + anchor_width ({}) must be <= parent_w ({})",
        params.anchor_x + params.anchor_width,
        parent_w.max(1)
    );
    assert!(
        params.anchor_y + params.anchor_height <= parent_h.max(1),
        "anchor_y + anchor_height ({}) must be <= parent_h ({})",
        params.anchor_y + params.anchor_height,
        parent_h.max(1)
    );
}

#[test]
fn non_zero_anchor_enforced_across_all_xdg_shell_versions_v1_to_v6() {
    let parent = ParentGeometry::zero_origin(400, 300);
    let point = PopupPlacement::at_point(120.0, 80.0, (140.0, 90.0));
    let sub_half = PopupPlacement::new(
        PopupAnchorRect::new(50.0, 60.0, 0.4, 0.2),
        (100.0, 60.0),
    )
    .anchor(PopupAnchorEdge::BottomRight)
    .gravity(PopupGravity::TopLeft);

    for version in 1..=6 {
        let p = XdgPositionerParams::from_placement(&point, 1.0, version, Some(parent))
            .expect("at_point valid");
        assert_clamped_non_zero(&p, 400, 300);
        assert_eq!((p.anchor_width, p.anchor_height), (1, 1));
        assert_eq!(compositor_anchor_point(&p), (120, 80));

        // Unclamped (no parent geometry, no parent_size) also enforces >= 1 without shifting anchor.
        let unclamped = XdgPositionerParams::from_placement(&sub_half, 1.0, version, None)
            .expect("sub-half valid");
        assert_eq!((unclamped.anchor_width, unclamped.anchor_height), (1, 1));
        assert_eq!(
            (unclamped.offset_x, unclamped.offset_y),
            (-1, -1),
            "BottomRight on 0x0->1x1 must compensate +1 inflation without double-counting"
        );
        assert_eq!(compositor_anchor_point(&unclamped), (50, 60));

        let clamped = XdgPositionerParams::from_placement(&sub_half, 1.0, version, Some(parent))
            .expect("sub-half clamped valid");
        assert_clamped_non_zero(&clamped, 400, 300);
        assert_eq!(compositor_anchor_point(&clamped), (50, 60));
    }
}

#[test]
fn far_corner_at_point_stays_inside_parent_and_preserves_exact_anchor_point() {
    let parent = ParentGeometry::zero_origin(800, 600);
    let all_edges = [
        PopupAnchorEdge::None,
        PopupAnchorEdge::Top,
        PopupAnchorEdge::Bottom,
        PopupAnchorEdge::Left,
        PopupAnchorEdge::Right,
        PopupAnchorEdge::TopLeft,
        PopupAnchorEdge::BottomLeft,
        PopupAnchorEdge::TopRight,
        PopupAnchorEdge::BottomRight,
    ];

    for edge in all_edges {
        let at_far = PopupPlacement::new(PopupAnchorRect::from_point(800.0, 600.0), (160.0, 120.0))
            .anchor(edge)
            .offset(4.0, -6.0);
        let p = XdgPositionerParams::from_placement(&at_far, 1.0, 6, Some(parent)).expect("valid");
        assert_clamped_non_zero(&p, 800, 600);
        assert_eq!((p.anchor_x, p.anchor_y, p.anchor_width, p.anchor_height), (799, 599, 1, 1));
        assert_eq!(
            compositor_anchor_point(&p),
            (804, 594),
            "exact placement must hold for far-corner edge {edge:?}"
        );

        let at_origin = PopupPlacement::new(PopupAnchorRect::from_point(0.0, 0.0), (160.0, 120.0))
            .anchor(edge);
        let p0 =
            XdgPositionerParams::from_placement(&at_origin, 1.0, 6, Some(parent)).expect("valid");
        assert_clamped_non_zero(&p0, 800, 600);
        assert_eq!((p0.anchor_x, p0.anchor_y, p0.anchor_width, p0.anchor_height), (0, 0, 1, 1));
        assert_eq!(
            compositor_anchor_point(&p0),
            (0, 0),
            "exact placement must hold for origin edge {edge:?}"
        );
    }
}

#[test]
fn out_of_parent_anchors_clamp_cleanly_and_preserve_all_edge_and_center_points() {
    let parent = ParentGeometry::zero_origin(200, 100);
    let cases = [
        // Completely left & above parent
        PopupAnchorRect::new(-50.0, -30.0, 20.0, 10.0),
        // Completely right & below parent
        PopupAnchorRect::new(240.0, 130.0, 30.0, 15.0),
        // Straddling left edge with odd width
        PopupAnchorRect::new(-10.0, 20.0, 35.0, 21.0),
        // Straddling right edge
        PopupAnchorRect::new(180.0, 85.0, 40.0, 30.0),
        // Simultaneous two-sided overflow on both axes
        PopupAnchorRect::new(-25.0, -15.0, 260.0, 145.0),
    ];
    let all_edges = [
        PopupAnchorEdge::None,
        PopupAnchorEdge::Top,
        PopupAnchorEdge::Bottom,
        PopupAnchorEdge::Left,
        PopupAnchorEdge::Right,
        PopupAnchorEdge::TopLeft,
        PopupAnchorEdge::BottomLeft,
        PopupAnchorEdge::TopRight,
        PopupAnchorEdge::BottomRight,
    ];

    for rect in cases {
        for edge in all_edges {
            let placement = PopupPlacement::new(rect, (80.0, 40.0)).anchor(edge);
            let p =
                XdgPositionerParams::from_placement(&placement, 1.0, 5, Some(parent)).expect("ok");
            assert_clamped_non_zero(&p, 200, 100);

            let desired_x = anchor_axis_point(rect.x() as i32, rect.width() as i32, edge.axis_x());
            let desired_y = anchor_axis_point(rect.y() as i32, rect.height() as i32, edge.axis_y());
            assert_eq!(
                compositor_anchor_point(&p),
                (desired_x, desired_y),
                "rect={rect:?} edge={edge:?} produced wrong effective anchor point"
            );
        }
    }
}

#[test]
fn center_truncation_matches_wlroots_kwin_weston_and_handles_csd_origin() {
    // Center truncation: odd lengths floor toward zero (e.g. 5 / 2 == 2, 1 / 2 == 0).
    assert_eq!(anchor_axis_point(10, 5, AxisSide::Center), 12);
    assert_eq!(anchor_axis_point(10, 1, AxisSide::Center), 10);
    assert_eq!(anchor_axis_point(-10, 5, AxisSide::Center), -8);

    // CSD parent geometry with origin (0, -35), total window geometry (800, 635).
    let csd = ParentGeometry::from_raw(0, -35, 800, 635);
    let placement = PopupPlacement::new(PopupAnchorRect::from_point(799.6, 600.0), (120.0, 80.0))
        .anchor(PopupAnchorEdge::BottomRight);
    let p = XdgPositionerParams::from_placement(&placement, 1.0, 6, Some(csd)).expect("valid");
    assert_clamped_non_zero(&p, 800, 635);
    // In window-geometry coords: x = 800, y = 600 - (-35) = 635 -> clamped to (799, 634, 1, 1).
    assert_eq!((p.anchor_x, p.anchor_y, p.anchor_width, p.anchor_height), (799, 634, 1, 1));
    assert_eq!(compositor_anchor_point(&p), (800, 635));
}

#[test]
fn one_by_one_parent_never_panics_or_violates_bounds() {
    let tiny = ParentGeometry::zero_origin(1, 1);
    let placement = PopupPlacement::below(PopupAnchorRect::new(5.0, 5.0, 0.1, 0.1), (40.0, 20.0), 4.0);
    let p = XdgPositionerParams::from_placement(&placement, 1.0, 6, Some(tiny)).expect("valid");
    assert_clamped_non_zero(&p, 1, 1);
    assert_eq!((p.anchor_x, p.anchor_y, p.anchor_width, p.anchor_height), (0, 0, 1, 1));
    // Effective rect: x=5, y=1, w=0.1->0, h=8.1->8; BottomLeft => desired = (5, 9).
    assert_eq!(compositor_anchor_point(&p), (5, 9));
}

#[test]
fn i32_max_parent_and_anchor_shifts_inward_without_overflow() {
    for (side, expected_delta) in [
        (AxisSide::Start, 1),
        (AxisSide::Center, 1),
        (AxisSide::End, 0),
    ] {
        let (start, len, delta) =
            normalize_anchor_axis(i32::MAX, 0, Some(i32::MAX), side);
        assert_eq!(start, i32::MAX - 1);
        assert_eq!(len, 1);
        assert_eq!(start.checked_add(len), Some(i32::MAX));
        assert_eq!(delta, expected_delta);
    }

    let huge = ParentGeometry::from_raw(0, 0, i32::MAX as u32, i32::MAX as u32);
    let placement = PopupPlacement::at_point(i32::MAX as f32, i32::MAX as f32, (120.0, 80.0));
    let p = XdgPositionerParams::from_placement(&placement, 1.0, 6, Some(huge)).expect("valid");
    assert_eq!(p.anchor_x, i32::MAX - 1);
    assert_eq!(p.anchor_y, i32::MAX - 1);
    assert_eq!((p.anchor_width, p.anchor_height), (1, 1));
    assert_eq!((p.offset_x, p.offset_y), (1, 1));
}

#[test]
fn read_layout_anchor_matches_wayland_positioner_with_and_without_system_headerbar() {
    use crate::{Cx, El, Env, Runtime, el};
    use rune_el::runtime_pods::titlebar::Caption;
    use rune_el::runtime_pods::titlebar::linux::{
        ButtonLayout, SYSTEM_HEADERBAR_HEIGHT, Sides, WindowState,
    };

    #[derive(Default)]
    struct State {
        rect: Option<[f32; 4]>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full()
            .h_full()
            .child(el().key("box").absolute(20.0, 100.0).size(200.0, 100.0))
    }

    let floating = WindowState {
        maximized: false,
        full_screen: false,
        resizable: true,
        minimizable: true,
        maximizable: true,
        tiled: Sides::NONE,
    };
    let parent = ParentGeometry::zero_origin(420, 260);

    for (with_headerbar, expected_y) in [(false, 100.0), (true, 100.0 + SYSTEM_HEADERBAR_HEIGHT)] {
        let mut rt = Runtime::new(State::default(), view, (420.0, 260.0), Env::new(true, 1.0));
        if with_headerbar {
            rt.set_caption(Some(Caption::system_headerbar(
                ButtonLayout::default(),
                floating,
            )));
        }
        rt.frame(0.0);
        rt.update(|_, tx| {
            tx.read_layout("box", |s: &mut State, rect, _| s.rect = rect);
        });
        rt.frame(0.0);

        let [x, y, w, h] = rt.state.rect.expect("box layout rect");
        assert_eq!([x, y, w, h], [20.0, expected_y, 200.0, 100.0]);

        let placement = PopupPlacement::at_point(x, y, (w, h));
        let params = XdgPositionerParams::from_placement(&placement, 1.0, 6, Some(parent))
            .expect("valid placement");
        let expected_yi = expected_y.round() as i32;
        assert_eq!(compositor_anchor_point(&params), (20, expected_yi));
        assert_eq!(
            parent.configure_to_content(20, expected_yi),
            (20, expected_yi)
        );
    }
}
