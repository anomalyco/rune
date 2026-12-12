//! Unit tests for GPU [`Plan::ScrollBlit`] / [`InlinePlan::ScrollBlit`] planning across vertical
//! scrolls (`dy != 0`), horizontal sliding panes with resizing opaque panels (`dx != 0`), border
//! carving around sticky chrome, and fail-closed hazard/atlas/image/fractional-delta rejection.

use bytemuck::Zeroable;

use super::*;
use crate::pixels::DirtyAtlasRect;
use crate::render::{KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_GLYPH, KIND_IMAGE, KIND_RECT, LayerSpec, NO_CLIP};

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

fn build_vertical_scroll_scene(scroll_y: f32) -> Vec<Instance> {
    let vp_clip = [0.0, 48.0, 1280.0, 720.0];
    let mut out = Vec::new();
    // Static header + viewport background.
    out.push(rect(0.0, 0.0, 1280.0, 48.0, [0.0; 4], [0.1, 0.1, 0.12, 1.0], NO_CLIP));
    out.push(glyph(16.0, 16.0, 999.0, NO_CLIP));
    out.push(rect(0.0, 48.0, 1280.0, 672.0, [0.0; 4], [0.06, 0.07, 0.09, 1.0], NO_CLIP));

    // 40 scrollable rows (24 px pitch); emit only visible rows inside `[48..720]`.
    for row in 0..40usize {
        let y = 48.0 + row as f32 * 24.0 - scroll_y;
        if y + 24.0 <= 48.0 || y >= 720.0 {
            continue;
        }
        let shade = 0.12 + (row % 5) as f32 * 0.02;
        out.push(rect(16.0, y + 2.0, 1248.0, 20.0, [4.0; 4], [shade, 0.14, 0.18, 1.0], vp_clip));
        for col in 0..4usize {
            out.push(glyph(
                32.0 + col as f32 * 160.0,
                y + 5.0,
                (row * 10 + col) as f32,
                vp_clip,
            ));
        }
    }
    out
}

fn rect_contains(outer: [u32; 4], inner: [u32; 4]) -> bool {
    outer[0] <= inner[0] && outer[1] <= inner[1] && outer[2] >= inner[2] && outer[3] >= inner[3]
}

#[test]
fn vertical_scroll_emits_scroll_blit_with_narrow_exposed_strip_and_conservative_present() {
    let size = (1280u32, 720u32);
    let clear = [0.06, 0.07, 0.09, 1.0];
    let atlas = GlyphAtlas::default();
    let frame0 = build_vertical_scroll_scene(0.0);
    let frame1 = build_vertical_scroll_scene(24.0);

    let mut dmg = Damage::default();
    let mut dmg_inline = Damage::default();
    assert!(matches!(
        dmg.plan_with(None, &frame0, size, clear, 1, atlas, [0.0; 2], true, false),
        Plan::All(_),
    ));
    let _ = dmg_inline.plan_with_images_and_whole_prefix_inline(
        None, &frame0, size, clear, 1, atlas, [0.0; 2], true, false, &[], 0,
    );

    let plan = dmg.plan_with(Some(&frame0), &frame1, size, clear, 1, atlas, [0.0; 2], true, false);
    let inline = dmg_inline.plan_with_images_and_whole_prefix_inline(
        Some(&frame0), &frame1, size, clear, 1, atlas, [0.0; 2], true, false, &[], 0,
    );
    assert_eq!(inline.plan.into_plan(), plan, "InlinePlan::ScrollBlit must match Plan::ScrollBlit");

    let Plan::ScrollBlit { blit, draw, present } = plan else {
        panic!("vertical 24 px scroll must emit Plan::ScrollBlit, got {plan:?}");
    };
    assert!(blit.is_valid_for(size));
    assert_eq!(blit.delta(), (0, -24));
    assert!(blit.height >= 500, "blit height should span most of the scroll viewport: {blit:?}");

    let draw_area: u64 = draw.iter().map(|&[_, _, w, h]| u64::from(w) * u64::from(h)).sum();
    let viewport_area = u64::from(size.0) * u64::from(size.1);
    assert!(
        (draw_area as f32) < 0.15 * viewport_area as f32,
        "dirty redraw area must be a narrow strip (< 15%), got {draw_area} / {viewport_area} ({draw:?})",
    );

    // Every newly exposed bottom strip pixel inside `[32..1200, 698..718]` must be in `draw`.
    let exposed_covered = draw.iter().any(|&[x, y, w, h]| {
        x <= 32 && x + w >= 1200 && y <= 698 && y + h >= 718
    });
    assert!(exposed_covered, "bottom exposed strip must be covered by draw={draw:?}");

    // `present` must conservatively cover both `blit.dst_rect` and every `draw` rect.
    let pres_u: Vec<[u32; 4]> = present
        .iter()
        .map(|r| [r[0] as u32, r[1] as u32, r[2] as u32, r[3] as u32])
        .collect();
    let blit_dst = [blit.dst_x, blit.dst_y, blit.dst_x + blit.width, blit.dst_y + blit.height];
    assert!(
        pres_u.iter().any(|&p| rect_contains(p, blit_dst)),
        "present {pres_u:?} must conservatively cover blit dst {blit_dst:?}",
    );
}

