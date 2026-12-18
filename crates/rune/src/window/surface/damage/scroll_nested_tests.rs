//! Unit tests for nested-sheet GPU [`Plan::ScrollBlit`] planning:
//! - admitting `>= 1/6`-viewport `InlineArea::Rects` updates into `scroll::plan_scroll`,
//! - subtracting later stationary opaque occluders (while keeping translucent panels conservative),
//! - keeping stationary scroll-safe enclosing `Kind::Layer` scopes matched across `ScrollBlit`,
//! - preserving `Kind::BackdropBlur` `+3σ` and `Kind::Effect` occlusion guards.

use bytemuck::Zeroable;

use super::*;
use crate::pixels::ImageAtlas;
use crate::render::cpu_boot::{Scene, Target, paint};
use crate::render::{
    BlendMode, Instance, KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_GLYPH, KIND_IMAGE, KIND_RECT,
    LayerSpec, NO_CLIP, ScrollBlit,
};
use crate::text::Atlas;

const MOBILE_SIZE: (u32, u32) = (1220, 2712);
const MOBILE_CLEAR: [f32; 4] = [0.04, 0.05, 0.07, 1.0];
const SHEET_CLIP: [f32; 4] = [0.0, 1356.0, 1220.0, 2712.0];
const SHEET_VP_CLIP: [f32; 4] = [0.0, 1440.0, 1220.0, 2688.0];

fn rect(x: f32, y: f32, w: f32, h: f32, radii: [f32; 4], fill: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, w, h],
        radii,
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip,
        ..Instance::zeroed()
    }
}

fn glyph(x: f32, y: f32, tag: f32, clip: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, 8.0, 14.0],
        fill: [tag, 0.85, 0.9, 1.0],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        clip,
        ..Instance::zeroed()
    }
}

