//! Horizontal GPU [`Plan::ScrollBlit`] unit and pixel-exact verification tests:
//! centered pane slides with moving clips and bordered opaque panels, vertical-to-horizontal axis
//! fallback, diagonal rejection, shifted translucent-rect guards, and byte-for-byte pixel parity
//! against a fresh full repaint.

use bytemuck::Zeroable;

use super::*;
use crate::pixels::ImageAtlas;
use crate::render::cpu_boot::{Scene, Target, paint};
use crate::render::{KIND_RECT, NO_CLIP, ScrollBlit};
use crate::text::Atlas;

const CLEAR: [f32; 4] = [0.05, 0.06, 0.08, 1.0];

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

fn bordered_rect(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radii: [f32; 4],
    fill: [f32; 4],
    border: [f32; 4],
    clip: [f32; 4],
) -> Instance {
    Instance {
        rect: [x, y, w, h],
        radii,
        fill,
        border,
        params: [1.0, KIND_RECT, 0.0, 1.0],
        clip,
        ..Instance::zeroed()
    }
}

fn render_fresh(instances: &[Instance], size: (u32, u32)) -> Vec<u8> {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(instances, &atlas, &images, size, CLEAR).srgb_blend(true);
    let mut out = vec![0u8; (size.0 * size.1 * 4) as usize];
    paint(&scene, &mut Target::new(&mut out, size.0, size.1), 1)
        .expect("fresh CPU paint must succeed");
    out
}

/// Applies the exact GPU `ScrollBlit` contract to `kept` (copy `blit.src -> blit.dst`, then
/// overwrite only `draw` rects from `fresh`) and asserts zero differing pixels vs `fresh`.
fn assert_scroll_blit_pixel_exact(
    kept: &[u8],
    fresh: &[u8],
    size: (u32, u32),
    blit: ScrollBlit,
    draw: &[[u32; 4]],
    label: &str,
) {
    assert!(blit.is_valid_for(size), "{label}: invalid blit {blit:?}");
    let stride = (size.0 as usize) * 4;
    let mut sim = kept.to_vec();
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
        "{label}: horizontal ScrollBlit ({blit:?}, draw={draw:?}) differed from fresh full repaint in {diffs} pixels",
    );
}

/// Models `main-content` centered column shifting by `dx = sidebar_delta / 2` while its
/// container clip left edge moves by `sidebar_delta`, paired with 1 px bordered opaque panels
/// whose clips resize, plus 10 stray sidebar chips shifting vertically.
fn build_centered_pane_scene(
    size: (u32, u32),
    sidebar_w: f32,
    stray_dy: f32,
    panel_alpha: f32,
    translucent_badge: bool,
) -> Vec<Instance> {
    let (w, h) = (size.0 as f32, size.1 as f32);
    let mut out = Vec::new();
    out.push(rect(0.0, 0.0, w, h, [0.0; 4], CLEAR, NO_CLIP));
    let sidebar_clip = [0.0, 24.0, sidebar_w, h];
    out.push(bordered_rect(
        0.0,
        24.0,
        sidebar_w,
        h - 24.0,
        [0.0; 4],
        [0.08, 0.09, 0.11, 1.0],
        [0.20, 0.22, 0.26, 1.0],
        sidebar_clip,
    ));
    for k in 0..10usize {
        out.push(rect(
            8.0,
            34.0 + k as f32 * 20.0 + stray_dy,
            16.0,
            10.0,
            [2.0; 4],
            [0.22 + k as f32 * 0.03, 0.30, 0.44, 1.0],
            sidebar_clip,
        ));
    }
    let main_clip = [sidebar_w, 24.0, w, h];
    let panel_w = w - sidebar_w;
    out.push(bordered_rect(
        sidebar_w,
        24.0,
        panel_w,
        h - 24.0,
        [8.0; 4],
        [0.11, 0.12, 0.15, panel_alpha],
        [0.22, 0.24, 0.28, 1.0],
        main_clip,
    ));
    let col_w = 240.0f32;
    let col_x = sidebar_w + (panel_w - col_w) * 0.5;
    for row in 0..12usize {
        let y = 36.0 + row as f32 * 22.0;
        let shade = 0.16 + (row % 5) as f32 * 0.03;
        out.push(bordered_rect(
            col_x,
            y,
            col_w,
            18.0,
            [4.0; 4],
            [shade, 0.19, 0.25, 1.0],
            [0.32, 0.36, 0.44, 1.0],
            main_clip,
        ));
        for col in 0..4usize {
            let r = 0.28 + ((row * 13 + col * 29) % 50) as f32 * 0.01;
            let g = 0.34 + ((row * 17 + col * 11) % 40) as f32 * 0.01;
            out.push(rect(
                col_x + 8.0 + col as f32 * 56.0,
                y + 4.0,
                46.0,
                10.0,
                [2.0; 4],
                [r, g, 0.62, 1.0],
                main_clip,
            ));
        }
    }
    if translucent_badge {
        out.push(rect(col_x + 12.0, 44.0, 28.0, 12.0, [3.0; 4], [0.9, 0.5, 0.2, 0.5], main_clip));
    }
    out
}

