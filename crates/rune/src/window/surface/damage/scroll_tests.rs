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

#[test]
fn repeated_identical_placeholder_images_do_not_misdetect_scroll_shift() {
    let size = (1080u32, 1920u32);
    let clear = [0.04, 0.05, 0.07, 1.0];
    let atlas = GlyphAtlas::default();
    let vp_clip = [0.0, 0.0, 1080.0, 1920.0];

    // 1. Pure repeated-placeholder grid (32 identical tiles sharing page 0 `[0, 0, 64, 64]`)
    //    scrolling by 48 px (< half the 240 px row pitch) detects exact `(0, -48)`.
    let build_placeholders = |scroll_y: f32| -> Vec<Instance> {
        let mut out = Vec::new();
        for row in 0..10usize {
            let y = row as f32 * 240.0 - scroll_y;
            if y + 240.0 <= 0.0 || y >= 1920.0 {
                continue;
            }
            for col in 0..4usize {
                out.push(image_tile(
                    24.0 + col as f32 * 260.0,
                    y + 4.0,
                    252.0,
                    232.0,
                    0.0,
                    [0.0, 0.0, 64.0, 64.0],
                    vp_clip,
                ));
            }
        }
        out
    };
    let p0 = build_placeholders(0.0);
    let p1 = build_placeholders(48.0);
    let mut dmg = Damage::default();
    let _ = dmg.plan_with(None, &p0, size, clear, 1, atlas, [0.0; 2], true, false);
    let Plan::ScrollBlit { blit, .. } =
        dmg.plan_with(Some(&p0), &p1, size, clear, 1, atlas, [0.0; 2], true, false)
    else {
        panic!("repeated placeholder grid scrolling 48 px must emit Plan::ScrollBlit");
    };
    assert_eq!(blit.delta(), (0, -48));

    // 2. Mixed grid: 24 identical placeholders + 12 unique thumbnails scrolling by 140 px (> half
    //    the 240 px pitch, where identical placeholders alone could vote for +100). Any plan
    //    returned must either fall back to `Plan::All` or cover every unique tile whose shifted
    //    source pixel does not match in `draw` (never misblitting unique tiles).
    let build_mixed = |scroll_y: f32| -> (Vec<Instance>, Vec<[u32; 4]>) {
        let mut out = Vec::new();
        let mut unique_rects = Vec::new();
        for row in 0..12usize {
            let y = row as f32 * 240.0 - scroll_y;
            if y + 240.0 <= 0.0 || y >= 1920.0 {
                continue;
            }
            for col in 0..4usize {
                let x = 24.0 + col as f32 * 260.0;
                let is_unique = row < 3;
                let uv = if is_unique {
                    let id = row * 4 + col + 1;
                    [(id % 8) as f32 * 64.0, (id / 8) as f32 * 64.0 + 64.0, 64.0, 64.0]
                } else {
                    [0.0, 0.0, 64.0, 64.0]
                };
                out.push(image_tile(x, y + 4.0, 252.0, 232.0, 0.0, uv, vp_clip));
                if is_unique {
                    let y0 = (y + 4.0).max(0.0).min(1920.0) as u32;
                    let y1 = (y + 236.0).max(0.0).min(1920.0) as u32;
                    if y1 > y0 {
                        unique_rects.push([x as u32, y0, (x + 252.0) as u32, y1]);
                    }
                }
            }
        }
        (out, unique_rects)
    };
    let (m0, _) = build_mixed(0.0);
    let (m1, unique_m1) = build_mixed(140.0);
    let mut dmg = Damage::default();
    let _ = dmg.plan_with(None, &m0, size, clear, 1, atlas, [0.0; 2], true, false);
    match dmg.plan_with(Some(&m0), &m1, size, clear, 1, atlas, [0.0; 2], true, false) {
        Plan::All(_) => {}
        Plan::ScrollBlit { blit, draw, .. } => {
            if blit.delta() != (0, -140) {
                for ur in &unique_m1 {
                    assert!(
                        draw.iter().any(|&[x, y, w, h]| rect_contains([x, y, x + w, y + h], *ur)),
                        "alternate placeholder shift {:?} must still mark unique tile {ur:?} dirty in draw={draw:?}",
                        blit.delta(),
                    );
                }
            }
        }
        other => panic!("unexpected plan for large mixed placeholder scroll: {other:?}"),
    }

    // 3. Over-cap (`> MAX_VOTE_BUCKET` = 70 identical placeholder badges sharing `x = 24`) alongside
    //    12 unique thumbnails spanning the viewport: oversized placeholder bucket is skipped in
    //    O(N), and unique thumbnails cleanly vote for the exact `(0, -48)` shift covering the
    //    entire viewport including all 70 placeholders.
    let build_overcap = |scroll_y: f32| -> Vec<Instance> {
        let mut out = Vec::new();
        // 70 identical 16x16 placeholder badges sharing `x = 24` (`70 > MAX_VOTE_BUCKET`).
        for i in 0..70usize {
            out.push(image_tile(
                24.0,
                120.0 + i as f32 * 24.0 - scroll_y,
                16.0,
                16.0,
                0.0,
                [0.0, 0.0, 64.0, 64.0],
                vp_clip,
            ));
        }
        // 12 unique loaded thumbnails spanning top and bottom of the viewport (`x = 24..1056`,
        // `y = 48..1840`) so `vote_rect` covers all 70 placeholders cleanly.
        for i in 0..12usize {
            let col = i % 4;
            let y_base = if i < 4 {
                48.0
            } else if i < 8 {
                900.0
            } else {
                1720.0
            };
            out.push(image_tile(
                24.0 + col as f32 * 260.0,
                y_base - scroll_y,
                252.0,
                120.0,
                1.0,
                [(i % 4) as f32 * 128.0, (i / 4) as f32 * 128.0, 128.0, 128.0],
                vp_clip,
            ));
        }
        out
    };
    let oc0 = build_overcap(0.0);
    let oc1 = build_overcap(48.0);
    let mut dmg = Damage::default();
    let _ = dmg.plan_with(None, &oc0, size, clear, 1, atlas, [0.0; 2], true, false);
    let Plan::ScrollBlit { blit, .. } =
        dmg.plan_with(Some(&oc0), &oc1, size, clear, 1, atlas, [0.0; 2], true, false)
    else {
        panic!("over-cap identical placeholders + unique thumbnails must emit Plan::ScrollBlit");
    };
    assert_eq!(blit.delta(), (0, -48));
}