fn fullscreen_image() -> Instance {
    Instance {
        rect: [0.0, 0.0, MOBILE_SIZE.0 as f32, MOBILE_SIZE.1 as f32],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [0.0, KIND_IMAGE, 1.0, 1.0],
        uv: [0.0, 0.0, 1220.0, 2712.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn push_sheet_rows(out: &mut Vec<Instance>, scroll_y: f32, row_x: f32, row_w: f32) {
    for row in 0..36usize {
        let y = 1440.0 + row as f32 * 48.0 - scroll_y;
        if y + 48.0 <= 1440.0 || y >= 2688.0 {
            continue;
        }
        let shade = 0.16 + (row % 5) as f32 * 0.02;
        out.push(rect(
            row_x,
            y + 4.0,
            row_w,
            40.0,
            [6.0; 4],
            [shade, 0.18, 0.22, 1.0],
            SHEET_VP_CLIP,
        ));
        out.push(glyph(row_x + 24.0, y + 16.0, (row * 2) as f32, SHEET_VP_CLIP));
        out.push(glyph(row_x + 320.0, y + 16.0, (row * 2 + 1) as f32, SHEET_VP_CLIP));
    }
}

fn build_modal_sheet_scene(
    scroll_y: f32,
    sheet_alpha: f32,
    enclosing_layer: Option<Instance>,
    row_x: f32,
    row_w: f32,
) -> Vec<Instance> {
    let mut out = Vec::new();
    // Full-screen stationary photo + translucent scrim behind the ~50%-height Details sheet.
    out.push(fullscreen_image());
    out.push(rect(0.0, 0.0, 1220.0, 2712.0, [0.0; 4], [0.0, 0.0, 0.0, 0.45], NO_CLIP));
    if let Some(layer) = enclosing_layer {
        out.push(layer);
    }
    // ~50%-height bottom sheet with rounded top corners.
    out.push(rect(
        0.0,
        1356.0,
        1220.0,
        1356.0,
        [28.8, 28.8, 0.0, 0.0],
        [0.12, 0.13, 0.16, sheet_alpha],
        NO_CLIP,
    ));
    // Static sheet header bar above the scrollport.
    out.push(rect(24.0, 1380.0, 1172.0, 48.0, [8.0; 4], [0.16, 0.17, 0.21, 1.0], NO_CLIP));
    out.push(glyph(48.0, 1396.0, 999.0, NO_CLIP));
    push_sheet_rows(&mut out, scroll_y, row_x, row_w);
    if enclosing_layer.is_some() {
        out.push(Instance::end_layer());
    }
    out
}

fn plan_pair(f0: &[Instance], f1: &[Instance]) -> Plan {
    let mut dmg = Damage::default();
    let atlas = GlyphAtlas::default();
    let first = dmg.plan_with(None, f0, MOBILE_SIZE, MOBILE_CLEAR, 1, atlas, [0.0; 2], true, false);
    assert!(matches!(first, Plan::All(_)));
    dmg.plan_with(Some(f0), f1, MOBILE_SIZE, MOBILE_CLEAR, 1, atlas, [0.0; 2], true, false)
}

#[test]
fn opaque_half_height_modal_sheet_over_fullscreen_image_scroll_blits_via_inline_rects() {
    let f0 = build_modal_sheet_scene(0.0, 1.0, None, 24.0, 1172.0);
    let f1 = build_modal_sheet_scene(24.0, 1.0, None, 24.0, 1172.0);

    // Confirm normal diff classifies the ~44%-viewport sheet scroll as `Area::Rects` (not All/Many),
    // exercising the new `>= 1/6`-viewport `InlineArea::Rects` scroll admission path.
    let mut scratch = Scratch::default();
    let (area, _, _) = classify_changed(&f0, &f1, MOBILE_SIZE, GlyphAtlas::default(), 0, &mut scratch);
    let Area::Rects(rects) = area else {
        panic!("expected ~44%-viewport sheet scroll to classify as Area::Rects, got {area:?}");
    };
    let rect_area: u64 = rects.iter().map(|&r| area_u64(r)).sum();
    let viewport_area = u64::from(MOBILE_SIZE.0) * u64::from(MOBILE_SIZE.1);
    assert!(
        rect_area * 6 >= viewport_area && (rect_area as f32) <= MOST * viewport_area as f32,
        "expected Area::Rects in [16.7%, 60%] of viewport, got {rect_area} / {viewport_area}",
    );

    let Plan::ScrollBlit { blit, draw, .. } = plan_pair(&f0, &f1) else {
        panic!("opaque ~50% sheet over stationary full-screen image must emit Plan::ScrollBlit");
    };
    assert!(blit.is_valid_for(MOBILE_SIZE));
    assert_eq!(blit.delta(), (0, -24));
    assert!(blit.height >= 1100, "blit must span the nested sheet scrollport: {blit:?}");
    let draw_area: u64 = draw.iter().map(|&[_, _, w, h]| u64::from(w) * u64::from(h)).sum();
    assert!(
        (draw_area as f32) < 0.05 * viewport_area as f32,
        "expected tiny revealed-strip damage (< 5%), got {draw_area} / {viewport_area} ({draw:?})",
    );

    // Tiny < 1/6-viewport partial updates must skip `plan_scroll` and remain `Plan::Part`.
    let mut f0_tiny = f0.clone();
    let mut f1_tiny = f0.clone();
    f0_tiny.push(rect(40.0, 1500.0, 160.0, 40.0, [4.0; 4], [0.2, 0.3, 0.4, 1.0], SHEET_VP_CLIP));
    f1_tiny.push(rect(40.0, 1500.0, 160.0, 40.0, [4.0; 4], [0.8, 0.3, 0.4, 1.0], SHEET_VP_CLIP));
    assert!(
        matches!(plan_pair(&f0_tiny, &f1_tiny), Plan::Part { .. }),
        "tiny < 1/6 hover update must stay Plan::Part",
    );
}

#[test]
fn translucent_modal_sheet_over_stationary_image_declines_scroll_blit() {
    // Translucent panel (`fill.a = 0.85`) produces ZERO occluders so root-framebuffer ScrollBlit
    // declines instead of dragging stationary background photo texels.
    let f0 = build_modal_sheet_scene(0.0, 0.85, None, 24.0, 1172.0);
    let f1 = build_modal_sheet_scene(24.0, 0.85, None, 24.0, 1172.0);
    let plan = plan_pair(&f0, &f1);
    assert!(
        !matches!(plan, Plan::ScrollBlit { .. }),
        "translucent sheet over stationary image must decline Plan::ScrollBlit, got {plan:?}",
    );
}

#[test]
fn stationary_scroll_safe_enclosing_layer_scroll_blits_and_unsafe_layers_fail_closed() {
    let viewport_area = u64::from(MOBILE_SIZE.0) * u64::from(MOBILE_SIZE.1);

    // 1. Sharp-clipped opaque scroll-safe enclosing `Kind::Layer` -> emits `Plan::ScrollBlit`.
    let sharp_layer = Instance::begin_layer(
        [0.0, 1356.0, 1220.0, 1356.0],
        SHEET_CLIP,
        LayerSpec::default(),
    );
    let f0 = build_modal_sheet_scene(0.0, 1.0, Some(sharp_layer), 24.0, 1172.0);
    let f1 = build_modal_sheet_scene(24.0, 1.0, Some(sharp_layer), 24.0, 1172.0);
    let Plan::ScrollBlit { blit, draw, .. } = plan_pair(&f0, &f1) else {
        panic!("stationary scroll-safe enclosing Kind::Layer must emit Plan::ScrollBlit");
    };
    assert_eq!(blit.delta(), (0, -24));
    let draw_area: u64 = draw.iter().map(|&[_, _, w, h]| u64::from(w) * u64::from(h)).sum();
    assert!(
        (draw_area as f32) < 0.05 * viewport_area as f32,
        "enclosing sharp layer scroll blit should keep tiny damage, got {draw_area} ({draw:?})",
    );

    // 2. Rounded-clip opaque scroll-safe enclosing `Kind::Layer` whose corner inset (`30 px`)
    //    intrudes into row bounds (`x = 16..1204`) -> still emits `Plan::ScrollBlit` AND marks
    //    the intruded left/right corner strips dirty in `draw`.
    let rounded_layer = Instance::begin_layer(
        [0.0, 1356.0, 1220.0, 1356.0],
        SHEET_CLIP,
        LayerSpec { clip_radius: 28.8, ..Default::default() },
    );
    let r0 = build_modal_sheet_scene(0.0, 1.0, Some(rounded_layer), 16.0, 1188.0);
    let r1 = build_modal_sheet_scene(24.0, 1.0, Some(rounded_layer), 16.0, 1188.0);
    let Plan::ScrollBlit { blit: r_blit, draw: r_draw, .. } = plan_pair(&r0, &r1) else {
        panic!("rounded-clip stationary enclosing Kind::Layer must emit Plan::ScrollBlit");
    };
    assert_eq!(r_blit.delta(), (0, -24));
    let left_edge_covered = r_draw
        .iter()
        .any(|&[x, y, w, h]| x <= 20 && x + w >= 28 && y <= 1480 && y + h >= 1500);
    assert!(
        left_edge_covered,
        "rounded clip corner intrusion at x=20..28 must be redrawn in draw={r_draw:?}",
    );

    // 3. Translucent enclosing `Kind::Layer` (`opacity = 0.85`) must NOT export interior opaque
    //    sheet occluders across its boundary -> declines `Plan::ScrollBlit` over stationary photo.
    let translucent_layer = Instance::begin_layer(
        [0.0, 1356.0, 1220.0, 1356.0],
        SHEET_CLIP,
        LayerSpec { opacity: 0.85, ..Default::default() },
    );
    let t0 = build_modal_sheet_scene(0.0, 1.0, Some(translucent_layer), 24.0, 1172.0);
    let t1 = build_modal_sheet_scene(24.0, 1.0, Some(translucent_layer), 24.0, 1172.0);
    assert!(
        !matches!(plan_pair(&t0, &t1), Plan::ScrollBlit { .. }),
        "translucent enclosing layer must not export interior occluders over stationary image",
    );

    // 4. Unsafe enclosing layers (blur, El::cache, circular cutout hole, non-normal BlendMode,
    //    and embedded Kind::Effect) must all fail closed and never emit `Plan::ScrollBlit`.
    let blurred = Instance::begin_layer(
        [0.0, 1356.0, 1220.0, 1356.0],
        SHEET_CLIP,
        LayerSpec { blur: 6.0, ..Default::default() },
    );
    let mut cached = sharp_layer;
    cached.params[3] = 1.0;
    let mut cutout_hole = sharp_layer;
    cutout_hole.radii = [610.0, 2000.0, 48.0, 2.0];
    let multiply = sharp_layer.with_blend_mode(BlendMode::Multiply);

    for (label, layer) in [
        ("blurred", blurred),
        ("El::cache", cached),
        ("cutout hole", cutout_hole),
        ("BlendMode::Multiply", multiply),
    ] {
        let u0 = build_modal_sheet_scene(0.0, 1.0, Some(layer), 24.0, 1172.0);
        let u1 = build_modal_sheet_scene(24.0, 1.0, Some(layer), 24.0, 1172.0);
        let plan = plan_pair(&u0, &u1);
        assert!(
            !matches!(plan, Plan::ScrollBlit { .. }),
            "{label} enclosing layer must fail closed, got {plan:?}",
        );
    }

    let mut fx0 = build_modal_sheet_scene(0.0, 1.0, Some(sharp_layer), 24.0, 1172.0);
    let mut fx1 = build_modal_sheet_scene(24.0, 1.0, Some(sharp_layer), 24.0, 1172.0);
    let fx = Instance {
        rect: [100.0, 1500.0, 200.0, 100.0],
        params: [0.0, KIND_EFFECT, 0.0, 1.0],
        clip: SHEET_VP_CLIP,
        ..Instance::zeroed()
    };
    fx0.insert(fx0.len() - 1, fx);
    fx1.insert(fx1.len() - 1, fx);
    assert!(
        !matches!(plan_pair(&fx0, &fx1), Plan::ScrollBlit { .. }),
        "Kind::Effect inside enclosing layer must fail closed",
    );
}

#[test]
fn backdrop_blur_behind_or_over_stationary_occluder_never_spuriously_occluded() {
    let overlap_blur = Instance {
        rect: [200.0, 1800.0, 400.0, 200.0],
        params: [8.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };

    // 1. `Kind::BackdropBlur` BEHIND the opaque sheet (between full-screen image and sheet)
    //    overlapping the scrollport must NEVER be occluded away -> declines `Plan::ScrollBlit`.
    let mut behind0 = build_modal_sheet_scene(0.0, 1.0, None, 24.0, 1172.0);
    let mut behind1 = build_modal_sheet_scene(24.0, 1.0, None, 24.0, 1172.0);
    behind0.insert(2, overlap_blur);
    behind1.insert(2, overlap_blur);
    assert!(
        !matches!(plan_pair(&behind0, &behind1), Plan::ScrollBlit { .. }),
        "BackdropBlur behind opaque sheet must never be spuriously occluded",
    );

    // 2. `Kind::BackdropBlur` OVER the opaque sheet overlapping the scrollport -> declines.
    let mut over0 = build_modal_sheet_scene(0.0, 1.0, None, 24.0, 1172.0);
    let mut over1 = build_modal_sheet_scene(24.0, 1.0, None, 24.0, 1172.0);
    over0.push(overlap_blur);
    over1.push(overlap_blur);
    assert!(
        !matches!(plan_pair(&over0, &over1), Plan::ScrollBlit { .. }),
        "BackdropBlur over opaque sheet must never emit Plan::ScrollBlit",
    );

    // 3. `Kind::BackdropBlur` straddling the top edge of the sheet (`sigma = 20` -> `+3σ + 3 = 63`
    //    px expanded bounds `[137, 1257, 663, 1443]`) must carve its entire `+3σ` source reach out
    //    of later stationary occluders so earlier instances inside that halo stay unoccluded.
    let edge_blur = Instance {
        rect: [200.0, 1320.0, 400.0, 60.0],
        params: [20.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let blur_exp = [137u32, 1257, 663, 1443];
    let opaque_sheet = rect(
        0.0,
        1356.0,
        1220.0,
        1356.0,
        [28.8, 28.8, 0.0, 0.0],
        [0.12, 0.13, 0.16, 1.0],
        NO_CLIP,
    );
    let guarded = scroll::stationary_occluder_rects(
        &[fullscreen_image(), edge_blur, opaque_sheet],
        MOBILE_SIZE,
    );
    assert!(!guarded.is_empty(), "non-blurred sheet interior should remain an occluder");
    assert!(
        guarded.iter().all(|&r| intersect_rect(r, blur_exp).is_none()),
        "occluders {guarded:?} must not intersect BackdropBlur +3σ reach {blur_exp:?}",
    );

    // 4. `Kind::Effect` between an earlier instance and a later opaque sheet clears active occluders.
    let fx = Instance {
        rect: [0.0, 0.0, 100.0, 100.0],
        params: [0.0, KIND_EFFECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let cleared = scroll::stationary_occluder_rects(
        &[fullscreen_image(), fx, opaque_sheet],
        MOBILE_SIZE,
    );
    assert!(cleared.is_empty(), "Kind::Effect must clear later stationary occluders: {cleared:?}");
}

#[test]
fn opaque_enclosing_layer_with_non_normal_blend_or_cutout_descendant_declines_scroll_blit() {
    let sharp_layer = Instance::begin_layer(
        [0.0, 1356.0, 1220.0, 1356.0],
        SHEET_CLIP,
        LayerSpec::default(),
    );
    let build_with_dst_out = |scroll_y: f32| {
        let mut out = build_modal_sheet_scene(scroll_y, 1.0, Some(sharp_layer), 24.0, 1172.0);
        // Scrolling `BlendMode::DstOut` descendant inside the opaque enclosing sheet layer punches
        // a moving hole through `sheet_bg` onto the stationary behind-sheet `Kind::Image`.
        let end_pos = out.len() - 1;
        let hole_y = 1800.0 - scroll_y;
        let dst_out_layer = Instance::begin_layer(
            [120.0, hole_y, 240.0, 120.0],
            SHEET_VP_CLIP,
            LayerSpec::default(),
        )
        .with_blend_mode(BlendMode::DstOut);
        let hole_rect = rect(120.0, hole_y, 240.0, 120.0, [0.0; 4], [1.0; 4], SHEET_VP_CLIP);
        out.splice(end_pos..end_pos, [dst_out_layer, hole_rect, Instance::end_layer()]);
        out
    };
    let f0 = build_with_dst_out(0.0);
    let f1 = build_with_dst_out(24.0);

    // Enclosing layer must NOT export interior opaque rects when any descendant carries a
    // non-normal / alpha-erasing `BlendMode`.
    assert!(
        scroll::stationary_occluder_rects(&f0, MOBILE_SIZE).is_empty(),
        "opaque enclosing layer with BlendMode::DstOut descendant must export zero occluders",
    );

    // Behind-sheet `Kind::Image` stays unoccluded so `plan_scroll` safely declines instead of
    // copying stale background pixels through the moving hole.
    let plan = plan_pair(&f0, &f1);
    assert!(
        !matches!(plan, Plan::ScrollBlit { .. }),
        "opaque enclosing layer with scrolling BlendMode::DstOut child must decline Plan::ScrollBlit, got {plan:?}",
    );

    // A nested circular cutout-hole child inside an opaque enclosing layer also suppresses
    // exporting occluders from that scope (including an opaque rect placed after the cutout).
    let mut cutout_child = Instance::begin_layer(
        [120.0, 1800.0, 240.0, 120.0],
        SHEET_VP_CLIP,
        LayerSpec::default(),
    );
    cutout_child.radii = [240.0, 1860.0, 40.0, 2.0];
    let opaque_rect = rect(0.0, 1356.0, 1220.0, 1356.0, [0.0; 4], [0.12, 0.13, 0.16, 1.0], NO_CLIP);
    let cutout_stream = [
        fullscreen_image(),
        sharp_layer,
        opaque_rect,
        cutout_child,
        rect(120.0, 1800.0, 240.0, 120.0, [0.0; 4], [0.5, 0.5, 0.5, 1.0], SHEET_VP_CLIP),
        Instance::end_layer(),
        opaque_rect,
        Instance::end_layer(),
    ];
    assert!(
        scroll::stationary_occluder_rects(&cutout_stream, MOBILE_SIZE).is_empty(),
        "enclosing layer containing a circular cutout-hole descendant must export zero occluders",
    );
}

const CARD_SIZE: (u32, u32) = (1280, 720);
const CARD_RECT: [f32; 4] = [240.0, 20.0, 1020.0, 680.0];
const CARD_FILL: [f32; 4] = [0.045, 0.063, 0.099, 0.45];
const CARD_BORDER: [f32; 4] = [0.32, 0.36, 0.44, 0.80];

fn bordered_card(radii: [f32; 4], bw: f32, fill: [f32; 4], border: [f32; 4]) -> Instance {
    Instance {
        rect: CARD_RECT,
        radii,
        fill,
        border,
        params: [bw, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn plan_card_pair(f0: &[Instance], f1: &[Instance]) -> Plan {
    let mut dmg = Damage::default();
    let atlas = GlyphAtlas::default();
    let first = dmg.plan_with(
        None,
        f0,
        CARD_SIZE,
        MOBILE_CLEAR,
        1,
        atlas,
        [0.0; 2],
        true,
        false,
    );
    assert!(matches!(first, Plan::All(_)));
    dmg.plan_with(
        Some(f0),
        f1,
        CARD_SIZE,
        MOBILE_CLEAR,
        1,
        atlas,
        [0.0; 2],
        true,
        false,
    )
}

fn assert_card_blit_pixel_exact(
    f0: &[Instance],
    f1: &[Instance],
    blit: ScrollBlit,
    draw: &[[u32; 4]],
    label: &str,
) {
    let render = |instances: &[Instance]| {
        let (atlas, images) = (Atlas::new(), ImageAtlas::default());
        let scene =
            Scene::new(instances, &atlas, &images, CARD_SIZE, MOBILE_CLEAR).srgb_blend(true);
        let mut out = vec![0u8; (CARD_SIZE.0 * CARD_SIZE.1 * 4) as usize];
        paint(
            &scene,
            &mut Target::new(&mut out, CARD_SIZE.0, CARD_SIZE.1),
            1,
        )
        .expect("fresh CPU paint must succeed");
        out
    };
    let (kept, fresh) = (render(f0), render(f1));
    assert!(
        blit.is_valid_for(CARD_SIZE),
        "{label}: invalid blit {blit:?}"
    );
    let stride = (CARD_SIZE.0 as usize) * 4;
    let mut sim = kept.clone();
    for row in 0..blit.height as usize {
        let src_off = (blit.src_y as usize + row) * stride + (blit.src_x as usize) * 4;
        let dst_off = (blit.dst_y as usize + row) * stride + (blit.dst_x as usize) * 4;
        let row_bytes = (blit.width as usize) * 4;
        sim[dst_off..dst_off + row_bytes].copy_from_slice(&kept[src_off..src_off + row_bytes]);
    }
    for &[x, y, w, h] in draw {
        let row_bytes = (w as usize) * 4;
        for row in 0..h as usize {
            let off = (y as usize + row) * stride + (x as usize) * 4;
            sim[off..off + row_bytes].copy_from_slice(&fresh[off..off + row_bytes]);
        }
    }
    let diffs = sim
        .chunks_exact(4)
        .zip(fresh.chunks_exact(4))
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(
        diffs, 0,
        "{label}: ScrollBlit ({blit:?}, draw={draw:?}) differed in {diffs} px"
    );
}

fn push_card_rows(out: &mut Vec<Instance>, scroll_y: f32, clip: [f32; 4], clip_r: f32) {
    let x0 = clip[0];
    let w = clip[2] - clip[0];
    for row in 0..36usize {
        let y = 20.0 + row as f32 * 24.0 - scroll_y;
        if y + 24.0 <= 20.0 || y >= 700.0 {
            continue;
        }
        let shade = 0.14 + (row as f32) * 0.015;
        let mut r = rect(x0, y, w, 20.0, [0.0; 4], [shade, 0.20, 0.26, 1.0], clip);
        if clip_r != 0.0 {
            r.round_clip_corners([clip_r; 4]);
        }
        out.push(r);
    }
}

#[test]
fn translucent_bordered_enclosing_card_preserves_pixel_exact_scroll_blit() {
    let viewport_area = u64::from(CARD_SIZE.0) * u64::from(CARD_SIZE.1);
    let inner_clip = [242.0, 22.0, 1258.0, 698.0];
    let outer_clip = [240.0, 20.0, 1260.0, 700.0];
    let sidebar = rect(
        0.0,
        0.0,
        220.0,
        720.0,
        [0.0; 4],
        [0.07, 0.08, 0.10, 1.0],
        NO_CLIP,
    );

    // 1. Single translucent bordered card behind scrolled rows (circular rounded-clip, continuous
    //    rounded-clip, sharp tight border, and plain-clip rounded corners) keeps `ScrollBlit`
    //    and matches a fresh CPU repaint pixel-for-pixel, both with and without a later opaque
    //    sibling occluder (sidebar).
    let cases = [
        (
            "circular rounded-clip",
            22.0f32,
            inner_clip,
            20.0f32,
            265u32,
            1235u32,
            false,
        ),
        (
            "circular with occluder",
            22.0,
            inner_clip,
            20.0,
            265,
            1235,
            true,
        ),
        (
            "continuous rounded-clip",
            -22.0,
            inner_clip,
            -20.0,
            277,
            1223,
            false,
        ),
        // Vertical scroll with unrounded clip keeps the full x-span of the straight vertical
        // border (axis-invariant candidate `[239..1261, 24..672]` beats the narrower core on area).
        ("sharp tight border", 0.0, outer_clip, 0.0, 239, 1261, false),
        (
            "rounded plain clip",
            22.0,
            inner_clip,
            0.0,
            265,
            1235,
            false,
        ),
    ];
    for (label, card_r, clip, clip_r, expect_x0, expect_x1, with_sidebar) in cases {
        let card = bordered_card([card_r; 4], 2.0, CARD_FILL, CARD_BORDER);
        let build = |sy: f32| {
            let mut out = vec![card];
            push_card_rows(&mut out, sy, clip, clip_r);
            if with_sidebar {
                out.push(sidebar);
            }
            out
        };
        let (f0, f1) = (build(0.0), build(24.0));
        let Plan::ScrollBlit { blit, draw, .. } = plan_card_pair(&f0, &f1) else {
            panic!("{label}: translucent bordered enclosing card must emit Plan::ScrollBlit");
        };
        assert_eq!(blit.delta(), (0, -24), "{label}");
        let both = [
            blit.src_x.min(blit.dst_x),
            blit.src_y.min(blit.dst_y),
            (blit.src_x + blit.width).max(blit.dst_x + blit.width),
            (blit.src_y + blit.height).max(blit.dst_y + blit.height),
        ];
        assert!(
            scroll::stationary_invariant(&card, both, 0, -24),
            "{label}: trimmed blit+src {both:?} must satisfy stationary_invariant ({blit:?})",
        );
        assert!(
            blit.dst_x >= expect_x0 && blit.dst_x + blit.width <= expect_x1,
            "{label}: blit {blit:?} must stay inside [{expect_x0}..{expect_x1}]",
        );
        let draw_area: u64 = draw
            .iter()
            .map(|&[_, _, w, h]| u64::from(w) * u64::from(h))
            .sum();
        assert!(
            draw_area * 5 < viewport_area,
            "{label}: expected narrow dirty strips (< 20%), got {draw_area} / {viewport_area} ({draw:?})",
        );
        assert_card_blit_pixel_exact(&f0, &f1, blit, &draw, label);
    }

    // 2. Horizontal scroll inside a translucent bordered rounded card also trims cleanly.
    let h_card = bordered_card([22.0; 4], 2.0, CARD_FILL, CARD_BORDER);
    let build_horiz = |sx: f32| {
        let mut out = vec![h_card];
        for col in 0..50usize {
            let x = 240.0 + col as f32 * 24.0 - sx;
            if x + 24.0 <= 240.0 || x >= 1260.0 {
                continue;
            }
            let shade = 0.14 + (col as f32) * 0.012;
            out.push(rect(
                x,
                22.0,
                20.0,
                676.0,
                [0.0; 4],
                [shade, 0.20, 0.26, 1.0],
                inner_clip,
            ));
        }
        out
    };
    let (h0, h1) = (build_horiz(0.0), build_horiz(24.0));
    let Plan::ScrollBlit {
        blit: h_blit,
        draw: h_draw,
        ..
    } = plan_card_pair(&h0, &h1)
    else {
        panic!("horizontal scroll in translucent bordered card must emit Plan::ScrollBlit");
    };
    assert_eq!(h_blit.delta(), (-24, 0));
    let h_both = [
        h_blit.src_x.min(h_blit.dst_x),
        h_blit.src_y.min(h_blit.dst_y),
        (h_blit.src_x + h_blit.width).max(h_blit.dst_x + h_blit.width),
        (h_blit.src_y + h_blit.height).max(h_blit.dst_y + h_blit.height),
    ];
    assert!(
        scroll::stationary_invariant(&h_card, h_both, -24, 0),
        "horizontal trimmed blit+src {h_both:?} must satisfy stationary_invariant ({h_blit:?})",
    );
    assert_card_blit_pixel_exact(&h0, &h1, h_blit, &h_draw, "horizontal bordered card");

    // 3. Non-enclosing translucent overlay painted on top of the scrolled rows (both unbordered
    //    and bordered, so its edges/border intersect the scrolled region) still declines.
    for (label, bw) in [
        ("translucent overlay over scroll", 0.0f32),
        ("bordered overlay over scroll", 2.0),
    ] {
        let overlay = Instance {
            rect: [300.0, 100.0, 900.0, 520.0],
            fill: CARD_FILL,
            border: CARD_BORDER,
            params: [bw, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        };
        let build = |sy: f32| {
            let mut out = vec![bordered_card([0.0; 4], 2.0, CARD_FILL, CARD_BORDER)];
            push_card_rows(&mut out, sy, outer_clip, 0.0);
            out.push(overlay);
            out
        };
        let plan = plan_card_pair(&build(0.0), &build(24.0));
        assert!(
            !matches!(plan, Plan::ScrollBlit { .. }),
            "{label} must decline, got {plan:?}"
        );
    }

    // 4. Thick border consuming >= 50% of the scrolled rect, feathered edge, and rounded-clipped
    //    card fail closed; translucent bordered card over a stationary `Kind::Image` still fails.
    let mut clipped_card = bordered_card([0.0; 4], 2.0, CARD_FILL, CARD_BORDER);
    clipped_card.clip = outer_clip;
    clipped_card.round_clip_corners([16.0; 4]);
    let mut feathered_card = bordered_card([0.0; 4], 2.0, CARD_FILL, CARD_BORDER);
    feathered_card.params[2] = 2.0;
    let reject_cards = [
        (
            "thick border intersecting scroll",
            bordered_card([22.0; 4], 200.0, CARD_FILL, CARD_BORDER),
        ),
        ("feathered border card", feathered_card),
        ("rounded-clipped outer card", clipped_card),
    ];
    for (label, card) in reject_cards {
        let build = |sy: f32| {
            let mut out = vec![card];
            push_card_rows(&mut out, sy, outer_clip, 0.0);
            out
        };
        let plan = plan_card_pair(&build(0.0), &build(24.0));
        assert!(
            !matches!(plan, Plan::ScrollBlit { .. }),
            "{label} must decline, got {plan:?}"
        );
    }
    let card_bg_img = Instance {
        rect: [0.0, 0.0, CARD_SIZE.0 as f32, CARD_SIZE.1 as f32],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [0.0, KIND_IMAGE, 1.0, 1.0],
        uv: [0.0, 0.0, CARD_SIZE.0 as f32, CARD_SIZE.1 as f32],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let build_over_img = |sy: f32| {
        let mut out = vec![
            card_bg_img,
            bordered_card([22.0; 4], 2.0, CARD_FILL, CARD_BORDER),
        ];
        push_card_rows(&mut out, sy, inner_clip, 20.0);
        out
    };
    let img_plan = plan_card_pair(&build_over_img(0.0), &build_over_img(24.0));
    assert!(
        !matches!(img_plan, Plan::ScrollBlit { .. }),
        "translucent bordered card over stationary image must decline, got {img_plan:?}",
    );
}