#[test]
fn horizontal_centered_pane_slide_scroll_blit_matches_fresh_full_repaint_pixel_for_pixel() {
    let size = (480u32, 320u32);
    let atlas = GlyphAtlas::default();

    // 1. Rightward slide (sidebar widens +24 px -> centered column shifts dx = +12 px) even with
    //    10 stray vertical sidebar chips: vertical fails, horizontal succeeds with 0 pixel drift.
    let f0 = build_centered_pane_scene(size, 72.0, 0.0, 1.0, false);
    let f1 = build_centered_pane_scene(size, 96.0, -8.0, 1.0, false);
    let mut dmg = Damage::default();
    let _ = dmg.plan_with(None, &f0, size, CLEAR, 1, atlas, [0.0; 2], true, false);
    let plan = dmg.plan_with(Some(&f0), &f1, size, CLEAR, 1, atlas, [0.0; 2], true, false);
    let Plan::ScrollBlit { blit, draw, .. } = plan else {
        panic!("rightward centered horizontal slide must emit Plan::ScrollBlit, got {plan:?}");
    };
    assert_eq!(blit.delta(), (12, 0));
    assert!(blit.width >= 220, "horizontal blit must cover centered column: {blit:?}");
    let draw_area: u64 = draw.iter().map(|&[_, _, w, h]| u64::from(w) * u64::from(h)).sum();
    let viewport_area = u64::from(size.0) * u64::from(size.1);
    assert!(
        (draw_area as f32) < 0.35 * viewport_area as f32,
        "rightward horizontal slide redraw area must stay narrow, got {draw_area} / {viewport_area} ({draw:?})",
    );
    let kept0 = render_fresh(&f0, size);
    let fresh1 = render_fresh(&f1, size);
    assert_scroll_blit_pixel_exact(&kept0, &fresh1, size, blit, &draw, "rightward dx=+12");

    // 2. Leftward slide (sidebar narrows -24 px -> centered column shifts dx = -12 px): 0 pixel drift.
    let mut dmg_l = Damage::default();
    let _ = dmg_l.plan_with(None, &f1, size, CLEAR, 1, atlas, [0.0; 2], true, false);
    let Plan::ScrollBlit { blit: blit_l, draw: draw_l, .. } =
        dmg_l.plan_with(Some(&f1), &f0, size, CLEAR, 1, atlas, [0.0; 2], true, false)
    else {
        panic!("leftward centered horizontal slide must emit Plan::ScrollBlit");
    };
    assert_eq!(blit_l.delta(), (-12, 0));
    assert_scroll_blit_pixel_exact(&fresh1, &kept0, size, blit_l, &draw_l, "leftward dx=-12");

    // 3. Shifted small translucent badge inside horizontal slide is never blitted stale (marked dirty
    //    and repainted cleanly) -> 0 differing pixels against fresh full repaint.
    let tb0 = build_centered_pane_scene(size, 72.0, 0.0, 1.0, true);
    let tb1 = build_centered_pane_scene(size, 96.0, 0.0, 1.0, true);
    let mut dmg_tb = Damage::default();
    let _ = dmg_tb.plan_with(None, &tb0, size, CLEAR, 1, atlas, [0.0; 2], true, false);
    let Plan::ScrollBlit { blit: blit_tb, draw: draw_tb, .. } =
        dmg_tb.plan_with(Some(&tb0), &tb1, size, CLEAR, 1, atlas, [0.0; 2], true, false)
    else {
        panic!("horizontal slide with small translucent badge should still ScrollBlit cleanly");
    };
    assert_eq!(blit_tb.delta(), (12, 0));
    let kept_tb0 = render_fresh(&tb0, size);
    let fresh_tb1 = render_fresh(&tb1, size);
    assert_scroll_blit_pixel_exact(
        &kept_tb0,
        &fresh_tb1,
        size,
        blit_tb,
        &draw_tb,
        "small shifted translucent badge",
    );
}