#[test]
fn horizontal_sidebar_slide_with_resizing_panel_emits_horizontal_scroll_blit() {
    let size = (1920u32, 1080u32);
    let clear = [0.05, 0.06, 0.08, 1.0];
    let atlas = GlyphAtlas::default();

    let build = |sidebar_w: f32| -> Vec<Instance> {
        let mut out = Vec::new();
        // Window background + shrinking sidebar + resizing rounded main panel.
        out.push(rect(0.0, 0.0, 1920.0, 1080.0, [0.0; 4], clear, NO_CLIP));
        out.push(rect(0.0, 40.0, sidebar_w, 1020.0, [0.0; 4], [0.08, 0.09, 0.11, 1.0], NO_CLIP));
        let panel_w = 1912.0 - sidebar_w;
        out.push(rect(sidebar_w, 40.0, panel_w, 1020.0, [10.0; 4], [0.12, 0.13, 0.16, 1.0], NO_CLIP));
        let content_clip = [sidebar_w, 40.0, 1912.0, 1060.0];
        // Timeline rows sliding rigidly left with `sidebar_w`.
        for row in 0..24usize {
            let y = 64.0 + row as f32 * 40.0;
            out.push(rect(
                sidebar_w + 48.0,
                y,
                1400.0,
                30.0,
                [6.0; 4],
                [0.16, 0.17, 0.21, 1.0],
                content_clip,
            ));
            for col in 0..8usize {
                out.push(glyph(
                    sidebar_w + 64.0 + col as f32 * 140.0,
                    y + 8.0,
                    (row * 16 + col) as f32,
                    content_clip,
                ));
            }
        }
        out
    };

    let frame_a = build(252.0);
    let frame_b = build(240.0);
    let mut dmg = Damage::default();
    assert!(matches!(
        dmg.plan_with(None, &frame_a, size, clear, 1, atlas, [0.0; 2], true, false),
        Plan::All(_),
    ));
    let plan = dmg.plan_with(Some(&frame_a), &frame_b, size, clear, 1, atlas, [0.0; 2], true, false);
    let Plan::ScrollBlit { blit, draw, .. } = plan else {
        panic!("horizontal sidebar slide with resizing panel must emit Plan::ScrollBlit, got {plan:?}");
    };
    assert!(blit.is_valid_for(size));
    assert_eq!(blit.delta(), (-12, 0));
    assert!(blit.width >= 1200, "horizontal blit must cover sliding timeline width: {blit:?}");
    let draw_area: u64 = draw.iter().map(|&[_, _, w, h]| u64::from(w) * u64::from(h)).sum();
    let viewport_area = u64::from(size.0) * u64::from(size.1);
    assert!(
        (draw_area as f32) < 0.15 * viewport_area as f32,
        "horizontal slide redraw area must stay narrow (< 15%), got {draw_area} / {viewport_area} ({draw:?})",
    );
}