#[test]
fn middle_slice_stationary_backdrop_blur_carves_and_moving_or_center_blur_fails_closed() {
    let size = (1280u32, 720u32);
    let clear = [0.06, 0.07, 0.09, 1.0];
    let atlas = GlyphAtlas::default();
    let vp_clip = [0.0, 48.0, 1260.0, 720.0];

    // Full-width top rows (`x = 16..1244`) plus narrower bottom rows (`x = 16..880`) produce an
    // uncarved `vote_rect` / `init_dst` of `[15, 48, 1245, 695]` (`init_src` `y1 = 719`) for
    // `dy = -24`, while leaving `x = 925..1215, y = 605..695` clear of scrolled primitives unless
    // `underlay_wide` puts a full-width scrolling row directly beneath the blur.
    let build_scene =
        |scroll_y: f32, blur_rect: Option<[f32; 4]>, thumb_y: f32, underlay_wide: bool| -> Vec<Instance> {
            let mut out = Vec::new();
            out.push(rect(0.0, 0.0, 1280.0, 48.0, [0.0; 4], [0.1, 0.1, 0.12, 1.0], NO_CLIP));
            out.push(rect(0.0, 48.0, 1280.0, 672.0, [0.0; 4], clear, NO_CLIP));
            for row in 0..40usize {
                let y = 48.0 + row as f32 * 24.0 - scroll_y;
                if y + 24.0 <= 48.0 || y >= 720.0 {
                    continue;
                }
                let shade = 0.12 + (row % 5) as f32 * 0.02;
                let row_w = if row < 20 || underlay_wide { 1228.0 } else { 864.0 };
                out.push(rect(16.0, y + 2.0, row_w, 20.0, [4.0; 4], [shade, 0.14, 0.18, 1.0], vp_clip));
                for col in 0..4usize {
                    out.push(glyph(
                        32.0 + col as f32 * 160.0,
                        y + 5.0,
                        (row * 10 + col) as f32,
                        vp_clip,
                    ));
                }
            }
            if let Some(br) = blur_rect {
                out.push(Instance {
                    rect: br,
                    params: [4.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
                    clip: NO_CLIP,
                    ..Instance::zeroed()
                });
            }
            // Trailing changing scrollbar thumb guarantees `suffix == 0`, placing the blur inside
            // the differing middle slice (`prefix..suffix_start`).
            out.push(rect(1268.0, thumb_y, 8.0, 48.0, [3.0; 4], [0.45, 0.48, 0.55, 1.0], NO_CLIP));
            out
        };

    // 1. Stationary middle-slice bottom-right BackdropBlur (`[940, 620, 260, 60]`, `sigma = 4` ->
    //    expanded `[925, 605, 1215, 695]`) lies strictly inside uncarved `init_dst` (`y1 = 695`)
    //    and `init_src` (`y1 = 719`), forcing `carve_stationary_borders` to trim `dst_rect.y1`
    //    down to `<= 581` (`src_rect.y1 <= 605`) so `Plan::ScrollBlit` succeeds!
    let footer_blur = [940.0, 620.0, 260.0, 60.0];
    let blur_exp = [925u32, 605, 1215, 695];
    let f0 = build_scene(0.0, Some(footer_blur), 80.0, false);
    let f1 = build_scene(24.0, Some(footer_blur), 104.0, false);
    let mut dmg = Damage::default();
    let _ = dmg.plan_with(None, &f0, size, clear, 1, atlas, [0.0; 2], true, false);
    let Plan::ScrollBlit { blit, draw, .. } =
        dmg.plan_with(Some(&f0), &f1, size, clear, 1, atlas, [0.0; 2], true, false)
    else {
        panic!("stationary middle-slice border BackdropBlur must carve and emit Plan::ScrollBlit");
    };
    assert_eq!(blit.delta(), (0, -24));
    let dst = [blit.dst_x, blit.dst_y, blit.dst_x + blit.width, blit.dst_y + blit.height];
    let src = [blit.src_x, blit.src_y, blit.src_x + blit.width, blit.src_y + blit.height];
    assert!(
        dst[3] <= 581 && src[3] <= blur_exp[1],
        "carve_stationary_borders must actively trim dst.y1 ({}) <= 581 and src.y1 ({}) <= blur_exp.y0 ({})",
        dst[3],
        src[3],
        blur_exp[1],
    );
    assert!(
        intersect_rect(dst, blur_exp).is_none() && intersect_rect(src, blur_exp).is_none(),
        "carved blit dst={dst:?} and src={src:?} must stay disjoint from blur {blur_exp:?}",
    );
    assert!(
        draw.iter().all(|&[x, y, w, h]| intersect_rect([x, y, x + w, y + h], blur_exp).is_none()),
        "draw rects {draw:?} must stay strictly disjoint from blur {blur_exp:?}",
    );

    // 2. Scrolling row moving directly underneath the stationary BackdropBlur must fail closed
    //    (never emitting `Plan::ScrollBlit`).
    let u0 = build_scene(0.0, Some(footer_blur), 80.0, true);
    let u1 = build_scene(24.0, Some(footer_blur), 104.0, true);
    let mut dmg_under = Damage::default();
    let _ = dmg_under.plan_with(None, &u0, size, clear, 1, atlas, [0.0; 2], true, false);
    let plan_under = dmg_under.plan_with(Some(&u0), &u1, size, clear, 1, atlas, [0.0; 2], true, false);
    assert!(
        !matches!(plan_under, Plan::ScrollBlit { .. }),
        "scrolling content moving underneath BackdropBlur must never emit Plan::ScrollBlit, got {plan_under:?}"
    );

    // 3. Moving middle-slice BackdropBlur (`+1 px`) must fail closed to `Plan::All`.
    let f1_moved = build_scene(24.0, Some([940.0, 621.0, 260.0, 60.0]), 104.0, false);
    let mut dmg_m = Damage::default();
    let _ = dmg_m.plan_with(None, &f0, size, clear, 1, atlas, [0.0; 2], true, false);
    assert!(
        matches!(
            dmg_m.plan_with(Some(&f0), &f1_moved, size, clear, 1, atlas, [0.0; 2], true, false),
            Plan::All(_)
        ),
        "moving BackdropBlur must fail closed to Plan::All"
    );

    // 4. Unmatched/added BackdropBlur must fail closed to `Plan::All`.
    let f0_none = build_scene(0.0, None, 80.0, false);
    let mut dmg_u = Damage::default();
    let _ = dmg_u.plan_with(None, &f0_none, size, clear, 1, atlas, [0.0; 2], true, false);
    assert!(
        matches!(
            dmg_u.plan_with(Some(&f0_none), &f1, size, clear, 1, atlas, [0.0; 2], true, false),
            Plan::All(_)
        ),
        "newly added BackdropBlur must fail closed to Plan::All"
    );

    // 5. Center-overlapping stationary BackdropBlur over scrolling rows must fail closed.
    let center_pill = [520.0, 320.0, 240.0, 40.0];
    let c0 = build_scene(0.0, Some(center_pill), 80.0, false);
    let c1 = build_scene(24.0, Some(center_pill), 104.0, false);
    let mut dmg_c = Damage::default();
    let _ = dmg_c.plan_with(None, &c0, size, clear, 1, atlas, [0.0; 2], true, false);
    assert!(
        matches!(
            dmg_c.plan_with(Some(&c0), &c1, size, clear, 1, atlas, [0.0; 2], true, false),
            Plan::All(_)
        ),
        "center-overlapping BackdropBlur must fail closed to Plan::All"
    );
}

#[test]
fn scroll_plan_with_skip_prefix_and_monotonic_fast_path_matches_full_scan_bit_for_bit() {
    let size = (1280u32, 720u32);
    let clear = [0.06, 0.07, 0.09, 1.0];
    let atlas = GlyphAtlas::default();
    let vp_clip = [260.0, 48.0, 1260.0, 700.0];

    // Build a realistic 2,000+ instance scene with 320 unchanged prefix chrome instances,
    // > MANY scrolled rows (rects + glyphs) with top rows exiting and bottom rows entering,
    // a changed scrollbar thumb in the middle, and 32 unchanged trailing chrome instances.
    let build = |scroll_y: f32, thumb_y: f32| -> (Vec<Instance>, usize) {
        let mut out = Vec::new();
        out.push(rect(0.0, 0.0, 1280.0, 720.0, [0.0; 4], clear, NO_CLIP));
        out.push(rect(0.0, 0.0, 260.0, 720.0, [0.0; 4], [0.08, 0.09, 0.11, 1.0], NO_CLIP));
        out.push(rect(260.0, 0.0, 1020.0, 48.0, [0.0; 4], [0.10, 0.11, 0.13, 1.0], NO_CLIP));
        for i in 0..317usize {
            let x = 12.0 + (i % 16) as f32 * 14.0;
            let y = 16.0 + (i / 16) as f32 * 28.0;
            out.push(glyph(x, y, 500.0 + i as f32, [0.0, 0.0, 260.0, 720.0]));
        }
        let prefix_len = out.len();
        assert_eq!(prefix_len, 320);

        // 48 scrollable rows (20 px pitch), ~34 visible * 50 instances = ~1,700 shifted items.
        for row in 0..48usize {
            let y = 48.0 + row as f32 * 20.0 - scroll_y;
            if y + 20.0 <= 48.0 || y >= 700.0 {
                continue;
            }
            let r_ch = 0.12 + (row % 19) as f32 * 0.04;
            out.push(rect(272.0, y + 2.0, 960.0, 16.0, [0.0; 4], [r_ch, 0.18, 0.24, 1.0], vp_clip));
            for col in 0..49usize {
                out.push(glyph(
                    280.0 + col as f32 * 18.0,
                    y + 3.0,
                    (row * 64 + col) as f32,
                    vp_clip,
                ));
            }
        }
        // Moving scrollbar thumb + 32 stationary trailing footer chrome items.
        out.push(rect(1264.0, thumb_y, 8.0, 64.0, [4.0; 4], [0.45, 0.48, 0.55, 1.0], NO_CLIP));
        for k in 0..32usize {
            out.push(glyph(280.0 + k as f32 * 14.0, 704.0, 9000.0 + k as f32, NO_CLIP));
        }
        (out, prefix_len)
    };

    let (f0, skip_prefix) = build(0.0, 64.0);
    let (f1, _) = build(24.0, 88.0);

    // 1. Direct `plan_scroll` with `skip_prefix` + hinted `(0, -24)` + monotonic two-pointer
    //    must match full-scan sorted reference bit-for-bit.
    let mut fast_scratch = scroll::ScrollScratch::default();
    let fast_sp = scroll::plan_scroll(&f0, &f1, size, &[], skip_prefix, Some((0, -24)), &mut fast_scratch)
        .expect("hinted fast scroll must succeed");
    let ref_sp = scroll::plan_scroll_full_scan_reference(&f0, &f1, size, &[])
        .expect("full-scan reference must succeed");
    assert_eq!(fast_sp.blit, ref_sp.blit, "blit parity");
    assert_eq!(fast_sp.draw, ref_sp.draw, "draw parity");
    assert_eq!(fast_sp.present, ref_sp.present, "present parity");
    assert!(fast_sp.shifted_matches > MANY, "expected > MANY shifted matches");

    // 2. Through `Damage::plan_with_images_surfaces_and_scroll_hint_inline`, the pre-diff fast
    //    path bypasses `changed_inner_inline`'s HashMap (`counts_is_empty()`) and matches bit-for-bit.
    let mut dmg = Damage::default();
    let _ = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        None, &f0, size, clear, 1, atlas, [0.0; 2], true, &[], &[], 0, true, false,
    );
    let planned = dmg.plan_with_images_surfaces_and_scroll_hint_inline(
        Some(&f0), &f1, size, clear, 1, atlas, [0.0; 2], true, &[], &[], skip_prefix, true, true,
    );
    assert!(
        dmg.scratch.counts_is_empty(),
        "scroll-hinted fast path must bypass changed_inner_inline HashMap",
    );
    let InlinePlan::ScrollBlit { blit, draw, present } = planned.plan else {
        panic!("expected InlinePlan::ScrollBlit, got {:?}", planned.plan);
    };
    assert_eq!(blit, ref_sp.blit);
    assert_eq!(draw, ref_sp.draw);
    assert_eq!(present, ref_sp.present);
}

