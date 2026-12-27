use rune_el::runtime_pods::system_material::WaylandMaterialBlur;

use super::region::{
    BlurRegion, MAX_BLUR_REGION_RECTS, RegionRect, build_blur_region_rects, build_elements_region,
};

fn rect_touches_disc(rect: RegionRect, cx: f64, cy: f64, r: f64) -> bool {
    let nx = cx.clamp(f64::from(rect.x), f64::from(rect.x + rect.width));
    let ny = cy.clamp(f64::from(rect.y), f64::from(rect.y + rect.height));
    let dx = cx - nx;
    let dy = cy - ny;
    dx * dx + dy * dy < r * r - 1e-9
}

#[test]
fn concave_corner_fillet_cutout_stays_strictly_outside_disc() {
    // 20x20 square with a radius-20 quarter disc centered at (20, 20) cut out, leaving a concave
    // fillet tucked into the top-left corner near (0, 0).
    let fillet = WaylandMaterialBlur {
        rect: [0.0, 0.0, 20.0, 20.0],
        radius: 0.0,
        clip: [0.0, 0.0, 200.0, 200.0],
        opacity: 1.0,
        cutouts: vec![[20.0, 20.0, 20.0]],
    };
    let region = build_elements_region(&[fillet], true, 1.0, (200, 200));
    let rects = build_blur_region_rects(&region);
    assert!(!rects.is_empty(), "concave fillet must keep blurred corner spans");
    assert!(
        rects.iter().any(|r| r.x == 0 && r.y == 0 && r.width > 0 && r.height > 0),
        "top-left corner of the fillet must stay blurred: {rects:?}"
    );
    for &r in &rects {
        assert!(
            !rect_touches_disc(r, 20.0, 20.0, 20.0),
            "emitted rect {r:?} leaked inside cutout disc"
        );
    }
}

#[test]
fn interior_cutout_splits_rows_and_full_cutout_drops_element() {
    let card = WaylandMaterialBlur {
        rect: [0.0, 0.0, 100.0, 60.0],
        radius: 0.0,
        clip: [0.0, 0.0, 200.0, 200.0],
        opacity: 1.0,
        cutouts: vec![[50.0, 30.0, 10.0]],
    };
    let region = build_elements_region(&[card], true, 1.0, (200, 200));
    let rects = build_blur_region_rects(&region);
    assert!(!rects.is_empty() && rects.len() <= MAX_BLUR_REGION_RECTS);
    // Top and bottom bands outside y in [20, 40) stay single full-width rects.
    assert!(rects.contains(&RegionRect { x: 0, y: 0, width: 100, height: 20 }));
    assert!(rects.contains(&RegionRect { x: 0, y: 40, width: 100, height: 20 }));
    for &r in &rects {
        assert!(!rect_touches_disc(r, 50.0, 30.0, 10.0), "rect {r:?} leaked into hole");
    }

    // A cutout covering the entire element collapses to an empty Elements region.
    let gone = WaylandMaterialBlur {
        rect: [10.0, 10.0, 20.0, 20.0],
        radius: 0.0,
        clip: [0.0, 0.0, 200.0, 200.0],
        opacity: 1.0,
        cutouts: vec![[20.0, 20.0, 30.0]],
    };
    assert_eq!(
        build_elements_region(&[gone], true, 1.0, (200, 200)),
        BlurRegion::Elements(Vec::new())
    );
}

#[test]
fn fractional_scale_cutout_stays_conservative() {
    let fillet = WaylandMaterialBlur {
        rect: [0.0, 0.0, 40.0, 40.0],
        radius: 0.0,
        clip: [0.0, 0.0, 200.0, 200.0],
        opacity: 1.0,
        cutouts: vec![[39.5, 39.5, 39.0]],
    };
    let region = build_elements_region(&[fillet], true, 2.0, (100, 100));
    let rects = build_blur_region_rects(&region);
    assert!(!rects.is_empty());
    for &r in &rects {
        assert!(
            !rect_touches_disc(r, 19.75, 19.75, 19.5),
            "rect {r:?} leaked inside scaled cutout disc"
        );
    }
}