#[test]
fn scroll_blit_fails_closed_on_hazards_inplace_atlas_dirty_images_and_fractional_shift() {
    let size = (1280u32, 720u32);
    let clear = [0.06, 0.07, 0.09, 1.0];
    let clean = GlyphAtlas::default();
    let frame0 = build_vertical_scroll_scene(0.0);
    let frame1 = build_vertical_scroll_scene(24.0);

    // 1. BackdropBlur in stream -> fail closed (`Plan::All`).
    let blur = Instance {
        rect: [100.0, 100.0, 200.0, 120.0],
        params: [8.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let mut b0 = frame0.clone();
    let mut b1 = frame1.clone();
    b0.push(blur);
    b1.push(blur);
    let mut dmg = Damage::default();
    let _ = dmg.plan_with(None, &b0, size, clear, 1, clean, [0.0; 2], true, false);
    assert!(matches!(
        dmg.plan_with(Some(&b0), &b1, size, clear, 1, clean, [0.0; 2], true, false),
        Plan::All(_),
    ));

    // 2. Custom `Kind::Effect` -> fail closed (`Plan::All`).
    let effect = Instance {
        rect: [100.0, 100.0, 200.0, 120.0],
        params: [0.0, KIND_EFFECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let mut e0 = frame0.clone();
    let mut e1 = frame1.clone();
    e0.push(effect);
    e1.push(effect);
    let mut dmg = Damage::default();
    let _ = dmg.plan_with(None, &e0, size, clear, 1, clean, [0.0; 2], true, false);
    assert!(matches!(
        dmg.plan_with(Some(&e0), &e1, size, clear, 1, clean, [0.0; 2], true, false),
        Plan::All(_),
    ));

    // 3. Blurred `Kind::Layer` -> fail closed (`Plan::All`).
    let blur_layer = Instance::begin_layer([0.0, 48.0, 1280.0, 672.0], NO_CLIP, LayerSpec { blur: 4.0, ..Default::default() });
    let mut l0 = vec![blur_layer];
    l0.extend_from_slice(&frame0);
    l0.push(Instance::end_layer());
    let mut l1 = vec![blur_layer];
    l1.extend_from_slice(&frame1);
    l1.push(Instance::end_layer());
    let mut dmg = Damage::default();
    let _ = dmg.plan_with(None, &l0, size, clear, 1, clean, [0.0; 2], true, false);
    assert!(matches!(
        dmg.plan_with(Some(&l0), &l1, size, clear, 1, clean, [0.0; 2], true, false),
        Plan::All(_),
    ));

    // 4. In-place glyph atlas overwrite (`dirty_rows = true, rasterized == prev`) -> fail closed.
    let mut dmg = Damage::default();
    let _ = dmg.plan_with(None, &frame0, size, clear, 1, clean, [0.0; 2], true, false);
    let inplace = GlyphAtlas { resets: 0, rasterized: 0, dirty_rows: true, pending_fills: false };
    assert!(matches!(
        dmg.plan_with(Some(&frame0), &frame1, size, clear, 1, inplace, [0.0; 2], true, false),
        Plan::All(_),
    ));

    // 5. Newly rasterized glyphs entering viewport (`dirty_rows = true, rasterized > prev`) still blit.
    let mut dmg = Damage::default();
    let _ = dmg.plan_with(None, &frame0, size, clear, 1, clean, [0.0; 2], true, false);
    let new_glyphs = GlyphAtlas { resets: 0, rasterized: 12, dirty_rows: true, pending_fills: false };
    assert!(matches!(
        dmg.plan_with(Some(&frame0), &frame1, size, clear, 1, new_glyphs, [0.0; 2], true, false),
        Plan::ScrollBlit { .. },
    ));

    // 6. Dirty image inside an `El::cache` (`params[3] == 1.0`) layer -> `ImageDamage::Whole` -> fail closed.
    let mut cache_layer = Instance::begin_layer([0.0, 48.0, 1280.0, 672.0], NO_CLIP, LayerSpec::default());
    cache_layer.params[3] = 1.0;
    let cached_img = image_tile(64.0, 96.0, 64.0, 64.0, 0.0, [0.0, 0.0, 64.0, 64.0], NO_CLIP);
    let mut c0 = frame0.clone();
    c0.push(cache_layer);
    c0.push(cached_img);
    c0.push(Instance::end_layer());
    let mut c1 = frame1.clone();
    c1.push(cache_layer);
    c1.push(image_tile(64.0, 72.0, 64.0, 64.0, 0.0, [0.0, 0.0, 64.0, 64.0], NO_CLIP));
    c1.push(Instance::end_layer());
    let mut dmg = Damage::default();
    let _ = dmg.plan_with_images_and_whole(None, &c0, size, clear, 1, clean, [0.0; 2], true, false, &[]);
    let dirty_img = [DirtyAtlasRect { page: 0, rect: [0, 0, 64, 64], slot: [0, 0, 64, 64] }];
    assert!(matches!(
        dmg.plan_with_images_and_whole(Some(&c0), &c1, size, clear, 1, clean, [0.0; 2], true, false, &dirty_img).plan,
        Plan::All(_),
    ));

    // 7. Fractional subpixel shift (`dy = -12.5`) -> fail closed (`Plan::All`).
    let frac1 = build_vertical_scroll_scene(12.5);
    let mut dmg = Damage::default();
    let _ = dmg.plan_with(None, &frame0, size, clear, 1, clean, [0.0; 2], true, false);
    assert!(matches!(
        dmg.plan_with(Some(&frame0), &frac1, size, clear, 1, clean, [0.0; 2], true, false),
        Plan::All(_),
    ));
}

#[test]
fn sticky_header_and_floating_composer_carve_blit_and_preserve_clean_chrome() {
    let size = (1280u32, 720u32);
    let clear = [0.06, 0.07, 0.09, 1.0];
    let atlas = GlyphAtlas::default();

    let with_chrome = |scroll_y: f32| {
        let mut s = build_vertical_scroll_scene(scroll_y);
        // Sticky sub-header `[0..1280, 48..96]` and floating bottom composer `[120..1160, 620..712]`.
        s.push(rect(0.0, 48.0, 1280.0, 48.0, [0.0; 4], [0.14, 0.15, 0.18, 1.0], NO_CLIP));
        s.push(rect(120.0, 620.0, 1040.0, 92.0, [10.0; 4], [0.16, 0.17, 0.20, 1.0], NO_CLIP));
        s
    };

    let f0 = with_chrome(0.0);
    let f1 = with_chrome(24.0);
    let mut dmg = Damage::default();
    let _ = dmg.plan_with(None, &f0, size, clear, 1, atlas, [0.0; 2], true, false);
    let Plan::ScrollBlit { blit, .. } =
        dmg.plan_with(Some(&f0), &f1, size, clear, 1, atlas, [0.0; 2], true, false)
    else {
        panic!("scrolling between sticky header and bottom composer must stay on Plan::ScrollBlit");
    };
    assert_eq!(blit.delta(), (0, -24));
    assert!(blit.dst_y >= 96, "blit must carve below sticky header (y=96), got {blit:?}");
    assert!(
        blit.dst_y + blit.height <= 620,
        "blit must carve above floating composer (y=620), got {blit:?}",
    );
}

#[test]
fn allow_scroll_false_skips_scroll_planner_for_non_copy_targets() {
    let size = (1280u32, 720u32);
    let clear = [0.06, 0.07, 0.09, 1.0];
    let atlas = GlyphAtlas::default();
    let frame0 = build_vertical_scroll_scene(0.0);
    let frame1 = build_vertical_scroll_scene(24.0);

    let mut dmg = Damage::default();
    let _ = dmg.plan_with_images_and_whole_prefix_scroll_inline(
        None, &frame0, size, clear, 1, atlas, [0.0; 2], true, false, &[], 0, false,
    );
    let plan = dmg.plan_with_images_and_whole_prefix_scroll_inline(
        Some(&frame0), &frame1, size, clear, 1, atlas, [0.0; 2], true, false, &[], 0, false,
    );
    assert!(
        matches!(plan.plan, InlinePlan::All(_)),
        "non-copy targets (allow_scroll = false) must skip Plan::ScrollBlit, got {:?}",
        plan.plan,
    );
}

#[test]
fn shifted_layer_with_moving_clip_dirties_scope_exterior_outside_dst_rect() {
    let size = (1280u32, 720u32);
    let clear = [0.06, 0.07, 0.09, 1.0];
    let atlas = GlyphAtlas::default();

    // Base scroll scene plus a sticky top overlay (`y in 48..100`) that carves `dst_rect` below
    // `y = 100` (`src_rect` below `y = 124` for `dy = -24`). A shifted `Kind::Layer` carries a
    // wide clip `[0, 36 - scroll_y, 1280, 720]` that completely contains `dst_rect` (so its
    // interior clip proof succeeds) while enclosing a strictly STATIONARY child at `y in [8..36]`
    // above `vp_clip` (`y >= 48`), `dst_rect`, and `src_rect`. When `scroll_y` moves `0 -> 24`,
    // the layer clip uncovers `(250, 20)` on that stationary child, so only the layer's
    // unconditional exterior walk can dirty `(250, 20)`.
    let build = |scroll_y: f32| {
        let mut s = build_vertical_scroll_scene(scroll_y);
        // Sticky header carving `dst_rect` down to `y >= 100`.
        s.push(rect(0.0, 48.0, 1280.0, 52.0, [0.0; 4], [0.14, 0.15, 0.18, 1.0], NO_CLIP));
        let ly = 36.0 - scroll_y;
        let lclip = [0.0, ly, 1280.0, 720.0];
        s.push(Instance::begin_layer(
            [0.0, ly, 1280.0, 640.0],
            lclip,
            LayerSpec { opacity: 0.75, ..Default::default() },
        ));
        // Stationary child strictly inside `y in [8..36]` (above `vp_clip` `y >= 48`, `dst_rect`
        // `y >= 100`, and `src_rect` `y >= 124` so no scrolling row or padding can cover it).
        s.push(rect(200.0, 8.0, 200.0, 28.0, [0.0; 4], [0.4, 0.5, 0.8, 1.0], NO_CLIP));
        s.push(Instance::end_layer());
        s
    };

    let f0 = build(0.0);
    let f1 = build(24.0);
    let mut dmg = Damage::default();
    let _ = dmg.plan_with(None, &f0, size, clear, 1, atlas, [0.0; 2], true, false);
    let Plan::ScrollBlit { blit, draw, .. } =
        dmg.plan_with(Some(&f0), &f1, size, clear, 1, atlas, [0.0; 2], true, false)
    else {
        panic!("expected Plan::ScrollBlit for shifted in-place layer scene");
    };
    assert!(blit.dst_y >= 100, "blit must stay below sticky header, got {blit:?}");
    let ext_covered = draw.iter().any(|&[x, y, w, h]| {
        250 >= x && 250 < x + w && 20 >= y && 20 < y + h
    });
    assert!(
        ext_covered,
        "shifted layer exterior pixel (250, 20) on stationary child above vp_clip must be in draw={draw:?}",
    );
}

fn image_tile(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    page: f32,
    uv: [f32; 4],
    clip: [f32; 4],
) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [page, KIND_IMAGE, 0.0, 0.0],
        uv,
        clip,
        ..Instance::zeroed()
    }
}

fn build_photo_grid_scene(scroll_y: f32) -> Vec<Instance> {
    let vp_clip = [0.0, 0.0, 1080.0, 1920.0];
    let mut out = Vec::new();
    // Pure `Kind::Image` 4-column photo grid (`0` rects, `0` glyphs).
    for row in 0..12usize {
        let y = row as f32 * 240.0 - scroll_y;
        if y + 240.0 <= 0.0 || y >= 1920.0 {
            continue;
        }
        for col in 0..4usize {
            let x = 24.0 + col as f32 * 260.0;
            let tile_id = row * 4 + col;
            let page = (tile_id / 16) as f32;
            let slot_idx = tile_id % 16;
            let ux = (slot_idx % 4) as f32 * 256.0;
            let uy = (slot_idx / 4) as f32 * 256.0;
            out.push(image_tile(
                x,
                y + 4.0,
                252.0,
                232.0,
                page,
                [ux, uy, 256.0, 256.0],
                vp_clip,
            ));
        }
    }
    out
}

#[test]
fn pure_image_photo_grid_emits_scroll_blit_without_rects_or_glyphs() {
    let size = (1080u32, 1920u32);
    let clear = [0.04, 0.05, 0.07, 1.0];
    let atlas = GlyphAtlas::default();
    let frame0 = build_photo_grid_scene(0.0);
    let frame1 = build_photo_grid_scene(48.0);
    assert!(
        frame0.iter().all(|i| i.kind() == Some(Kind::Image)) && frame0.len() >= 8,
        "photo grid must contain only Kind::Image tiles (>= 8)",
    );

    let mut dmg = Damage::default();
    assert!(matches!(
        dmg.plan_with(None, &frame0, size, clear, 1, atlas, [0.0; 2], true, false),
        Plan::All(_),
    ));
    let Plan::ScrollBlit { blit, draw, present } =
        dmg.plan_with(Some(&frame0), &frame1, size, clear, 1, atlas, [0.0; 2], true, false)
    else {
        panic!("pure Kind::Image photo grid must emit Plan::ScrollBlit on integer scroll");
    };
    assert!(blit.is_valid_for(size));
    assert_eq!(blit.delta(), (0, -48));
    assert!(blit.height >= 1600, "blit must span most of the photo grid: {blit:?}");
    let draw_area: u64 = draw.iter().map(|&[_, _, w, h]| u64::from(w) * u64::from(h)).sum();
    let viewport_area = u64::from(size.0) * u64::from(size.1);
    assert!(
        (draw_area as f32) < 0.15 * viewport_area as f32,
        "photo-grid scroll draw strip must stay narrow (< 15%), got {draw_area} / {viewport_area} ({draw:?})",
    );
    assert!(!present.is_empty());
}

#[test]
fn scroll_blit_unions_dirty_image_tiles_and_fails_closed_on_whole_or_large_dirty() {
    let size = (1080u32, 1920u32);
    let clear = [0.04, 0.05, 0.07, 1.0];
    let atlas = GlyphAtlas::default();
    let frame0 = build_photo_grid_scene(0.0);
    let frame1 = build_photo_grid_scene(48.0);

    // 1. Single visible thumbnail uploading (`DirtyAtlasRect` on page 0, row 2 col 1 -> slot 9)
    //    stays on `Plan::ScrollBlit` and includes that tile's new screen bounds in `draw`.
    let dirty_tile = [DirtyAtlasRect {
        page: 0,
        rect: [256, 512, 256, 256],
        slot: [256, 512, 256, 256],
    }];
    let mut dmg = Damage::default();
    let _ = dmg.plan_with_images_and_whole(None, &frame0, size, clear, 1, atlas, [0.0; 2], true, false, &[]);
    let planned = dmg.plan_with_images_and_whole(
        Some(&frame0), &frame1, size, clear, 1, atlas, [0.0; 2], true, false, &dirty_tile,
    );
    let Plan::ScrollBlit { blit, draw, .. } = planned.plan else {
        panic!("single dirty thumbnail during photo-grid scroll must emit Plan::ScrollBlit, got {:?}", planned.plan);
    };
    assert_eq!(blit.delta(), (0, -48));
    assert!(planned.first_dirty_image.is_some());
    // Row 2 col 1 at `scroll_y = 48.0`: `x = 284..536`, `y = 436..668`.
    let tile_rect = [284u32, 436, 536, 668];
    let tile_covered = draw.iter().any(|&[x, y, w, h]| {
        rect_contains([x, y, x + w, y + h], tile_rect)
    });
    assert!(
        tile_covered,
        "dirty thumbnail rect {tile_rect:?} must be included in scroll draw={draw:?}",
    );

    // 2. Dirty rect on an unrelated page (`page: 7`, not sampled by any visible quad) still blits.
    let unrelated = [DirtyAtlasRect {
        page: 7,
        rect: [0, 0, 1024, 1024],
        slot: [0, 0, 1024, 1024],
    }];
    let mut dmg = Damage::default();
    let _ = dmg.plan_with_images_and_whole(None, &frame0, size, clear, 1, atlas, [0.0; 2], true, false, &[]);
    let planned_unrelated = dmg.plan_with_images_and_whole(
        Some(&frame0), &frame1, size, clear, 1, atlas, [0.0; 2], true, false, &unrelated,
    );
    assert!(matches!(planned_unrelated.plan, Plan::ScrollBlit { .. }));
    assert_eq!(planned_unrelated.first_dirty_image, None);

    // 3. Combined dirty image area `>= 45%` of viewport (all of page 0 + page 1 = 32 visible tiles)
    //    fails closed to `Plan::All`.
    let large_dirty = [
        DirtyAtlasRect { page: 0, rect: [0, 0, 1024, 1024], slot: [0, 0, 1024, 1024] },
        DirtyAtlasRect { page: 1, rect: [0, 0, 1024, 1024], slot: [0, 0, 1024, 1024] },
    ];
    let mut dmg = Damage::default();
    let _ = dmg.plan_with_images_and_whole(None, &frame0, size, clear, 1, atlas, [0.0; 2], true, false, &[]);
    let planned_large = dmg.plan_with_images_and_whole(
        Some(&frame0), &frame1, size, clear, 1, atlas, [0.0; 2], true, false, &large_dirty,
    );
    assert!(
        matches!(planned_large.plan, Plan::All(_)),
        "dirty image area >= 45% must fail closed to Plan::All, got {:?}",
        planned_large.plan,
    );

    // 4. Whole-atlas invalidation (`in_place = false`, matching `DirtyImages::Whole`) fails closed.
    let mut dmg = Damage::default();
    let _ = dmg.plan_with_images_and_whole(None, &frame0, size, clear, 1, atlas, [0.0; 2], true, false, &[]);
    let planned_whole = dmg.plan_with_images_and_whole(
        Some(&frame0), &frame1, size, clear, 1, atlas, [0.0; 2], false, false, &[],
    );
    assert!(
        matches!(planned_whole.plan, Plan::All(_)),
        "in_place=false (DirtyImages::Whole) must fail closed to Plan::All, got {:?}",
        planned_whole.plan,
    );
}
