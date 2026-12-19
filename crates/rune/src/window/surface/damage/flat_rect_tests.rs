//! Unit tests for opaque `Kind::Rect` symmetric-difference damage: horizontal `panel` slides
//! (`dx = -12 px`), vertical resizes, circular and Apple-continuous corner-radius margin safety,
//! same-length fast-path vs general multiset parity, and strict fail-closed rejection for
//! translucent, bordered, feathered, faded, slanted, recolored, and unsafe-layer rects.

use bytemuck::Zeroable;

use super::*;
use crate::render::{
    CONTINUOUS_K, KIND_GLYPH, KIND_RECT, LayerSpec, NO_CLIP, pack_clip_radii, pack_fade,
};

fn solid_rect(x: f32, y: f32, w: f32, h: f32, radii: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, w, h],
        radii,
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn glyph(x: f32, y: f32, tag: f32) -> Instance {
    Instance {
        rect: [x, y, 8.0, 14.0],
        fill: [tag, 0.85, 0.9, 1.0],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn rects_overlap(a: [u32; 4], b: [u32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

fn rect_list_covers_point(rects: &[[u32; 4]], x: u32, y: u32) -> bool {
    rects.iter().any(|&r| x >= r[0] && x < r[2] && y >= r[1] && y < r[3])
}

fn present_to_u32(present: &[[i32; 4]]) -> Vec<[u32; 4]> {
    present
        .iter()
        .map(|r| [r[0] as u32, r[1] as u32, r[2] as u32, r[3] as u32])
        .collect()
}

#[test]
fn horizontal_panel_slide_emits_thin_exterior_strips_and_matches_general_path() {
    let size = (1920u32, 1080u32);
    let clear = [0.08, 0.09, 0.11, 1.0];
    let bg = solid_rect(0.0, 0.0, 1920.0, 1080.0, [0.0; 4], clear);
    let fill = [0.12, 0.13, 0.16, 1.0];
    let chrome = glyph(16.0, 12.0, 1.0);
    let old_panel = solid_rect(252.0, 40.0, 1660.0, 1020.0, [10.0; 4], fill);
    let new_panel = solid_rect(240.0, 40.0, 1672.0, 1020.0, [10.0; 4], fill);

    let frame_a = vec![bg, old_panel, chrome];
    let frame_b = vec![bg, new_panel, chrome];

    // Same-length fast path and general multiset diff must agree identically with zero HashMap.
    let mut s_fast = Scratch::default();
    let mut s_gen = Scratch::default();
    let fast = changed(&frame_a, &frame_b, size, &mut s_fast);
    let general = changed_general(&frame_a, &frame_b, size, &mut s_gen);
    assert_eq!(fast, general, "fast path and general path must agree on resizing opaque panel");
    assert_eq!(s_fast.counts_capacity(), 0, "same-length fast path must stay HashMap-free");

    let mut dmg = Damage::default();
    let atlas = GlyphAtlas::default();
    assert!(matches!(
        dmg.plan_with(None, &frame_a, size, clear, 1, atlas, [0.0; 2], true, false),
        Plan::All(_),
    ));
    let plan = dmg.plan_with(Some(&frame_a), &frame_b, size, clear, 1, atlas, [0.0; 2], true, false);
    let Plan::Part { draw, present } = plan else {
        panic!("horizontal dx = -12 panel slide must stay on Plan::Part, got {plan:?}");
    };
    assert!(!draw.is_empty() && draw.len() <= RECTS);
    let u_rects = present_to_u32(&present);
    let dirty_px: u64 = u_rects.iter().map(|&r| area_u64(r)).sum();
    let viewport_px = u64::from(size.0) * u64::from(size.1);
    assert!(
        (dirty_px as f32) < 0.08 * viewport_px as f32,
        "resizing panel dirty area must be thin strips (< 8%), got {dirty_px} / {viewport_px} ({u_rects:?})",
    );

    // Deep interior `[264, 42, 1900, 1058]` must be completely untouched.
    let interior = [264u32, 42, 1900, 1058];
    for &r in &u_rects {
        assert!(
            !rects_overlap(r, interior),
            "dirty strip {r:?} must not intersect shared opaque panel interior {interior:?}",
        );
    }

    // Newly exposed left strip `[240..262]`, moved left corners, and right rounded corners must all be covered.
    for (x, y) in [(240, 500), (251, 500), (261, 42), (242, 42), (1905, 45), (1911, 1058)] {
        assert!(
            rect_list_covers_point(&u_rects, x, y),
            "expected moved edge/corner pixel ({x}, {y}) covered by {u_rects:?}",
        );
    }

    // Unequal-length stream (e.g. sidebar adds 20 rows while panel resizes) stays partial via gap pairing.
    let mut frame_c = vec![bg];
    for k in 0..20 {
        frame_c.push(glyph(12.0, 60.0 + k as f32 * 20.0, 10.0 + k as f32));
    }
    frame_c.push(new_panel);
    frame_c.push(chrome);
    let mut dmg_uneq = Damage::default();
    assert!(matches!(
        dmg_uneq.plan_with(None, &frame_a, size, clear, 1, atlas, [0.0; 2], true, false),
        Plan::All(_),
    ));
    let plan_uneq = dmg_uneq.plan_with(Some(&frame_a), &frame_c, size, clear, 1, atlas, [0.0; 2], true, false);
    let Plan::Part { present: p_uneq, .. } = plan_uneq else {
        panic!("unequal-length sidebar mount + panel resize must stay on Plan::Part, got {plan_uneq:?}");
    };
    for r in present_to_u32(&p_uneq) {
        assert!(
            !rects_overlap(r, interior),
            "unequal-length gap pairing must keep panel interior {interior:?} clean, got {r:?}",
        );
    }
}

#[test]
fn vertical_resize_corner_radius_margin_safety_and_medium_fast_diff_parity() {
    let size = (1200u32, 900u32);
    let clear = [0.05, 0.05, 0.06, 1.0];
    let fill = [0.16, 0.18, 0.22, 1.0];
    let atlas = GlyphAtlas::default();

    // Test both circular (`+16`) and Apple continuous (`-16`) corner radii on vertical growth.
    for radius in [16.0f32, -16.0f32] {
        let old_card = solid_rect(100.0, 40.0, 1000.0, 640.0, [radius; 4], fill);
        let new_card = solid_rect(100.0, 40.0, 1000.0, 668.0, [radius; 4], fill);
        let a = vec![old_card];
        let b = vec![new_card];

        let mut dmg = Damage::default();
        assert!(matches!(dmg.plan_with(None, &a, size, clear, 1, atlas, [0.0; 2], true, false), Plan::All(_)));
        let plan = dmg.plan_with(Some(&a), &b, size, clear, 1, atlas, [0.0; 2], true, false);
        let Plan::Part { present, .. } = plan else {
            panic!("vertical resize (radius={radius}) must stay on Plan::Part, got {plan:?}");
        };
        let u_rects = present_to_u32(&present);
        let dirty_px: u64 = u_rects.iter().map(|&r| area_u64(r)).sum();
        assert!(
            (dirty_px as f32) < 0.15 * (u64::from(size.0) * u64::from(size.1)) as f32,
            "vertical resize dirty area too large for radius={radius}: {dirty_px} ({u_rects:?})",
        );

        // Corner arc pixels (including full continuous-corner extent `CONTINUOUS_K * 16`) at both
        // old bottom (`y = 680`) and new bottom (`y = 708`) must be covered.
        let reach = if radius < 0.0 {
            (CONTINUOUS_K * (-radius)).ceil() as u32
        } else {
            radius.ceil() as u32
        };
        // Deep interior well clear of corner reach must stay clean.
        let deep = [100 + reach + 4, 40 + reach + 4, 1100 - reach - 4, 680 - reach - 4];
        for &r in &u_rects {
            assert!(
                !rects_overlap(r, deep),
                "radius={radius}: dirty rect {r:?} overlapped deep interior {deep:?}",
            );
        }
        // Check bottom-left and bottom-right corner arc pixels near old and new bottom edges.
        assert!(rect_list_covers_point(&u_rects, 100 + reach - 1, 679));
        assert!(rect_list_covers_point(&u_rects, 1099 - reach + 1, 707));
        assert!(rect_list_covers_point(&u_rects, 600, 695));
    }

    // > FAST_STACK_MAX (24 simultaneous glyph changes + resizing panel) exercises the sorted
    // fast_old/fast_new path and must match `changed_general` identically.
    let mut med_a = Vec::new();
    let mut med_b = Vec::new();
    for k in 0..24 {
        med_a.push(glyph(10.0, 50.0 + k as f32 * 18.0, 1.0 + k as f32));
        med_b.push(glyph(10.0, 50.0 + k as f32 * 18.0, 100.0 + k as f32));
    }
    med_a.push(solid_rect(120.0, 40.0, 1040.0, 820.0, [10.0; 4], fill));
    med_b.push(solid_rect(108.0, 40.0, 1052.0, 820.0, [10.0; 4], fill));
    let mut s_fast = Scratch::default();
    let mut s_gen = Scratch::default();
    let fast = changed(&med_a, &med_b, size, &mut s_fast);
    let general = changed_general(&med_a, &med_b, size, &mut s_gen);
    assert_eq!(fast, general, "medium (>16 diffs) fast path must match general path with resizing panel");
    assert_eq!(s_fast.counts_capacity(), 0);
    let Area::Rects(ref med_rects) = fast else {
        panic!("expected Area::Rects for medium panel resize, got {fast:?}");
    };
    let med_interior = [140u32, 60, 1140, 840];
    assert!(
        med_rects.iter().all(|&r| !rects_overlap(r, med_interior)),
        "medium panel resize must keep interior clean: {med_rects:?}",
    );
}

#[test]
fn translucent_bordered_feathered_faded_slanted_and_recolored_rects_fail_closed() {
    let size = (1920u32, 1080u32);
    let clear = [0.05, 0.05, 0.05, 1.0];
    let atlas = GlyphAtlas::default();
    let base_fill = [0.15, 0.16, 0.2, 1.0];

    let check_fails_closed = |label: &str, old: Vec<Instance>, new: Vec<Instance>| {
        let mut dmg = Damage::default();
        assert!(matches!(
            dmg.plan_with(None, &old, size, clear, 1, atlas, [0.0; 2], true, false),
            Plan::All(_),
        ));
        let plan = dmg.plan_with(Some(&old), &new, size, clear, 1, atlas, [0.0; 2], true, false);
        assert!(
            matches!(plan, Plan::All("most of it changed")),
            "{label}: expected fail-closed Plan::All(\"most of it changed\"), got {plan:?}",
        );
    };

    fn make_pair(
        base_fill: [f32; 4],
        mut tweak: impl FnMut(&mut Instance, &mut Instance),
    ) -> (Vec<Instance>, Vec<Instance>) {
        let mut o = solid_rect(252.0, 40.0, 1660.0, 1020.0, [10.0; 4], base_fill);
        let mut n = solid_rect(240.0, 40.0, 1672.0, 1020.0, [10.0; 4], base_fill);
        tweak(&mut o, &mut n);
        (vec![o], vec![n])
    }

    // 1. Translucent (`fill[3] < 1.0`).
    let (o, n) = make_pair(base_fill, |o, n| { o.fill[3] = 0.95; n.fill[3] = 0.95; });
    check_fails_closed("translucent alpha < 1", o, n);

    // 2. Over-unity alpha (`fill[3] > 1.0`).
    let (o, n) = make_pair(base_fill, |o, n| { o.fill[3] = 1.1; n.fill[3] = 1.1; });
    check_fails_closed("alpha > 1", o, n);

    // 3. Bordered (`params[0] > 0.0`).
    let (o, n) = make_pair(base_fill, |o, n| {
        o.params[0] = 1.0; n.params[0] = 1.0;
        o.border = [0.4, 0.4, 0.4, 1.0]; n.border = [0.4, 0.4, 0.4, 1.0];
    });
    check_fails_closed("bordered rect", o, n);

    // 4. Feathered / soft edge (`params[2] > 0.0`).
    let (o, n) = make_pair(base_fill, |o, n| { o.params[2] = 2.0; n.params[2] = 2.0; });
    check_fails_closed("soft-edged rect", o, n);

    // 5. Clip fade (`fade != [0; 4]`).
    let (o, n) = make_pair(base_fill, |o, n| {
        let clip = [0.0, 0.0, 1920.0, 1080.0];
        o.clip = clip; n.clip = clip;
        let fade = pack_fade([0.0, 16.0, 0.0, 0.0], [0.0; 4], clip);
        o.fade = fade; n.fade = fade;
    });
    check_fails_closed("clip-faded rect", o, n);

    // 6. Rounded clip (`fade[3] != 0`).
    let (o, n) = make_pair(base_fill, |o, n| {
        let clip = [0.0, 0.0, 1920.0, 1080.0];
        o.clip = clip; n.clip = clip;
        let r = pack_clip_radii(clip, [12.0; 4]);
        o.fade = [0, 0, 0, r]; n.fade = [0, 0, 0, r];
    });
    check_fails_closed("rounded-clip rect", o, n);

    // 7. Slanted rect (`uv[3] < 0.0`).
    let (o, n) = make_pair(base_fill, |o, n| {
        o.uv = [0.15, 0.0, 0.0, -1.0]; n.uv = [0.15, 0.0, 0.0, -1.0];
    });
    check_fails_closed("slanted rect", o, n);

    // 8. Recolored fill.
    let (o, n) = make_pair(base_fill, |_, n| { n.fill = [0.25, 0.16, 0.2, 1.0]; });
    check_fails_closed("recolored rect", o, n);

    // 9. Different clip bounds.
    let (o, n) = make_pair(base_fill, |o, n| {
        o.clip = [252.0, 40.0, 1912.0, 1060.0];
        n.clip = [240.0, 40.0, 1912.0, 1060.0];
    });
    check_fails_closed("changed clip bounds", o, n);

    // 10. Open non-in-place blurred `Kind::Layer` in prefix.
    let open = Instance::begin_layer([0.0, 0.0, 1920.0, 1080.0], NO_CLIP, LayerSpec { blur: 4.0, ..Default::default() });
    let close = Instance::end_layer();
    let o = vec![open, solid_rect(252.0, 40.0, 1660.0, 1020.0, [10.0; 4], base_fill), close];
    let n = vec![open, solid_rect(240.0, 40.0, 1672.0, 1020.0, [10.0; 4], base_fill), close];
    check_fails_closed("open blurred prefix layer", o, n);
}

#[test]
fn changed_button_inside_resizing_panel_still_marks_button_dirty() {
    let size = (1920u32, 1080u32);
    let clear = [0.06, 0.07, 0.09, 1.0];
    let panel_fill = [0.12, 0.13, 0.16, 1.0];
    let atlas = GlyphAtlas::default();

    let old_panel = solid_rect(252.0, 40.0, 1660.0, 1020.0, [10.0; 4], panel_fill);
    let new_panel = solid_rect(240.0, 40.0, 1672.0, 1020.0, [10.0; 4], panel_fill);
    let old_btn = solid_rect(700.0, 400.0, 120.0, 36.0, [6.0; 4], [0.2, 0.3, 0.8, 1.0]);
    let new_btn = solid_rect(700.0, 400.0, 120.0, 36.0, [6.0; 4], [0.8, 0.3, 0.2, 1.0]);

    let frame_a = vec![old_panel, old_btn];
    let frame_b = vec![new_panel, new_btn];

    let mut dmg = Damage::default();
    assert!(matches!(dmg.plan_with(None, &frame_a, size, clear, 1, atlas, [0.0; 2], true, false), Plan::All(_)));
    let plan = dmg.plan_with(Some(&frame_a), &frame_b, size, clear, 1, atlas, [0.0; 2], true, false);
    let Plan::Part { present, .. } = plan else {
        panic!("resizing panel + interior button change must stay on Plan::Part, got {plan:?}");
    };
    let u_rects = present_to_u32(&present);
    assert!(
        rect_list_covers_point(&u_rects, 760, 418),
        "changed button inside panel must still be covered by dirty rects: {u_rects:?}",
    );
    // Distant untouched area of the panel interior must remain clean.
    assert!(
        !rect_list_covers_point(&u_rects, 1500, 800),
        "distant untouched interior must remain clean: {u_rects:?}",
    );
}

#[test]
fn swapped_order_overlapping_panels_dirty_shared_overlap_center() {
    let size = (1200u32, 900u32);
    let red_fill = [0.80, 0.15, 0.15, 1.0];
    let blue_fill = [0.15, 0.25, 0.85, 1.0];

    // Overlapping panels `[red, blue]` swap painter order to `[resized blue, resized red]`.
    // Shared overlap center `(600, 450)` changes from blue to red and MUST be marked dirty.
    let old_red = solid_rect(100.0, 100.0, 600.0, 600.0, [8.0; 4], red_fill);
    let old_blue = solid_rect(400.0, 200.0, 600.0, 600.0, [8.0; 4], blue_fill);
    let new_blue = solid_rect(388.0, 200.0, 612.0, 600.0, [8.0; 4], blue_fill);
    let new_red = solid_rect(88.0, 100.0, 612.0, 600.0, [8.0; 4], red_fill);

    let frame_a = vec![old_red, old_blue];
    let frame_b = vec![new_blue, new_red];

    let mut s_fast = Scratch::default();
    let mut s_gen = Scratch::default();
    let fast = changed(&frame_a, &frame_b, size, &mut s_fast);
    let general = changed_general(&frame_a, &frame_b, size, &mut s_gen);
    assert_eq!(fast, general, "swapped-order overlapping panels must match between fast and general diff");

    let Area::Rects(rects) = fast else {
        panic!("expected Area::Rects for swapped overlapping panels, got {fast:?}");
    };
    assert!(
        rect_list_covers_point(&rects, 550, 450),
        "shared overlap center (550, 450) changed from blue to red and must be covered: {rects:?}",
    );
    assert!(
        rect_list_covers_point(&rects, 650, 500),
        "shared overlap region (650, 500) must be covered: {rects:?}",
    );
}

#[test]
fn unchanged_layer_markers_in_middle_slice_disable_flat_pairing_with_exact_parity() {
    let size = (1920u32, 1080u32);
    let clear = [0.05, 0.05, 0.06, 1.0];
    let fill = [0.14, 0.15, 0.19, 1.0];
    let atlas = GlyphAtlas::default();

    // Changed glyphs at both ends keep `start == 0, end == 0` so the unchanged blurred `Layer`
    // scope sits strictly inside the trimmed middle slice on a same-length frame.
    let blur_open = Instance::begin_layer(
        [0.0, 0.0, 1920.0, 1080.0],
        NO_CLIP,
        LayerSpec { blur: 4.0, ..Default::default() },
    );
    let close = Instance::end_layer();
    let frame_a = vec![
        glyph(4.0, 4.0, 1.0),
        blur_open,
        solid_rect(252.0, 40.0, 1660.0, 1020.0, [10.0; 4], fill),
        close,
        glyph(1900.0, 4.0, 2.0),
    ];
    let frame_b = vec![
        glyph(4.0, 4.0, 3.0),
        blur_open,
        solid_rect(240.0, 40.0, 1672.0, 1020.0, [10.0; 4], fill),
        close,
        glyph(1900.0, 4.0, 4.0),
    ];

    let mut s_fast = Scratch::default();
    let mut s_gen = Scratch::default();
    let fast = changed(&frame_a, &frame_b, size, &mut s_fast);
    let general = changed_general(&frame_a, &frame_b, size, &mut s_gen);
    assert_eq!(
        fast, general,
        "unchanged blurred layer inside middle slice must produce identical fast and general diff",
    );

    let mut dmg = Damage::default();
    let _ = dmg.plan_with(None, &frame_a, size, clear, 1, atlas, [0.0; 2], true, false);
    let plan = dmg.plan_with(Some(&frame_a), &frame_b, size, clear, 1, atlas, [0.0; 2], true, false);
    assert!(
        matches!(plan, Plan::All("most of it changed")),
        "resizing panel inside unchanged blurred middle layer must fail closed, got {plan:?}",
    );
}

#[test]
fn duplicate_rect_crossing_sibling_dirties_shared_overlap() {
    let size = (1920u32, 1080u32);
    let red_fill = [0.85, 0.22, 0.22, 1.0];
    let blue_fill = [0.22, 0.38, 0.85, 1.0];

    let red = solid_rect(400.0, 220.0, 500.0, 420.0, [0.0; 4], red_fill);
    let red_resized = solid_rect(380.0, 220.0, 520.0, 420.0, [0.0; 4], red_fill);
    let blue = solid_rect(500.0, 280.0, 500.0, 420.0, [0.0; 4], blue_fill);
    let anchor = glyph(20.0, 20.0, 7.0);

    // Byte-identical `red` appears twice in `frame_a`: first resizes, second crosses `blue`.
    // Both fast and general diff must dirty the `red ∩ blue` overlap center `(650, 450)`.
    let frame_a = vec![red, anchor, red, blue];
    let frame_b = vec![red_resized, anchor, blue, red];

    let mut s_fast = Scratch::default();
    let mut s_gen = Scratch::default();
    let fast_area = changed(&frame_a, &frame_b, size, &mut s_fast);
    let gen_area = changed_general(&frame_a, &frame_b, size, &mut s_gen);
    for (label, area) in [("fast", fast_area), ("general", gen_area)] {
        match area {
            Area::Rects(r) => assert!(
                rect_list_covers_point(&r, 650, 450),
                "{label}: duplicate rect crossing sibling must cover overlap center (650, 450): {r:?}",
            ),
            Area::All | Area::Many => {}
        }
    }
}

#[test]
fn flat_rect_pairing_allows_balanced_unchanged_in_place_layers_and_fails_closed() {
    let size = (1920u32, 1080u32);
    let clear = [0.05, 0.05, 0.06, 1.0];
    let fill = [0.14, 0.15, 0.19, 1.0];
    let atlas = GlyphAtlas::default();
    let old_panel = solid_rect(252.0, 40.0, 1660.0, 1020.0, [10.0; 4], fill);
    let new_panel = solid_rect(240.0, 40.0, 1672.0, 1020.0, [10.0; 4], fill);
    let close = Instance::end_layer();

    // 1. Balanced unchanged in-place Kind::Layer..Kind::LayerEnd preserves flat_rect pairing
    // with exact fast/general parity (same-length) and unequal-length gap pairing.
    let safe_open = Instance::begin_layer([0.0, 0.0, 1920.0, 1080.0], NO_CLIP, LayerSpec::default());
    let frame_a = vec![glyph(4.0, 4.0, 1.0), safe_open, old_panel, close, glyph(1900.0, 4.0, 2.0)];
    let frame_b = vec![glyph(4.0, 4.0, 3.0), safe_open, new_panel, close, glyph(1900.0, 4.0, 4.0)];
    let (mut s_fast, mut s_gen) = (Scratch::default(), Scratch::default());
    let fast = changed(&frame_a, &frame_b, size, &mut s_fast);
    let general = changed_general(&frame_a, &frame_b, size, &mut s_gen);
    assert_eq!(fast, general, "balanced unchanged in-place layer must match between fast and general diff");
    assert_eq!(s_fast.counts_capacity(), 0, "same-length fast path must stay HashMap-free");
    let mut dmg = Damage::default();
    let _ = dmg.plan_with(None, &frame_a, size, clear, 1, atlas, [0.0; 2], true, false);
    let Plan::Part { present, .. } = dmg.plan_with(Some(&frame_a), &frame_b, size, clear, 1, atlas, [0.0; 2], true, false) else {
        panic!("resizing panel inside balanced unchanged in-place layer must stay Plan::Part");
    };
    let u_rects = present_to_u32(&present);
    let dirty_px: u64 = u_rects.iter().map(|&r| area_u64(r)).sum();
    assert!((dirty_px as f32) < 0.08 * (1920.0 * 1080.0), "expected thin strips, got {dirty_px} px ({u_rects:?})");
    let interior = [264u32, 42, 1900, 1058];
    assert!(u_rects.iter().all(|&r| !rects_overlap(r, interior)), "interior overlapped: {u_rects:?}");
    let frame_uneq = vec![glyph(4.0, 4.0, 3.0), glyph(20.0, 4.0, 9.0), safe_open, new_panel, close, glyph(1900.0, 4.0, 4.0)];
    let mut dmg_uneq = Damage::default();
    let _ = dmg_uneq.plan_with(None, &frame_a, size, clear, 1, atlas, [0.0; 2], true, false);
    assert!(matches!(dmg_uneq.plan_with(Some(&frame_a), &frame_uneq, size, clear, 1, atlas, [0.0; 2], true, false), Plan::Part { .. }));

    // 2. Fail closed on opacity < 1.0, blur > 0.0, clip_radius > 0.0, and changed layer clip rect.
    let fail_cases = [
        ("opacity < 1.0", Instance::begin_layer([0.0, 0.0, 1920.0, 1080.0], NO_CLIP, LayerSpec { opacity: 0.8, ..Default::default() }), None),
        ("blur > 0.0", Instance::begin_layer([0.0, 0.0, 1920.0, 1080.0], NO_CLIP, LayerSpec { blur: 4.0, ..Default::default() }), None),
        ("clip_radius > 0.0", Instance::begin_layer([0.0, 0.0, 1920.0, 1080.0], [0.0, 0.0, 1920.0, 1080.0], LayerSpec { clip_radius: 12.0, ..Default::default() }), None),
        (
            "changed layer clip rect",
            Instance::begin_layer([0.0, 0.0, 1920.0, 1080.0], [200.0, 0.0, 1920.0, 1080.0], LayerSpec::default()),
            Some(Instance::begin_layer([0.0, 0.0, 1920.0, 1080.0], [180.0, 0.0, 1920.0, 1080.0], LayerSpec::default())),
        ),
    ];
    for (label, open_a, open_b) in fail_cases {
        let open_b = open_b.unwrap_or(open_a);
        let a = vec![glyph(4.0, 4.0, 1.0), open_a, old_panel, close, glyph(1900.0, 4.0, 2.0)];
        let b = vec![glyph(4.0, 4.0, 3.0), open_b, new_panel, close, glyph(1900.0, 4.0, 4.0)];
        let (mut sf, mut sg) = (Scratch::default(), Scratch::default());
        assert_eq!(changed(&a, &b, size, &mut sf), changed_general(&a, &b, size, &mut sg), "{label}: fast/general parity");
        let mut d = Damage::default();
        let _ = d.plan_with(None, &a, size, clear, 1, atlas, [0.0; 2], true, false);
        let plan = d.plan_with(Some(&a), &b, size, clear, 1, atlas, [0.0; 2], true, false);
        assert!(matches!(plan, Plan::All("most of it changed")), "{label}: must fail closed, got {plan:?}");
    }
}

#[test]
fn duplicate_rect_across_unchanged_layer_keeps_exact_fast_general_parity() {
    let size = (1920u32, 1080u32);
    let fill = [0.14, 0.15, 0.19, 1.0];
    let a = solid_rect(252.0, 40.0, 1660.0, 1020.0, [10.0; 4], fill);
    let b = solid_rect(240.0, 40.0, 1672.0, 1020.0, [10.0; 4], fill);
    let layer = Instance::begin_layer([0.0, 0.0, 1920.0, 1080.0], NO_CLIP, LayerSpec::default());
    let end = Instance::end_layer();
    let g = glyph(1900.0, 4.0, 1.0);
    let h = glyph(1900.0, 4.0, 2.0);

    // `[A, Layer, A, End, G] -> [B, Layer, A, End, H]` and its mirror: unchanged duplicate `A`
    // inside the layer disqualifies `A` from flat_rect pairing identically on both paths.
    let x = glyph(32.0, 4.0, 9.0);
    let j = glyph(64.0, 4.0, 11.0);
    for (label, old_frame, new_frame) in [
        ("old duplicate", vec![a, layer, a, end, g], vec![b, layer, a, end, h]),
        ("new duplicate", vec![b, layer, a, end, g], vec![a, layer, a, end, h]),
        // Positionally unchanged `X` at index 1 splits fast runs even when another `X` changes at index 4.
        ("positional split", vec![a, x, g, layer, x, end], vec![h, x, b, layer, j, end]),
    ] {
        let (mut sf, mut sg) = (Scratch::default(), Scratch::default());
        let fast = changed(&old_frame, &new_frame, size, &mut sf);
        let general = changed_general(&old_frame, &new_frame, size, &mut sg);
        assert_eq!(fast, general, "{label}: fast and general diff must match identically");
        assert_eq!(sf.counts_capacity(), 0, "{label}: fast path must stay HashMap-free");
    }
}

#[test]
fn pre_many_top_k_flat_rect_extraction_and_tight_glyph_clusters_localize_damage() {
    let size = (1920u32, 1080u32);
    let viewport_px = u64::from(size.0) * u64::from(size.1);
    let clear = [0.06, 0.07, 0.09, 1.0];
    let fill = [0.14, 0.15, 0.19, 1.0];
    let atlas = GlyphAtlas::default();
    let old_panel = solid_rect(252.0, 40.0, 1600.0, 1000.0, [10.0; 4], fill);
    let new_panel = solid_rect(240.0, 40.0, 1612.0, 1000.0, [10.0; 4], fill);

    // 1. > MANY (1,100) shifted glyphs inside a resizing 1600x1000 opaque panel stay localized
    //    (`Area::Rects`, well below `MOST`) via pre-`MANY` top-K `flat_rect` extraction.
    let mut frame_a = vec![old_panel];
    let mut frame_b = vec![new_panel];
    for i in 0..1_100usize {
        let x = 280.0 + (i % 40) as f32 * 10.0;
        let y = 80.0 + (i / 40) as f32 * 28.0;
        frame_a.push(glyph(x, y, i as f32));
        frame_b.push(glyph(x - 12.0, y, i as f32));
    }
    let mut s = Scratch::default();
    let Area::Rects(rects) = changed(&frame_a, &frame_b, size, &mut s) else {
        panic!("resizing 1600x1000 opaque panel with > MANY shifted glyphs must stay Area::Rects");
    };
    let dirty_px: u64 = rects.iter().map(|&r| area_u64(r)).sum();
    assert!(
        (dirty_px as f32) < 0.35 * viewport_px as f32,
        "localized dirty area must stay well below MOST, got {dirty_px} / {viewport_px} ({rects:?})",
    );
    let untouched_right = [750u32, 80, 1820, 1000];
    assert!(
        rects.iter().all(|&r| !rects_overlap(r, untouched_right)),
        "untouched panel interior {untouched_right:?} must stay clean: {rects:?}",
    );
    let mut dmg = Damage::default();
    let _ = dmg.plan_with(None, &frame_a, size, clear, 1, atlas, [0.0; 2], true, false);
    assert!(
        matches!(
            dmg.plan_with(Some(&frame_a), &frame_b, size, clear, 1, atlas, [0.0; 2], true, false),
            Plan::Part { .. }
        ),
        "Damage::plan_with must stay Plan::Part for > MANY shifted glyphs + resizing panel"
    );

    // 2. Tight small-area glyph-only > MANY updates across two disjoint text pockets stay
    //    clustered (`Area::Rects`) instead of falling back to a single window-spanning box.
    let mut g_old = Vec::with_capacity(1_100);
    let mut g_new = Vec::with_capacity(1_100);
    for i in 0..550usize {
        let x = 40.0 + (i % 25) as f32 * 9.0;
        let y = 40.0 + (i / 25) as f32 * 10.0;
        g_old.push(glyph(x, y, i as f32));
        g_new.push(glyph(x, y, 5000.0 + i as f32));
    }
    for i in 0..550usize {
        let x = 1520.0 + (i % 25) as f32 * 9.0;
        let y = 800.0 + (i / 25) as f32 * 8.0;
        g_old.push(glyph(x, y, 1000.0 + i as f32));
        g_new.push(glyph(x, y, 6000.0 + i as f32));
    }
    let Area::Rects(g_rects) = changed(&g_old, &g_new, size, &mut s) else {
        panic!("tight disjoint > MANY glyph pockets must cluster into Area::Rects");
    };
    let g_area: u64 = g_rects.iter().map(|&r| area_u64(r)).sum();
    assert!(
        (g_area as f32) < 0.15 * viewport_px as f32,
        "tight glyph pockets must stay localized, got {g_area} / {viewport_px} ({g_rects:?})",
    );

    // 3. Fail closed on swapped panel order, blurred enclosing layer, and translucent panel.
    let fill_b = [0.22, 0.16, 0.18, 1.0];
    let old_b = solid_rect(252.0, 40.0, 1600.0, 1000.0, [0.0; 4], fill_b);
    let new_b = solid_rect(240.0, 40.0, 1612.0, 1000.0, [0.0; 4], fill_b);
    let mut swap_a = vec![old_panel, old_b];
    let mut swap_b = vec![new_b, new_panel];
    swap_a.extend_from_slice(&frame_a[1..]);
    swap_b.extend_from_slice(&frame_b[1..]);
    assert_eq!(
        changed(&swap_a, &swap_b, size, &mut s),
        Area::Many,
        "swapped large panels must fail closed to Area::Many"
    );

    let blur_open = Instance::begin_layer(
        [0.0, 0.0, 1920.0, 1080.0],
        NO_CLIP,
        LayerSpec { blur: 4.0, ..Default::default() },
    );
    let mut blur_a = vec![blur_open];
    blur_a.extend_from_slice(&frame_a);
    blur_a.push(Instance::end_layer());
    let mut blur_b = vec![blur_open];
    blur_b.extend_from_slice(&frame_b);
    blur_b.push(Instance::end_layer());
    assert_eq!(
        changed(&blur_a, &blur_b, size, &mut s),
        Area::All,
        "blurred enclosing layer must fail closed to Area::All"
    );

    let alpha_fill = [0.14, 0.15, 0.19, 0.85];
    let mut alpha_a = vec![solid_rect(252.0, 40.0, 1600.0, 1000.0, [10.0; 4], alpha_fill)];
    let mut alpha_b = vec![solid_rect(240.0, 40.0, 1612.0, 1000.0, [10.0; 4], alpha_fill)];
    alpha_a.extend_from_slice(&frame_a[1..]);
    alpha_b.extend_from_slice(&frame_b[1..]);
    assert_eq!(
        changed(&alpha_a, &alpha_b, size, &mut s),
        Area::Many,
        "translucent resizing panel must fail closed to Area::Many"
    );
}

#[test]
fn lazy_absent_outside_diffs_rejects_duplicates_and_picks_runner_up() {
    let size = (1920u32, 1080u32);
    let fill = [0.14, 0.15, 0.19, 1.0];
    let old_panel = solid_rect(100.0, 100.0, 1000.0, 800.0, [0.0; 4], fill);
    let dup_better = solid_rect(105.0, 100.0, 995.0, 800.0, [0.0; 4], fill);
    let runner_up = solid_rect(150.0, 100.0, 950.0, 800.0, [0.0; 4], fill);
    let g0 = glyph(4.0, 4.0, 1.0);
    let g_tail_a = glyph(1900.0, 4.0, 2.0);
    let g_tail_b = glyph(1900.0, 4.0, 3.0);
    let anchor = glyph(20.0, 4.0, 9.0);

    // Higher-overlap `new` candidate `dup_better` appears unchanged outside `diffs` (index 3),
    // so both slot orderings must reject it and still pair `old_panel` with `runner_up`.
    for (label, old_frame, new_frame, expected_pair) in [
        (
            "duplicate new before runner-up",
            vec![old_panel, g0, anchor, dup_better, g_tail_a],
            vec![dup_better, runner_up, anchor, dup_better, g_tail_b],
            (0usize, 1usize),
        ),
        (
            "runner-up before duplicate new",
            vec![old_panel, g0, anchor, dup_better, g_tail_a],
            vec![runner_up, dup_better, anchor, dup_better, g_tail_b],
            (0usize, 0usize),
        ),
    ] {
        let (mut sf, mut sg) = (Scratch::default(), Scratch::default());
        let fast = changed(&old_frame, &new_frame, size, &mut sf);
        let general = changed_general(&old_frame, &new_frame, size, &mut sg);
        assert_eq!(fast, general, "{label}: fast/general parity");
        assert_eq!(sf.counts_capacity(), 0, "{label}: fast path must stay HashMap-free");
        assert_eq!(sf.sym_pairs.len(), 1, "{label}: expected runner-up pair");
        assert_eq!((sf.sym_pairs[0].old_idx, sf.sym_pairs[0].new_idx), expected_pair, "{label}");
        assert_eq!(
            (sg.sym_pairs[0].old_idx, sg.sym_pairs[0].new_idx),
            expected_pair,
            "{label}: general"
        );
    }

    // Duplicate `old` candidate is skipped without consuming `new_panel`, so the runner-up `old`
    // rect still pairs with `new_panel`.
    let valid_old = solid_rect(120.0, 100.0, 980.0, 800.0, [0.0; 4], fill);
    let new_panel = solid_rect(140.0, 100.0, 960.0, 800.0, [0.0; 4], fill);
    let old_dup_old = vec![old_panel, valid_old, anchor, old_panel, g_tail_a];
    let new_dup_old = vec![new_panel, g0, anchor, old_panel, g_tail_b];
    let (mut sf, mut sg) = (Scratch::default(), Scratch::default());
    assert_eq!(
        changed(&old_dup_old, &new_dup_old, size, &mut sf),
        changed_general(&old_dup_old, &new_dup_old, size, &mut sg),
        "duplicate old candidate must skip without consuming new_panel"
    );
    assert_eq!(sf.counts_capacity(), 0);
    assert_eq!(sf.sym_pairs.len(), 1);
    assert_eq!((sf.sym_pairs[0].old_idx, sf.sym_pairs[0].new_idx), (1, 0));

    // A 17-rect contiguous run (> `MAX_RUN_CANDIDATES`, and `m = 18 > FAST_STACK_MAX`) whose
    // first candidate is duplicated outside `diffs` must compact and still admit slot 16 to match
    // `changed_general` without allocating `Scratch::old` or `Scratch::new`.
    let mut ov_old = Vec::with_capacity(20);
    let mut ov_new = Vec::with_capacity(20);
    ov_old.push(old_panel);
    ov_new.push(glyph(10.0, 50.0, 10.0));
    for k in 1..16usize {
        let cf = [0.2 + k as f32 * 0.03, 0.3, 0.4, 1.0];
        ov_old.push(solid_rect(20.0, 50.0 + k as f32 * 20.0, 30.0, 12.0, [0.0; 4], cf));
        ov_new.push(glyph(10.0, 50.0 + k as f32 * 20.0, 10.0 + k as f32));
    }
    ov_old.push(valid_old);
    ov_new.push(new_panel);
    ov_old.push(anchor);
    ov_new.push(anchor);
    ov_old.push(old_panel);
    ov_new.push(old_panel);
    ov_old.push(g_tail_a);
    ov_new.push(g_tail_b);
    let (mut sf_ov, mut sg_ov) = (Scratch::default(), Scratch::default());
    assert_eq!(
        changed(&ov_old, &ov_new, size, &mut sf_ov),
        changed_general(&ov_old, &ov_new, size, &mut sg_ov),
        "overflow run with duplicated first candidate must match changed_general"
    );
    assert_eq!((sf_ov.counts_capacity(), sf_ov.old.capacity(), sf_ov.new.capacity()), (0, 0, 0));
    assert_eq!(sf_ov.sym_pairs.len(), 1);
    assert_eq!((sf_ov.sym_pairs[0].old_idx, sf_ov.sym_pairs[0].new_idx), (16, 16));
}

#[test]
fn count_entry_seen_sides_matches_hash_slices_for_duplicate_net_one() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<diff::CountEntry>(), 16);

    let size = (1920u32, 1080u32);
    let fill = [0.2, 0.35, 0.6, 1.0];
    let a = solid_rect(100.0, 100.0, 800.0, 600.0, [0.0; 4], fill);
    let b = solid_rect(120.0, 100.0, 780.0, 600.0, [0.0; 4], fill);
    let c = solid_rect(140.0, 100.0, 760.0, 600.0, [0.0; 4], fill);
    let anchor = glyph(10.0, 10.0, 1.0);
    let extra = glyph(10.0, 30.0, 2.0);

    let assert_seen_matches = |s: &Scratch, label: &str| {
        for (&h, &entry) in &s.counts {
            assert_eq!(entry.seen_old, s.old.contains(&h), "{label}: seen_old mismatch");
            assert_eq!(entry.seen_new, s.new.contains(&h), "{label}: seen_new mismatch");
        }
    };

    // Twice in `old`, once in `new` (`net == 1`, both sides seen): must not pair as unique-to-`old`.
    let mut s = Scratch::default();
    let _ = changed_general(&[a, a, anchor, extra], &[b, anchor, a], size, &mut s);
    assert_seen_matches(&s, "2-old-1-new");
    let ea = s.counts[&diff::hash(&a)];
    assert_eq!((ea.net, ea.seen_old, ea.seen_new), (1, true, true));
    let eb = s.counts[&diff::hash(&b)];
    assert_eq!((eb.net, eb.seen_old, eb.seen_new), (-1, false, true));
    assert!(s.sym_pairs.is_empty(), "2-old-1-new rect must not pair");

    // Once in `old`, twice in `new` (`net == -1`, both sides seen): must not pair as unique-to-`new`.
    let _ = changed_general(&[a, anchor, b], &[b, b, anchor, extra], size, &mut s);
    assert_seen_matches(&s, "1-old-2-new");
    let ea = s.counts[&diff::hash(&a)];
    assert_eq!((ea.net, ea.seen_old, ea.seen_new), (1, true, false));
    let eb = s.counts[&diff::hash(&b)];
    assert_eq!((eb.net, eb.seen_old, eb.seen_new), (-1, true, true));
    assert!(s.sym_pairs.is_empty(), "1-old-2-new rect must not pair");

    // Interleaved streaming insertion: `new[0] = b` is inserted before `old` reaches `b` past the
    // initial `MANY + 1` lookahead window, then `b` appears twice in `old` (`net == 1`).
    let mut inter_old = Vec::with_capacity(MANY + 4);
    let mut inter_new = Vec::with_capacity(MANY + 4);
    inter_new.push(b);
    for k in 0..=MANY {
        let g = glyph(20.0 + (k % 64) as f32 * 8.0, 20.0 + (k / 64) as f32 * 10.0, 100.0 + k as f32);
        inter_old.push(g);
        inter_new.push(g);
    }
    inter_old.push(b);
    inter_old.push(b);
    inter_old.push(glyph(1900.0, 10.0, 9999.0));
    inter_new.push(c);
    inter_new.push(glyph(1900.0, 20.0, 9998.0));
    let _ = changed_general(&inter_old, &inter_new, size, &mut s);
    assert_seen_matches(&s, "interleaved-new-before-2-old");
    let eb = s.counts[&diff::hash(&b)];
    assert_eq!((eb.net, eb.seen_old, eb.seen_new), (1, true, true));
    assert!(s.sym_pairs.is_empty(), "interleaved 2-old-1-new rect must not pair with c");
}