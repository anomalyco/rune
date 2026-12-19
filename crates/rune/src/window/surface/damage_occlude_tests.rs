//! Tests for static opaque suffix-occluder damage narrowing (`#4989`): moving background content
//! (such as a flinging grid) under a static opaque modal/sheet stays on `Plan::Part` covering
//! only the exposed strips around the overlay, while translucent overlays, backdrop blurs,
//! effects, unbalanced layers, and in-place atlas overwrites stay conservative.

use bytemuck::Zeroable;

use super::*;
use crate::render::{KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_GLYPH, KIND_IMAGE, KIND_RECT, LayerSpec, NO_CLIP};

fn rect(x: f32, y: f32, w: f32, h: f32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn rounded_rect(x: f32, y: f32, w: f32, h: f32, radii: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance { radii, ..rect(x, y, w, h, fill) }
}

fn glyph(x: f32, y: f32, tag: f32) -> Instance {
    Instance {
        rect: [x, y, 8.0, 12.0],
        fill: [tag, 0.9, 0.9, 1.0],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn image_tile(x: f32, y: f32, w: f32, h: f32, tag: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [0.0, KIND_IMAGE, 1.0, 1.0],
        uv: [tag, 0.0, 64.0, 64.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn build_scene(grid_dy: f32, grid_tiles: usize, card: Instance, sheet_glyphs: usize) -> Vec<Instance> {
    let mut out = Vec::with_capacity(grid_tiles + 2 + sheet_glyphs);
    // Background flinging photo grid spanning the full 1220x2712 phone viewport.
    for i in 0..grid_tiles {
        let col = (i % 2) as f32;
        let row = (i / 2) as f32;
        let x = 16.0 + col * 600.0;
        let y = (row * 340.0 + grid_dy).rem_euclid(2712.0);
        out.push(image_tile(x, y, 588.0, 320.0, i as f32));
    }
    // Full-screen translucent scrim, static settings card, and interior settings text glyphs.
    out.push(rect(0.0, 0.0, 1220.0, 2712.0, [0.0, 0.0, 0.0, 0.45]));
    out.push(card);
    for g in 0..sheet_glyphs {
        let gx = card.rect[0] + 48.0 + (g % 32) as f32 * 24.0;
        let gy = card.rect[1] + 64.0 + (g / 32) as f32 * 28.0;
        out.push(glyph(gx, gy, g as f32));
    }
    out
}

fn rects_overlap(a: [u32; 4], b: [u32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

#[test]
fn static_opaque_sheet_keeps_flinging_grid_on_partial_damage_and_excludes_sheet_interior() {
    let size = (1220u32, 2712u32);
    // Full-width bottom sheet covering bottom 72% with rounded top corners (radius 28.8 px).
    let sheet = rounded_rect(0.0, 760.0, 1220.0, 1952.0, [28.8, 28.8, 0.0, 0.0], [0.12, 0.13, 0.16, 1.0]);
    let frame_a = build_scene(0.0, 16, sheet, 320);
    let frame_b = build_scene(48.0, 16, sheet, 320);

    // Same-length fast diff and general multiset diff must agree byte-for-byte.
    let mut s_fast = Scratch::default();
    let mut s_gen = Scratch::default();
    let fast = changed(&frame_a, &frame_b, size, &mut s_fast);
    let general = changed_general(&frame_a, &frame_b, size, &mut s_gen);
    assert_eq!(fast, general, "same-length fast path must match general path with suffix occluder");
    assert_eq!(s_fast.counts_capacity(), 0, "same-length fast path must stay HashMap-free");

    let mut dmg = Damage::default();
    let clear = [0.0, 0.0, 0.0, 1.0];
    let atlas = GlyphAtlas::default();
    assert!(matches!(dmg.plan_with(None, &frame_a, size, clear, 1, atlas, [0.0; 2], true, false), Plan::All(_)));
    let plan = dmg.plan_with(Some(&frame_a), &frame_b, size, clear, 1, atlas, [0.0; 2], true, false);
    let Plan::Part { draw, present } = plan else {
        panic!("flinging grid behind static opaque sheet must stay on Plan::Part, got {plan:?}");
    };
    assert!(!draw.is_empty() && draw.len() <= RECTS);
    let total_px: u64 = present.iter().map(|r| u64::from((r[2] - r[0]) as u32) * u64::from((r[3] - r[1]) as u32)).sum();
    assert!(
        (total_px as f32) < 0.35 * (u64::from(size.0) * u64::from(size.1)) as f32,
        "dirty area must exclude the static sheet interior (got {total_px} px, present={present:?})",
    );

    // Every interior text glyph of the static sheet must sit strictly outside every dirty rect.
    let interior_box = [48u32, 824, 1172, 2680];
    for r in &present {
        let rr = [r[0] as u32, r[1] as u32, r[2] as u32, r[3] as u32];
        assert!(
            !rects_overlap(rr, interior_box),
            "dirty rect {rr:?} must not intersect static sheet text interior {interior_box:?}",
        );
    }

    // Centered 912 px (380 pt) rounded settings card covering > 50% of viewport also narrows cleanly.
    let card = rounded_rect(154.0, 360.0, 912.0, 2000.0, [28.8; 4], [0.14, 0.15, 0.18, 1.0]);
    let card_a = build_scene(0.0, 16, card, 256);
    let card_b = build_scene(64.0, 16, card, 256);
    let mut card_dmg = Damage::default();
    assert!(matches!(card_dmg.plan_with(None, &card_a, size, clear, 1, atlas, [0.0; 2], true, false), Plan::All(_)));
    let card_plan = card_dmg.plan_with(Some(&card_a), &card_b, size, clear, 1, atlas, [0.0; 2], true, false);
    let Plan::Part { present: card_present, .. } = card_plan else {
        panic!("912 px static opaque card must narrow background fling to Plan::Part, got {card_plan:?}");
    };
    let card_interior = [160u32, 400, 1060, 2320];
    for r in &card_present {
        let rr = [r[0] as u32, r[1] as u32, r[2] as u32, r[3] as u32];
        assert!(!rects_overlap(rr, card_interior), "dirty rect {rr:?} overlapped card interior {card_interior:?}");
    }
}

#[test]
fn many_changed_and_reordered_background_behind_static_sheet_stays_partial() {
    let size = (1220u32, 2712u32);
    let sheet = rounded_rect(0.0, 760.0, 1220.0, 1952.0, [28.8, 28.8, 0.0, 0.0], [0.12, 0.13, 0.16, 1.0]);

    // > MANY length delta (virtual-list remount during fast fling) hits `middle_union` directly.
    let old_many = build_scene(0.0, 20, sheet, 200);
    let new_many = build_scene(80.0, MANY + 40, sheet, 200);
    let mut s = Scratch::default();
    let (area, why, _) = classify_changed(&old_many, &new_many, size, GlyphAtlas::default(), 0, &mut s);
    let Area::Rects(rects) = area else {
        panic!("> MANY background remount under static opaque sheet must stay partial, got ({area:?}, {why:?})");
    };
    assert!(!rects.is_empty() && rects.len() <= RECTS);
    let interior = [48u32, 824, 1172, 2680];
    assert!(rects.iter().all(|&r| !rects_overlap(r, interior)), "rects {rects:?} overlapped sheet interior");

    // Reordered middle slice behind a static sheet also narrows via `middle_union`.
    let mut old_re = build_scene(0.0, 16, sheet, 64);
    let mut new_re = old_re.clone();
    new_re[0..16].reverse();
    let (re_area, _, _) = classify_changed(&old_re, &new_re, size, GlyphAtlas::default(), 0, &mut s);
    let Area::Rects(re_rects) = re_area else {
        panic!("reordered background behind static sheet must narrow to Area::Rects, got {re_area:?}");
    };
    assert!(re_rects.iter().all(|&r| !rects_overlap(r, interior)));
    // Mutating the sheet itself removes it from the unchanged suffix -> falls back to whole.
    old_re.push(glyph(500.0, 1500.0, 1.0));
    new_re.push(glyph(500.0, 1500.0, 2.0));
    let (mut_area, _, _) = classify_changed(&old_re, &new_re, size, GlyphAtlas::default(), 0, &mut s);
    assert_eq!(mut_area, Area::All, "mutated suffix removes occluder and redraws whole");
}

#[test]
fn fullscreen_opaque_modal_collapses_hidden_background_fling_even_with_new_glyphs() {
    let size = (1220u32, 2712u32);
    // Slightly oversized opaque rect covers every pixel `[0..1220, 0..2712]` past AA_MARGIN.
    let fullscreen = rect(-2.0, -2.0, 1224.0, 2716.0, [0.1, 0.1, 0.12, 1.0]);
    let a = build_scene(0.0, 16, fullscreen, 120);
    let b = build_scene(120.0, 16, fullscreen, 120);
    let mut dmg = Damage::default();
    let clear = [0.0, 0.0, 0.0, 1.0];
    assert!(matches!(dmg.plan_with(None, &a, size, clear, 1, GlyphAtlas::default(), [0.0; 2], true, false), Plan::All(_)));
    // Hidden grid rasterized a fresh glyph (`rasterized` bumped from 0 -> 1): suffix glyphs are unaffected.
    let atlas_new_glyph = GlyphAtlas { resets: 0, rasterized: 1, dirty_rows: true, pending_fills: false };
    let plan = dmg.plan_with(Some(&a), &b, size, clear, 1, atlas_new_glyph, [0.0; 2], true, false);
    assert_eq!(
        plan,
        Plan::Part { draw: vec![[0, 0, 1, 1]], present: vec![[0, 0, 1, 1]] },
        "fully occluded background motion must collapse to a 1x1 no-op partial frame",
    );
}

#[test]
fn suffix_occlusion_bails_safely_on_translucent_blur_effect_open_layer_and_inplace_atlas() {
    let size = (1220u32, 2712u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let opaque_sheet = rounded_rect(0.0, 760.0, 1220.0, 1952.0, [28.8, 28.8, 0.0, 0.0], [0.12, 0.13, 0.16, 1.0]);

    // 1. Translucent sheet (`alpha < 1.0`) is never an occluder -> whole frame.
    let translucent = rounded_rect(0.0, 760.0, 1220.0, 1952.0, [28.8, 28.8, 0.0, 0.0], [0.12, 0.13, 0.16, 0.92]);
    let (a, b) = (build_scene(0.0, 16, translucent, 64), build_scene(48.0, 16, translucent, 64));
    let mut s = Scratch::default();
    let (out, _, _) = classify_changed(&a, &b, size, GlyphAtlas::default(), 0, &mut s);
    assert_eq!(out, Area::All, "translucent sheet must not occlude background damage");

    // 2. Suffix containing `Kind::BackdropBlur` disables suffix occlusion.
    let (mut ba, mut bb) = (build_scene(0.0, 16, opaque_sheet, 16), build_scene(48.0, 16, opaque_sheet, 16));
    let blur = Instance { rect: [100.0, 800.0, 400.0, 200.0], params: [12.0, KIND_BACKDROP_BLUR, 0.0, 1.0], clip: NO_CLIP, ..Instance::zeroed() };
    ba.push(blur);
    bb.push(blur);
    assert_eq!(classify_changed(&ba, &bb, size, GlyphAtlas::default(), 0, &mut s).0, Area::All);

    // 3. Suffix containing `Kind::Effect` disables suffix occlusion.
    let (mut ea, mut eb) = (build_scene(0.0, 16, opaque_sheet, 16), build_scene(48.0, 16, opaque_sheet, 16));
    let fx = Instance { rect: [100.0, 800.0, 400.0, 200.0], params: [0.0, KIND_EFFECT, 0.0, 1.0], clip: NO_CLIP, ..Instance::zeroed() };
    ea.push(fx);
    eb.push(fx);
    assert_eq!(classify_changed(&ea, &eb, size, GlyphAtlas::default(), 0, &mut s).0, Area::All);

    // 4. Open `Kind::Layer` entering suffix (layer wraps moving grid + static sheet) disables suffix occlusion.
    let mut la = vec![Instance::begin_layer([0.0, 0.0, 1220.0, 2712.0], NO_CLIP, LayerSpec { opacity: 0.9, ..Default::default() })];
    let mut lb = la.clone();
    la.extend(build_scene(0.0, 16, opaque_sheet, 16));
    lb.extend(build_scene(48.0, 16, opaque_sheet, 16));
    la.push(Instance::end_layer());
    lb.push(Instance::end_layer());
    assert_eq!(classify_changed(&la, &lb, size, GlyphAtlas::default(), 0, &mut s).0, Area::All);

    // 5. In-place glyph atlas overwrite (`dirty_rows && rasterized == prev_rasterized`) disables suffix occlusion.
    let (oa, ob) = (build_scene(0.0, 16, opaque_sheet, 64), build_scene(48.0, 16, opaque_sheet, 64));
    let mut dmg = Damage::default();
    assert!(matches!(dmg.plan_with(None, &oa, size, clear, 1, GlyphAtlas::default(), [0.0; 2], true, false), Plan::All(_)));
    let inplace_atlas = GlyphAtlas { resets: 0, rasterized: 0, dirty_rows: true, pending_fills: false };
    assert!(matches!(dmg.plan_with(Some(&oa), &ob, size, clear, 1, inplace_atlas, [0.0; 2], true, false), Plan::All(_)));
}

#[test]
fn middle_backdrop_blur_overlapping_occluded_change_disables_suffix_subtraction() {
    let size = (1220u32, 2712u32);
    let opaque_sheet = rounded_rect(0.0, 760.0, 1220.0, 1952.0, [28.8, 28.8, 0.0, 0.0], [0.12, 0.13, 0.16, 1.0]);
    // Unchanged `Kind::BackdropBlur` sitting above the sheet edge (`y = 660..780`) whose `+3σ = 60 px`
    // halo reaches down to `y = 840`, overlapping the changed node at `y = 800..900` behind the sheet.
    let mid_blur = Instance {
        rect: [180.0, 660.0, 240.0, 120.0],
        params: [20.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let build = |fill: [f32; 4]| {
        vec![
            rect(200.0, 800.0, 200.0, 100.0, fill),
            mid_blur,
            rect(600.0, 900.0, 100.0, 100.0, fill),
            opaque_sheet,
            glyph(100.0, 1000.0, 1.0),
        ]
    };
    let frame_a = build([0.2, 0.3, 0.4, 1.0]);
    let frame_b = build([0.8, 0.2, 0.1, 1.0]);

    let mut s_fast = Scratch::default();
    let mut s_gen = Scratch::default();
    let fast = changed(&frame_a, &frame_b, size, &mut s_fast);
    let general = changed_general(&frame_a, &frame_b, size, &mut s_gen);
    assert_eq!(fast, general);
    let Area::Rects(rects) = fast else {
        panic!("expected Area::Rects without suffix subtraction, got {fast:?}");
    };
    assert!(
        rects.iter().any(|&r| r[0] <= 200 && r[1] <= 800 && r[2] >= 400 && r[3] >= 900),
        "middle BackdropBlur must prevent suffix occluder from subtracting behind-sheet dirty rect: {rects:?}",
    );
}

#[test]
fn non_in_place_middle_and_prefix_open_layers_disable_suffix_subtraction() {
    let size = (1220u32, 2712u32);
    let opaque_sheet = rounded_rect(0.0, 760.0, 1220.0, 1952.0, [28.8, 28.8, 0.0, 0.0], [0.12, 0.13, 0.16, 1.0]);

    // 1. Blurred `Kind::Layer` opened and closed inside the changed middle slice behind the static sheet.
    let blurred_layer = Instance::begin_layer(
        [180.0, 720.0, 260.0, 200.0],
        NO_CLIP,
        LayerSpec { blur: 24.0, ..Default::default() },
    );
    let build_mid = |fill: [f32; 4]| {
        vec![
            rect(100.0, 900.0, 80.0, 80.0, fill),
            blurred_layer,
            rect(220.0, 810.0, 160.0, 80.0, fill),
            Instance::end_layer(),
            rect(700.0, 950.0, 80.0, 80.0, fill),
            opaque_sheet,
            glyph(100.0, 1000.0, 1.0),
        ]
    };
    let (ma, mb) = (build_mid([0.2, 0.4, 0.6, 1.0]), build_mid([0.9, 0.3, 0.2, 1.0]));
    let mut s_fast = Scratch::default();
    let mut s_gen = Scratch::default();
    let fast_mid = changed(&ma, &mb, size, &mut s_fast);
    let gen_mid = changed_general(&ma, &mb, size, &mut s_gen);
    assert_eq!(fast_mid, gen_mid);
    let Area::Rects(mid_rects) = fast_mid else {
        panic!("expected Area::Rects without suffix subtraction for blurred middle layer, got {fast_mid:?}");
    };
    assert!(
        mid_rects.iter().any(|&r| r[0] <= 220 && r[1] <= 810 && r[2] >= 380 && r[3] >= 890),
        "blurred middle layer must prevent suffix occluder subtraction: {mid_rects:?}",
    );

    // 2. Rotated `Kind::Layer` opened in the unchanged prefix, open across `start`, and closed in the middle slice.
    let rotated_layer = Instance::begin_layer([180.0, 720.0, 260.0, 200.0], NO_CLIP, LayerSpec::default())
        .turned(0.6, [310.0, 820.0]);
    let build_prefix = |fill: [f32; 4]| {
        vec![
            rotated_layer,
            rect(220.0, 810.0, 160.0, 80.0, fill),
            Instance::end_layer(),
            rect(700.0, 950.0, 80.0, 80.0, fill),
            opaque_sheet,
            glyph(100.0, 1000.0, 1.0),
        ]
    };
    let (pa, pb) = (build_prefix([0.2, 0.4, 0.6, 1.0]), build_prefix([0.9, 0.3, 0.2, 1.0]));
    let fast_prefix = changed(&pa, &pb, size, &mut s_fast);
    let gen_prefix = changed_general(&pa, &pb, size, &mut s_gen);
    assert_eq!(fast_prefix, gen_prefix);
    let Area::Rects(prefix_rects) = fast_prefix else {
        panic!("expected Area::Rects without suffix subtraction for prefix-open rotated layer, got {fast_prefix:?}");
    };
    assert!(
        prefix_rects.iter().any(|&r| r[0] <= 220 && r[1] <= 810 && r[2] >= 380 && r[3] >= 890),
        "prefix-open rotated layer must prevent suffix occluder subtraction: {prefix_rects:?}",
    );
}

#[test]
fn collect_suffix_occluders_skips_prefix_scan_when_disjoint_from_dirty_bbox() {
    let size = (1280u32, 1280u32);
    let mut old = vec![rect(0.0, 0.0, 1280.0, 1280.0, [0.1, 0.1, 0.1, 1.0]); 256];
    let mut new = old.clone();
    old.push(rect(10.0, 10.0, 80.0, 80.0, [0.2, 0.3, 0.4, 1.0]));
    new.push(rect(10.0, 10.0, 80.0, 80.0, [0.8, 0.3, 0.4, 1.0]));
    let sheet = rect(900.0, 900.0, 300.0, 300.0, [0.05, 0.05, 0.05, 1.0]);
    old.push(sheet);
    new.push(sheet);
    let mut out = Vec::new();

    let _ = occlude::take_prefix_scan_count();
    occlude::collect_suffix_occluders_in(&old, &new, 256, 1, size, Some([0, 0, 200, 200]), &mut out);
    assert!(out.is_empty(), "disjoint suffix occluder must be skipped, got {out:?}");
    assert_eq!(occlude::take_prefix_scan_count(), 0, "disjoint dirty bbox must skip prefix/middle scan");

    occlude::collect_suffix_occluders_in(&old, &new, 256, 1, size, Some([850, 850, 950, 950]), &mut out);
    assert_eq!(out, vec![[900, 900, 1200, 1200]]);
    assert_eq!(occlude::take_prefix_scan_count(), 1, "overlapping dirty bbox must validate prefix/middle");
}