#[test]
fn scroll_blit_rejects_diagonal_shifts_shifted_translucent_rects_fractional_dx_and_translucent_panels() {
    let size = (480u32, 320u32);
    let atlas = GlyphAtlas::default();

    // 1. Simultaneous diagonal translation (dx = +12, dy = +16) MUST be rejected.
    let build_grid = |ox: f32, oy: f32, alpha: f32, border_alpha: f32| -> Vec<Instance> {
        let mut out = vec![rect(0.0, 0.0, 480.0, 320.0, [0.0; 4], CLEAR, NO_CLIP)];
        let clip = [16.0, 16.0, 464.0, 304.0];
        for row in 0..8usize {
            for col in 0..4usize {
                let x = 24.0 + col as f32 * 96.0 + ox;
                let y = 24.0 + row as f32 * 30.0 + oy;
                let r = 0.2 + ((row * 11 + col * 23) % 60) as f32 * 0.01;
                if border_alpha < 1.0 {
                    out.push(bordered_rect(
                        x,
                        y,
                        84.0,
                        22.0,
                        [4.0; 4],
                        [r, 0.35, 0.55, alpha],
                        [0.8, 0.8, 0.9, border_alpha],
                        clip,
                    ));
                } else {
                    out.push(rect(x, y, 84.0, 22.0, [4.0; 4], [r, 0.35, 0.55, alpha], clip));
                }
            }
        }
        out
    };

    let d0 = build_grid(0.0, 0.0, 1.0, 1.0);
    let d1 = build_grid(12.0, 16.0, 1.0, 1.0);
    let mut dmg_diag = Damage::default();
    let _ = dmg_diag.plan_with(None, &d0, size, CLEAR, 1, atlas, [0.0; 2], true, false);
    assert!(
        !matches!(
            dmg_diag.plan_with(Some(&d0), &d1, size, CLEAR, 1, atlas, [0.0; 2], true, false),
            Plan::ScrollBlit { .. }
        ),
        "simultaneous diagonal translation (dx=12, dy=16) must never emit Plan::ScrollBlit",
    );

    // 2. Shifted translucent rectangles (fill.a = 0.6) MUST NOT vote or blit as shifted.
    let tr0 = build_grid(0.0, 0.0, 0.6, 1.0);
    let tr1 = build_grid(12.0, 0.0, 0.6, 1.0);
    let mut dmg_tr = Damage::default();
    let _ = dmg_tr.plan_with(None, &tr0, size, CLEAR, 1, atlas, [0.0; 2], true, false);
    assert!(
        !matches!(
            dmg_tr.plan_with(Some(&tr0), &tr1, size, CLEAR, 1, atlas, [0.0; 2], true, false),
            Plan::ScrollBlit { .. }
        ),
        "shifted translucent rectangles must never emit Plan::ScrollBlit",
    );

    // 3. Shifted rectangles with translucent borders (border.a = 0.5) MUST NOT vote or blit.
    let tb0 = build_grid(0.0, 0.0, 1.0, 0.5);
    let tb1 = build_grid(12.0, 0.0, 1.0, 0.5);
    let mut dmg_tb = Damage::default();
    let _ = dmg_tb.plan_with(None, &tb0, size, CLEAR, 1, atlas, [0.0; 2], true, false);
    assert!(
        !matches!(
            dmg_tb.plan_with(Some(&tb0), &tb1, size, CLEAR, 1, atlas, [0.0; 2], true, false),
            Plan::ScrollBlit { .. }
        ),
        "shifted rectangles with translucent borders must never emit Plan::ScrollBlit",
    );

    // 4. Fractional horizontal shift (dx = +12.5 px) and translucent resizing panel (alpha = 0.85)
    //    must both fail closed.
    let f0 = build_centered_pane_scene(size, 72.0, 0.0, 1.0, false);
    let f_frac = build_centered_pane_scene(size, 97.0, 0.0, 1.0, false);
    let mut dmg_f = Damage::default();
    let _ = dmg_f.plan_with(None, &f0, size, CLEAR, 1, atlas, [0.0; 2], true, false);
    assert!(
        !matches!(
            dmg_f.plan_with(Some(&f0), &f_frac, size, CLEAR, 1, atlas, [0.0; 2], true, false),
            Plan::ScrollBlit { .. }
        ),
        "fractional horizontal dx = 12.5 must not emit Plan::ScrollBlit",
    );

    let t0 = build_centered_pane_scene(size, 72.0, 0.0, 0.85, false);
    let t1 = build_centered_pane_scene(size, 96.0, 0.0, 0.85, false);
    let mut dmg_t = Damage::default();
    let _ = dmg_t.plan_with(None, &t0, size, CLEAR, 1, atlas, [0.0; 2], true, false);
    assert!(
        !matches!(
            dmg_t.plan_with(Some(&t0), &t1, size, CLEAR, 1, atlas, [0.0; 2], true, false),
            Plan::ScrollBlit { .. }
        ),
        "translucent resizing panel covering sliding column must not emit Plan::ScrollBlit",
    );
}