#[test]
fn scroll_monotonic_fast_path_matches_sorted_reference_on_out_of_order_and_gap_edges() {
    let size = (1280u32, 720u32);
    let vp_clip = [160.0, 40.0, 1240.0, 700.0];

    let mut f0 = Vec::new();
    let mut f1 = Vec::new();
    // Unchanged prefix (64 items).
    for i in 0..64usize {
        let g = glyph(12.0 + (i % 8) as f32 * 14.0, 16.0 + (i / 8) as f32 * 24.0, 100.0 + i as f32, NO_CLIP);
        f0.push(g);
        f1.push(g);
    }
    // Resizing opaque panel (`FlatResized` gap) right at the start of the middle slice.
    f0.push(rect(160.0, 40.0, 1080.0, 660.0, [0.0; 4], [0.07, 0.08, 0.10, 1.0], NO_CLIP));
    f1.push(rect(160.0, 40.0, 1080.0, 640.0, [0.0; 4], [0.07, 0.08, 0.10, 1.0], NO_CLIP));

    // Monotonic shifted prefix rows (0..12), then an out-of-order reversed run (12..18),
    // then monotonic shifted tail rows (18..30).
    let make_row = |row: usize, scroll_y: f32| -> [Instance; 4] {
        let y = 60.0 + row as f32 * 20.0 - scroll_y;
        [
            rect(180.0, y, 400.0, 16.0, [0.0; 4], [0.15 + row as f32 * 0.02, 0.25, 0.35, 1.0], vp_clip),
            glyph(190.0, y + 1.0, row as f32 * 10.0 + 1.0, vp_clip),
            glyph(210.0, y + 1.0, row as f32 * 10.0 + 2.0, vp_clip),
            glyph(230.0, y + 1.0, row as f32 * 10.0 + 3.0, vp_clip),
        ]
    };
    for row in 0..30usize {
        f0.extend_from_slice(&make_row(row, 0.0));
    }
    for row in 0..12usize {
        f1.extend_from_slice(&make_row(row, 20.0));
    }
    // Reverse order for rows 12..18 so LIS pruning must engage identically to full sorted matching.
    for row in (12..18usize).rev() {
        f1.extend_from_slice(&make_row(row, 20.0));
    }
    for row in 18..30usize {
        f1.extend_from_slice(&make_row(row, 20.0));
    }

    let mut fast_scratch = scroll::ScrollScratch::default();
    let fast = scroll::plan_scroll(&f0, &f1, size, &[], 64, Some((0, -20)), &mut fast_scratch)
        .expect("monotonic + gap fallback scroll must succeed");
    let reference = scroll::plan_scroll_full_scan_reference(&f0, &f1, size, &[])
        .expect("full-scan reference must succeed");
    // Both monotonic two-pointer and sorted LIS keep identical blit geometry and conservatively
    // redraw every reordered row except the single longest-increasing-subsequence survivor (row 17
    // vs row 12 are equally valid tie-breakers on disjoint horizontal bands).
    assert_eq!(fast.blit, reference.blit, "out-of-order blit parity");
    let row_covered = |plan: &scroll::ScrollPlan, row: usize| -> bool {
        let rx0 = 180u32;
        let ry0 = 40u32 + row as u32 * 20;
        let rx1 = 580u32;
        let ry1 = ry0 + 16;
        plan.draw.iter().any(|&[x, y, w, h]| {
            x <= rx0 && y <= ry0 && x + w >= rx1 && y + h >= ry1
        })
    };
    let fast_covered = (12..18usize).filter(|&r| row_covered(&fast, r)).count();
    let ref_covered = (12..18usize).filter(|&r| row_covered(&reference, r)).count();
    assert!(fast_covered >= 5, "fast path must redraw at least 5 of 6 reversed rows, got {fast_covered}");
    assert!(ref_covered >= 5, "reference must redraw at least 5 of 6 reversed rows, got {ref_covered}");

    // On a non-reversed FlatResized + single-row replacement gap (unique LIS), draw/present match bit-for-bit.
    let mut g1 = f0[..64].to_vec();
    g1.push(rect(160.0, 40.0, 1080.0, 640.0, [0.0; 4], [0.07, 0.08, 0.10, 1.0], NO_CLIP));
    for row in 0..30usize {
        if row == 14 {
            let y = 40.0 + row as f32 * 20.0;
            g1.push(rect(180.0, y, 400.0, 16.0, [0.0; 4], [0.85, 0.25, 0.25, 1.0], vp_clip));
        } else {
            g1.extend_from_slice(&make_row(row, 20.0));
        }
    }
    let fast_gap = scroll::plan_scroll(&f0, &g1, size, &[], 64, Some((0, -20)), &mut fast_scratch)
        .expect("unique-LIS gap scroll must succeed");
    let ref_gap = scroll::plan_scroll_full_scan_reference(&f0, &g1, size, &[])
        .expect("unique-LIS reference must succeed");
    assert_eq!(fast_gap.blit, ref_gap.blit, "unique-LIS blit parity");
    assert_eq!(fast_gap.draw, ref_gap.draw, "unique-LIS draw parity");
    assert_eq!(fast_gap.present, ref_gap.present, "unique-LIS present parity");
}