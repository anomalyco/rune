use bytemuck::Zeroable;

use super::{Prev, ScrollBlit, ScrollScratch, UploadPlan, blit_for, key, movable, moved_by, plan};
use rune_image::pixels::ImageAtlas;
use crate::{CpuPainter, Scene, Target, bin::Bins, image_stamps::ImageStamps, paint, raster::Spawn};
use rune_paint::{
    Instance, KIND_BACKDROP_BLUR, KIND_GLYPH, KIND_IMAGE, KIND_LAYER, KIND_RECT, KIND_SEGMENT,
    KIND_TRIANGLE, Kind, NO_CLIP,
};
use rune_text::Atlas;

fn at(kind: f32) -> Instance {
    Instance {
        rect: [8.0, 40.0, 30.0, 12.0],
        fill: [1.0; 4],
        params: [0.0, kind, 0.0, 0.0],
        clip: [0.0, 16.0, 200.0, 300.0],
        ..Instance::zeroed()
    }
}

/// `old` drawn `dy` rows further down, the way a scroll paints it: its rect, its points and
/// its clip all moved.
fn scrolled(old: &Instance, dy: i32) -> Instance {
    let mut i = *old;
    i.translate(0.0, dy as f32);
    i
}

#[test]
fn a_box_moved_with_its_clip_or_under_a_still_one_counts_as_moved() {
    let old = Instance { radii: [3.0; 4], ..at(KIND_RECT) };
    assert!(moved_by(&scrolled(&old, -24), &old, 0, -24));
    let kept_clip = Instance { rect: [8.0, 16.0, 30.0, 12.0], ..old };
    assert!(moved_by(&kept_clip, &old, 0, -24), "a clip that stayed put is the caller's to judge");
    assert!(!moved_by(&scrolled(&old, -24), &old, 0, -23));
    let mut recoloured = scrolled(&old, -24);
    recoloured.fill[0] = 0.5;
    assert!(!moved_by(&recoloured, &old, 0, -24));
    let mut slid = scrolled(&old, -24);
    slid.rect[0] += 1.0;
    assert!(!moved_by(&slid, &old, 0, -24));
}

#[test]
fn points_outside_the_rect_move_with_it() {
    let segment = Instance { radii: [10.0, 44.0, 30.0, 50.0], params: [1.5, KIND_SEGMENT, 1.0, 0.0], ..at(KIND_SEGMENT) };
    let triangle = Instance { radii: [10.0, 44.0, 30.0, 50.0], uv: [20.0, 52.0, 0.0, 0.0], ..at(KIND_TRIANGLE) };
    let wrapped = Instance { border: [4.0, 30.0, 16.0, 16.0], uv: [0.0, 0.0, 8.0, 8.0], params: [0.0, KIND_IMAGE, 1.0, 3.0], ..at(KIND_IMAGE) };
    let outline = Instance { radii: [9.5, 50.25, 0.75, 1.5], ..at(KIND_GLYPH) };
    let cutout = Instance { radii: [20.0, 46.0, 3.0, 5.0], ..at(KIND_LAYER) };
    for (name, old) in [("segment", segment), ("triangle", triangle), ("wrapped image", wrapped), ("outline glyph", outline), ("cutout layer", cutout)] {
        assert!(movable(old.kind()), "{name}");
        assert!(moved_by(&scrolled(&old, 48), &old, 0, 48), "{name}");
        // Its rect moved but a point it draws from didn't: that draws something else.
        let mut stale = old;
        stale.rect[1] += 48.0;
        stale.clip[1] += 48.0;
        stale.clip[3] += 48.0;
        assert!(!moved_by(&stale, &old, 0, 48), "{name} with a stale point");
    }
}

#[test]
fn slots_that_draw_what_is_under_them_never_move() {
    assert!(!movable(Some(Kind::Effect)));
    assert!(!movable(Some(Kind::BackdropBlur)));
    assert!(!movable(None));
}

#[test]
fn rect_and_atlas_glyph_scroll_votes_stay_unchanged() {
    let size = (256u32, 320u32);
    let clip = [0.0, 16.0, 256.0, 304.0];
    let build = |dy: f32| -> Vec<Instance> {
        let mut out = Vec::new();
        for row in 0..12u32 {
            let y = 32.0 + row as f32 * 24.0 + dy;
            out.push(Instance {
                rect: [8.0, y, 40.0, 14.0],
                radii: [2.0; 4],
                fill: [0.2 + row as f32 * 0.05, 0.3, 0.4, 1.0],
                params: [0.0, KIND_RECT, 0.0, 0.0],
                clip,
                ..Instance::zeroed()
            });
            out.push(Instance {
                rect: [60.0 + row as f32 * 8.0, y, 10.0, 12.0],
                radii: [1.0, 0.0, 0.0, 0.0],
                fill: [1.0; 4],
                uv: [16.0 + row as f32 * 12.0, 8.0, 0.0, 0.0],
                params: [0.0, KIND_GLYPH, 0.0, 1.0],
                clip,
                ..Instance::zeroed()
            });
        }
        out
    };
    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let old_insts = build(0.0);
    let old_scene = Scene::new(&old_insts, &atlas, &images, size, [0.0; 4]);
    let mut image_hashes = Vec::new();
    Prev::collect_image_hashes(&old_scene, &ImageStamps::default(), &mut image_hashes);
    let prev = Prev { bins: Bins::of(&old_scene), flags: old_scene.flags(), instances: old_insts, spatial_nodes: Vec::new(), image_hashes, atlas_resets: 0 };
    for i in &prev.instances {
        let mut moved = *i;
        moved.translate_geometry(0.0, -24.0);
        assert_eq!(key(&moved), key(i));
    }
    // Identical scene produces no scroll shift.
    let same_scene = Scene::new(&prev.instances, &atlas, &images, size, [0.0; 4]);
    let mut scratch = ScrollScratch::default();
    assert!(plan(&prev, &same_scene, &Bins::of(&same_scene), &ImageStamps::default(), &Spawn(1), &mut scratch).is_none());
    // Scrolled scene produces dy = -24 with clean moved tiles.
    let new_insts = build(-24.0);
    let new_scene = Scene::new(&new_insts, &atlas, &images, size, [0.0; 4]);
    let shift = plan(&prev, &new_scene, &Bins::of(&new_scene), &ImageStamps::default(), &Spawn(1), &mut scratch).expect("rect+atlas scroll shift");
    assert_eq!(shift.dy, -24);
    assert!(shift.clean.iter().any(|&c| c), "at least one moved tile should be clean");
}

#[test]
fn key_drops_every_y_point_from_instance_points_and_keeps_other_words() {
    let segment = Instance { radii: [10.0, 44.0, 30.0, 50.0], params: [1.5, KIND_SEGMENT, 1.0, 0.0], ..at(KIND_SEGMENT) };
    let triangle = Instance { radii: [10.0, 44.0, 30.0, 50.0], uv: [20.0, 52.0, 0.0, 0.0], ..at(KIND_TRIANGLE) };
    let wrapped = Instance { border: [4.0, 30.0, 16.0, 16.0], uv: [0.0, 0.0, 8.0, 8.0], params: [0.0, KIND_IMAGE, 1.0, 3.0], ..at(KIND_IMAGE) };
    let outline = Instance { radii: [9.5, 50.25, 0.75, 1.5], border: [3.0, 17.0, 0.5, 0.0], ..at(KIND_GLYPH) };
    let cutout = Instance { radii: [20.0, 46.0, 3.0, 5.0], ..at(KIND_LAYER) };
    let turned = Instance { border: [0.0, 0.25, 40.0, 60.0], ..at(KIND_LAYER) };
    for (name, old) in [
        ("segment", segment),
        ("triangle", triangle),
        ("wrapped image", wrapped),
        ("outline glyph", outline),
        ("cutout layer", cutout),
        ("turned layer", turned),
    ] {
        assert_eq!(key(&scrolled(&old, -32)), key(&old), "{name} should hash alike after a vertical scroll");
        let mut x_shifted = old;
        x_shifted.translate(1.0, 0.0);
        assert_ne!(key(&x_shifted), key(&old), "{name} should hash differently after an x move");
    }
    // Non-y words on an outline glyph (pen x, scale, zoom, record) still distinguish keys.
    let mut diff_pen_x = outline;
    diff_pen_x.radii[0] += 0.5;
    assert_ne!(key(&diff_pen_x), key(&outline));
    let mut diff_zoom = outline;
    diff_zoom.radii[3] += 0.5;
    assert_ne!(key(&diff_zoom), key(&outline));
}

#[test]
fn outline_glyphs_vote_for_a_vertical_scroll_shift() {
    let size = (256u32, 320u32);
    let clip = [0.0, 16.0, 256.0, 304.0];
    let build = |dy: f32| -> Vec<Instance> {
        (0..16u32)
            .map(|row| {
                let y = 32.0 + row as f32 * 16.0 + dy;
                // Alternate subpixel pen offsets (+0.25 / +0.75) on identical glyph records at the
                // same x to ensure subpixel-mismatched rows don't steal votes for a smaller |dy|.
                let sub = if row % 2 == 0 { 0.25 } else { 0.75 };
                Instance {
                    rect: [16.0, y, 12.0, 14.0],
                    radii: [18.5, y + 11.0 + sub, 0.75, 2.0],
                    fill: [1.0; 4],
                    border: [(row % 4) as f32, 0.0, 0.5, 0.0],
                    params: [0.0, KIND_GLYPH, 0.0, 1.0],
                    clip,
                    ..Instance::zeroed()
                }
            })
            .collect()
    };
    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let old_insts = build(0.0);
    let old_scene = Scene::new(&old_insts, &atlas, &images, size, [0.0; 4]);
    let mut image_hashes = Vec::new();
    Prev::collect_image_hashes(&old_scene, &ImageStamps::default(), &mut image_hashes);
    let prev = Prev { bins: Bins::of(&old_scene), flags: old_scene.flags(), instances: old_insts, spatial_nodes: Vec::new(), image_hashes, atlas_resets: 0 };

    let new_insts = build(-24.0);
    let new_scene = Scene::new(&new_insts, &atlas, &images, size, [0.0; 4]);
    let mut scratch = ScrollScratch::default();
    let shift = plan(&prev, &new_scene, &Bins::of(&new_scene), &ImageStamps::default(), &Spawn(1), &mut scratch)
        .expect("outline glyphs must vote for vertical scroll shift");
    assert_eq!(shift.dy, -24);
    assert!(shift.clean.iter().any(|&c| c), "moved outline-glyph tiles should be marked clean");

    // Stale pen_y (rect moved by -24, radii[1] left behind) must NOT vote for a shift.
    let mut stale_insts = build(0.0);
    for inst in &mut stale_insts {
        inst.rect[1] -= 24.0;
    }
    let stale_scene = Scene::new(&stale_insts, &atlas, &images, size, [0.0; 4]);
    assert!(
        plan(&prev, &stale_scene, &Bins::of(&stale_scene), &ImageStamps::default(), &Spawn(1), &mut scratch).is_none(),
        "outline glyphs with stale pen_y must not vote for a scroll shift"
    );
}

const PARITY_CLEAR: [f32; 4] = [0.07, 0.08, 0.11, 1.0];

fn box_inst(rect: [f32; 4], fill: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip,
        ..Instance::zeroed()
    }
}

fn blur_inst(rect: [f32; 4], sigma: f32, alpha: f32) -> Instance {
    Instance {
        rect,
        radii: [6.0; 4],
        fill: [0.0, 0.0, 0.0, alpha],
        params: [sigma, KIND_BACKDROP_BLUR, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn area_of(rects: &[[u32; 4]]) -> u64 {
    rects.iter().map(|r| u64::from(r[2].saturating_sub(r[0])) * u64::from(r[3].saturating_sub(r[1]))).sum()
}

fn rect_covered_by_any(target: [u32; 4], cover: &[[u32; 4]]) -> bool {
    cover.iter().any(|c| c[0] <= target[0] && c[1] <= target[1] && c[2] >= target[2] && c[3] >= target[3])
}

/// Applies a validated scroll-copy plan (`blit` self-copy + `uploads`) to a separate retained
/// BGRA surface with row pitch `stride`, asserting bounds and conservative `present_rects` coverage.
fn apply_scroll_plan(
    surface: &mut [u8],
    cpu_buf: &[u8],
    size: (u32, u32),
    stride: usize,
    plan: &UploadPlan<'_>,
) -> u64 {
    for &r in plan.present_rects {
        assert!(r[0] <= r[2] && r[2] <= size.0 && r[1] <= r[3] && r[3] <= size.1, "present rect OOB: {r:?} in {size:?}");
    }
    if let Some(b) = plan.blit {
        assert!(b.is_valid_for(size), "invalid scroll blit {b:?} for {size:?}");
        assert!(
            rect_covered_by_any(b.dst_rect(), plan.present_rects),
            "present_rects {:?} must conservatively cover blit dst {:?}",
            plan.present_rects,
            b.dst_rect(),
        );
        let snap = surface.to_vec();
        let row_bytes = b.width as usize * 4;
        for row in 0..b.height as usize {
            let src = (b.src_y as usize + row) * stride + b.src_x as usize * 4;
            let dst = (b.dst_y as usize + row) * stride + b.dst_x as usize * 4;
            surface[dst..dst + row_bytes].copy_from_slice(&snap[src..src + row_bytes]);
        }
    }
    let mut uploaded = 0u64;
    for &r in plan.uploads {
        assert!(r[0] <= r[2] && r[2] <= size.0 && r[1] <= r[3] && r[3] <= size.1, "upload rect OOB: {r:?} in {size:?}");
        assert!(
            rect_covered_by_any(r, plan.present_rects),
            "present_rects {:?} must cover upload rect {r:?}",
            plan.present_rects,
        );
        let (rw, rh) = (r[2] - r[0], r[3] - r[1]);
        if rw == 0 || rh == 0 { continue; }
        let row_bytes = rw as usize * 4;
        for y in r[1]..r[3] {
            let at = y as usize * stride + r[0] as usize * 4;
            surface[at..at + row_bytes].copy_from_slice(&cpu_buf[at..at + row_bytes]);
        }
        uploaded += u64::from(rw) * u64::from(rh);
    }
    uploaded
}

/// Applies only conservative `present_rects` (no self-copy), modelling current desktop presenters.
fn apply_present_rects(
    surface: &mut [u8],
    cpu_buf: &[u8],
    size: (u32, u32),
    stride: usize,
    rects: &[[u32; 4]],
) {
    for &r in rects {
        assert!(r[0] <= r[2] && r[2] <= size.0 && r[1] <= r[3] && r[3] <= size.1, "present rect OOB: {r:?} in {size:?}");
        let (rw, rh) = (r[2] - r[0], r[3] - r[1]);
        if rw == 0 || rh == 0 { continue; }
        let row_bytes = rw as usize * 4;
        for y in r[1]..r[3] {
            let at = y as usize * stride + r[0] as usize * 4;
            surface[at..at + row_bytes].copy_from_slice(&cpu_buf[at..at + row_bytes]);
        }
    }
}

fn reference_frame(instances: &[Instance], size: (u32, u32), stride: usize) -> Vec<u8> {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(instances, &atlas, &images, size, PARITY_CLEAR).srgb_blend(true);
    let mut out = vec![0u8; stride * size.1 as usize];
    paint(&scene, &mut Target::with_stride(&mut out, size.0, size.1, stride), 1)
        .expect("reference full-frame CPU paint must succeed");
    out
}

fn parity_list_scene(size: (u32, u32), clip: [f32; 4], scroll_y: f32) -> Vec<Instance> {
    let (w, h) = (size.0 as f32, size.1 as f32);
    let mut out = vec![box_inst([0.0, 0.0, w, h], PARITY_CLEAR, NO_CLIP)];
    // Static header above the scroll clip.
    if clip[1] > 0.0 {
        out.push(box_inst([0.0, 0.0, w, clip[1]], [0.11, 0.13, 0.17, 1.0], NO_CLIP));
        out.push(box_inst([12.0, 8.0, 88.0, (clip[1] - 16.0).max(4.0)], [0.24, 0.56, 0.88, 1.0], NO_CLIP));
    }
    let card_x = clip[0] + 8.0;
    let card_w = (clip[2] - clip[0] - 16.0).max(32.0);
    for row in 0..48u32 {
        let y = clip[1] + 6.0 + row as f32 * 36.0 - scroll_y;
        let fill = [
            0.16 + ((row * 29) % 60) as f32 / 100.0,
            0.20 + ((row * 43) % 55) as f32 / 100.0,
            0.24 + ((row * 61) % 55) as f32 / 100.0,
            1.0,
        ];
        out.push(box_inst([card_x, y, card_w, 28.0], fill, clip));
        let accent = [1.0 - fill[0], 0.35 + (row % 5) as f32 * 0.12, fill[1], 1.0];
        out.push(box_inst([card_x + 10.0, y + 6.0, 44.0 + (row % 7) as f32 * 18.0, 12.0], accent, clip));
    }
    out
}

#[test]
fn scroll_blit_validation_rejects_empty_zero_shift_oob_and_overflow() {
    let size = (384, 320);
    let ok = ScrollBlit { src_x: 0, src_y: 48, dst_x: 0, dst_y: 32, width: 384, height: 256 };
    assert!(ok.is_valid_for(size));
    assert_eq!(ok.src_rect(), [0, 48, 384, 304]);
    assert_eq!(ok.dst_rect(), [0, 32, 384, 288]);

    assert!(!ScrollBlit { width: 0, ..ok }.is_valid_for(size));
    assert!(!ScrollBlit { height: 0, ..ok }.is_valid_for(size));
    assert!(!ScrollBlit { src_y: ok.dst_y, ..ok }.is_valid_for(size));
    assert!(!ScrollBlit { dst_x: 1, ..ok }.is_valid_for(size));
    assert!(!ScrollBlit { width: 385, ..ok }.is_valid_for(size));
    assert!(!ScrollBlit { src_y: 65, ..ok }.is_valid_for(size));
    assert!(!ScrollBlit { src_y: u32::MAX, height: 2, ..ok }.is_valid_for(size));
    assert_eq!(blit_for(Some(([0, 16, 384, 304], (0, 0))), size), None);
    assert_eq!(blit_for(Some(([0, 16, 384, 304], (0, 32))), size), None);
    assert_eq!(blit_for(Some(([0, 16, 400, 304], (0, -16))), size), None);
}

#[test]
fn multi_frame_integer_scroll_plan_parity_over_alternating_sweeps_and_padded_stride() {
    let size = (384u32, 320u32);
    // Padded desktop-DIB-like stride (> size.0 * 4).
    let stride = 416usize * 4;
    let clip = [0.0, 32.0, 384.0, 320.0];
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());

    let mut painter = CpuPainter::new(2);
    let mut cpu_buf = vec![0u8; stride * size.1 as usize];
    let mut blit_surface = vec![0u8; stride * size.1 as usize];
    let mut present_surface = vec![0u8; stride * size.1 as usize];

    let mut scroll_y = 256.0f32;
    let first = parity_list_scene(size, clip, scroll_y);
    let p0 = painter
        .paint(&Scene::new(&first, &atlas, &images, size, PARITY_CLEAR).srgb_blend(true), &mut Target::with_stride(&mut cpu_buf, size.0, size.1, stride))
        .expect("initial paint");
    let plan0 = painter.upload_plan_for(&p0, size, stride);
    assert!(plan0.blit.is_none(), "initial frame must not emit scroll blit");
    apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan0);
    apply_present_rects(&mut present_surface, &cpu_buf, size, stride, plan0.present_rects);
    let ref0 = reference_frame(&first, size, stride);
    assert_eq!(cpu_buf, ref0);
    assert_eq!(blit_surface, ref0);
    assert_eq!(present_surface, ref0);

    // 32 alternating ±16 device-pixel scroll steps across tile boundaries.
    for step in 0..32u32 {
        let delta = if (step / 8) % 2 == 0 { 16.0 } else { -16.0 };
        scroll_y += delta;
        let insts = parity_list_scene(size, clip, scroll_y);
        let p = painter
            .paint(&Scene::new(&insts, &atlas, &images, size, PARITY_CLEAR).srgb_blend(true), &mut Target::with_stride(&mut cpu_buf, size.0, size.1, stride))
            .expect("scroll paint");
        let plan = painter.upload_plan_for(&p, size, stride);
        assert!(plan.blit.is_some(), "step {step}: expected validated scroll blit");
        let uploaded = apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan);
        apply_present_rects(&mut present_surface, &cpu_buf, size, stride, plan.present_rects);
        let present_area = area_of(plan.present_rects);
        assert!(
            uploaded * 3 < present_area,
            "step {step}: upload strips ({uploaded}) must stay far smaller than full present footprint ({present_area})",
        );
        let expected = reference_frame(&insts, size, stride);
        assert_eq!(cpu_buf, expected, "step {step}: cpu buffer diverged from reference");
        assert_eq!(blit_surface, expected, "step {step}: scroll-copy surface diverged from reference");
        assert_eq!(present_surface, expected, "step {step}: conservative present surface diverged from reference");
    }
}

#[test]
fn sticky_header_and_floating_overlay_scroll_plan_parity() {
    let size = (384u32, 320u32);
    let stride = size.0 as usize * 4;
    let clip = [0.0, 48.0, 384.0, 320.0];
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());

    let build = |scroll_y: f32, with_floating: bool| -> Vec<Instance> {
        let mut out = parity_list_scene(size, clip, scroll_y);
        // Full-width sticky section header pinned inside the top of the scroll clip.
        out.push(box_inst([0.0, 48.0, 384.0, 36.0], [0.14, 0.16, 0.22, 1.0], clip));
        out.push(box_inst([14.0, 58.0, 96.0, 14.0], [0.92, 0.72, 0.20, 1.0], clip));
        if with_floating {
            // Partial-width sticky badge floating in the middle of the scroll viewport.
            out.push(box_inst([140.0, 168.0, 104.0, 28.0], [0.85, 0.20, 0.42, 1.0], NO_CLIP));
        }
        out
    };

    for with_floating in [false, true] {
        let mut painter = CpuPainter::new(2);
        let mut cpu_buf = vec![0u8; stride * size.1 as usize];
        let mut blit_surface = vec![0u8; stride * size.1 as usize];
        let mut present_surface = vec![0u8; stride * size.1 as usize];

        for (idx, sy) in [180.0f32, 196.0, 220.0, 204.0, 180.0].into_iter().enumerate() {
            let insts = build(sy, with_floating);
            let p = painter
                .paint(&Scene::new(&insts, &atlas, &images, size, PARITY_CLEAR).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1))
                .expect("sticky scroll paint");
            let plan = painter.upload_plan_for(&p, size, stride);
            if idx > 0 {
                let blit = plan.blit.expect("clean rows below sticky header should still scroll-blit");
                assert!(blit.dst_rect()[1] >= 84, "scroll blit dst must stay below full-width sticky header: {blit:?}");
            }
            apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan);
            apply_present_rects(&mut present_surface, &cpu_buf, size, stride, plan.present_rects);
            let expected = reference_frame(&insts, size, stride);
            assert_eq!(cpu_buf, expected, "floating={with_floating} frame {idx}: cpu_buf mismatch");
            assert_eq!(blit_surface, expected, "floating={with_floating} frame {idx}: scroll-copy surface mismatch");
            assert_eq!(present_surface, expected, "floating={with_floating} frame {idx}: present_rects surface mismatch");
        }
    }
}

#[test]
fn backdrop_blur_overlapping_scroll_preserves_blit_and_matches_full_repaint() {
    let size = (384u32, 320u32);
    let stride = size.0 as usize * 4;
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());

    // 1. Overlapping BackdropBlur in the middle of the scroll viewport: `shift_dirty` marks every
    // current blur region dirty (`bins.quiet` + `propagate_blur_damage`) and `!movable(BackdropBlur)`
    // marks any tile whose shifted source overlapped the prior blur dirty (`!s.clean`), so
    // `ScrollBlit` + dirty `uploads` stays pixel-exact across small steps (|dy| < reach), large
    // steps (|dy| > reach), removal, and reappearance.
    let clip_full = [0.0, 32.0, 384.0, 320.0];
    let mut painter = CpuPainter::new(2);
    let mut cpu_buf = vec![0u8; stride * size.1 as usize];
    let mut blit_surface = vec![0u8; stride * size.1 as usize];
    let mut present_surface = vec![0u8; stride * size.1 as usize];

    for (idx, (sy, has_blur)) in [
        (180.0f32, true),
        (196.0, true),  // small -16px scroll with overlapping blur
        (244.0, true),  // large -48px scroll (> blur reach=20) shifting old blur outside quiet region
        (260.0, false), // blur removal transition frame
        (276.0, false), // steady scroll without blur
        (292.0, true),  // blur reappearance transition frame
    ]
    .into_iter()
    .enumerate()
    {
        let mut insts = parity_list_scene(size, clip_full, sy);
        if has_blur {
            insts.push(blur_inst([112.0, 120.0, 160.0, 80.0], 6.0, 0.9));
            insts.push(box_inst([112.0, 120.0, 160.0, 80.0], [0.25, 0.12, 0.18, 0.35], NO_CLIP));
        }
        let p = painter
            .paint(&Scene::new(&insts, &atlas, &images, size, PARITY_CLEAR).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1))
            .expect("blur scroll paint");
        let plan = painter.upload_plan_for(&p, size, stride);
        if idx == 0 {
            assert!(plan.blit.is_none(), "initial frame must not emit scroll blit");
            assert_eq!(plan.uploads, plan.present_rects);
        } else {
            assert!(plan.blit.is_some(), "frame {idx} (has_blur={has_blur}) should preserve scroll blit");
        }
        let uploaded = apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan);
        if idx > 0 {
            assert!(
                uploaded < area_of(plan.present_rects),
                "frame {idx}: scroll blit should upload fewer pixels ({uploaded}) than full present footprint ({})",
                area_of(plan.present_rects),
            );
        }
        apply_present_rects(&mut present_surface, &cpu_buf, size, stride, plan.present_rects);
        let expected = reference_frame(&insts, size, stride);
        assert_eq!(cpu_buf, expected, "overlap blur frame {idx}: cpu_buf mismatch");
        assert_eq!(blit_surface, expected, "overlap blur frame {idx}: scroll-copy surface mismatch");
        assert_eq!(present_surface, expected, "overlap blur frame {idx}: present_rects surface mismatch");
    }

    // 2. Disjoint BackdropBlur in a right-hand sidebar outside the left scroll clip still allows blit.
    let clip_left = [0.0, 32.0, 256.0, 320.0];
    let mut painter2 = CpuPainter::new(2);
    let mut cpu_buf2 = vec![0u8; stride * size.1 as usize];
    let mut blit_surface2 = vec![0u8; stride * size.1 as usize];
    for (idx, sy) in [180.0f32, 196.0, 212.0].into_iter().enumerate() {
        let mut insts = parity_list_scene(size, clip_left, sy);
        insts.push(box_inst([256.0, 32.0, 128.0, 288.0], [0.10, 0.14, 0.22, 1.0], NO_CLIP));
        insts.push(blur_inst([288.0, 80.0, 80.0, 112.0], 4.0, 0.85));
        let p = painter2
            .paint(&Scene::new(&insts, &atlas, &images, size, PARITY_CLEAR).srgb_blend(true), &mut Target::new(&mut cpu_buf2, size.0, size.1))
            .expect("disjoint blur scroll paint");
        let plan = painter2.upload_plan_for(&p, size, stride);
        if idx > 0 {
            assert!(plan.blit.is_some(), "disjoint sidebar blur frame {idx} should still scroll-blit");
        }
        apply_scroll_plan(&mut blit_surface2, &cpu_buf2, size, stride, &plan);
        assert_eq!(blit_surface2, reference_frame(&insts, size, stride), "disjoint blur frame {idx} mismatch");
    }
}

#[test]
fn fractional_scroll_offsets_fall_back_cleanly_and_resume_on_integer_steps() {
    let size = (384u32, 320u32);
    let stride = size.0 as usize * 4;
    let clip = [0.0, 32.0, 384.0, 320.0];
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());

    let mut painter = CpuPainter::new(1);
    let mut cpu_buf = vec![0u8; stride * size.1 as usize];
    let mut blit_surface = vec![0u8; stride * size.1 as usize];
    let mut present_surface = vec![0u8; stride * size.1 as usize];

    for (idx, (sy, expect_blit)) in [(180.0f32, false), (180.5, false), (193.0, false), (209.0, true), (208.25, false), (224.25, true)].into_iter().enumerate() {
        let insts = parity_list_scene(size, clip, sy);
        let p = painter
            .paint(&Scene::new(&insts, &atlas, &images, size, PARITY_CLEAR).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1))
            .expect("fractional scroll paint");
        let plan = painter.upload_plan_for(&p, size, stride);
        assert_eq!(plan.blit.is_some(), expect_blit, "frame {idx} (scroll_y={sy}) blit expectation");
        if !expect_blit {
            assert_eq!(plan.uploads, plan.present_rects);
        }
        apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan);
        apply_present_rects(&mut present_surface, &cpu_buf, size, stride, plan.present_rects);
        let expected = reference_frame(&insts, size, stride);
        assert_eq!(cpu_buf, expected, "fractional frame {idx}: cpu_buf mismatch");
        assert_eq!(blit_surface, expected, "fractional frame {idx}: scroll-copy surface mismatch");
        assert_eq!(present_surface, expected, "fractional frame {idx}: present_rects surface mismatch");
    }
}

#[test]
fn resize_stride_change_forget_and_stale_generation_fall_back_to_dirty_rects() {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let mut painter = CpuPainter::new(1);

    // Phase 1: retained scroll at (384, 320), tight stride.
    let size1 = (384u32, 320u32);
    let stride1 = size1.0 as usize * 4;
    let clip1 = [0.0, 32.0, 384.0, 320.0];
    let mut buf1 = vec![0u8; stride1 * size1.1 as usize];
    let mut surf1 = vec![0u8; stride1 * size1.1 as usize];

    let f0 = parity_list_scene(size1, clip1, 180.0);
    let p0 = painter.paint(&Scene::new(&f0, &atlas, &images, size1, PARITY_CLEAR).srgb_blend(true), &mut Target::with_stride(&mut buf1, size1.0, size1.1, stride1)).unwrap();
    apply_scroll_plan(&mut surf1, &buf1, size1, stride1, &painter.upload_plan_for(&p0, size1, stride1));

    let f1 = parity_list_scene(size1, clip1, 196.0);
    let p1 = painter.paint(&Scene::new(&f1, &atlas, &images, size1, PARITY_CLEAR).srgb_blend(true), &mut Target::with_stride(&mut buf1, size1.0, size1.1, stride1)).unwrap();
    assert!(painter.upload_plan_for(&p1, size1, stride1).blit.is_some());
    // Mismatched stride or size must refuse the scroll blit and fall back cleanly.
    assert!(painter.upload_plan_for(&p1, size1, stride1 + 16).blit.is_none());
    assert!(painter.upload_plan_for(&p1, (384, 300), stride1).blit.is_none());
    assert!(painter.upload_plan_for(&p0, size1, stride1).blit.is_none(), "stale generation must not emit scroll blit");
    apply_scroll_plan(&mut surf1, &buf1, size1, stride1, &painter.upload_plan_for(&p1, size1, stride1));
    assert_eq!(surf1, reference_frame(&f1, size1, stride1));

    // Phase 2: resize to (416, 352) while scrolling -> must fall back, then recover next frame.
    let size2 = (416u32, 352u32);
    let stride2 = size2.0 as usize * 4;
    let clip2 = [0.0, 32.0, 416.0, 352.0];
    let mut buf2 = vec![0u8; stride2 * size2.1 as usize];
    let mut surf2 = vec![0u8; stride2 * size2.1 as usize];

    let f2 = parity_list_scene(size2, clip2, 212.0);
    let p2 = painter.paint(&Scene::new(&f2, &atlas, &images, size2, PARITY_CLEAR).srgb_blend(true), &mut Target::with_stride(&mut buf2, size2.0, size2.1, stride2)).unwrap();
    let plan2 = painter.upload_plan_for(&p2, size2, stride2);
    assert!(plan2.blit.is_none(), "resize frame must not emit scroll blit");
    assert_eq!(plan2.uploads, plan2.present_rects);
    assert!(painter.upload_plan_for(&p1, size1, stride1).blit.is_none(), "pre-resize Painted must fail generation check");
    apply_scroll_plan(&mut surf2, &buf2, size2, stride2, &plan2);
    assert_eq!(surf2, reference_frame(&f2, size2, stride2));

    let f3 = parity_list_scene(size2, clip2, 228.0);
    let p3 = painter.paint(&Scene::new(&f3, &atlas, &images, size2, PARITY_CLEAR).srgb_blend(true), &mut Target::with_stride(&mut buf2, size2.0, size2.1, stride2)).unwrap();
    let plan3 = painter.upload_plan_for(&p3, size2, stride2);
    assert!(plan3.blit.is_some(), "post-resize steady scroll must emit scroll blit");
    apply_scroll_plan(&mut surf2, &buf2, size2, stride2, &plan3);
    assert_eq!(surf2, reference_frame(&f3, size2, stride2));

    // Phase 3: stride change at identical size -> must fall back, then recover on steady padded stride.
    let stride3 = 448usize * 4;
    let mut buf3 = vec![0u8; stride3 * size2.1 as usize];
    let mut surf3 = vec![0u8; stride3 * size2.1 as usize];

    let f4 = parity_list_scene(size2, clip2, 244.0);
    let p4 = painter.paint(&Scene::new(&f4, &atlas, &images, size2, PARITY_CLEAR).srgb_blend(true), &mut Target::with_stride(&mut buf3, size2.0, size2.1, stride3)).unwrap();
    let plan4 = painter.upload_plan_for(&p4, size2, stride3);
    assert!(plan4.blit.is_none(), "stride-change frame must not emit scroll blit");
    apply_scroll_plan(&mut surf3, &buf3, size2, stride3, &plan4);
    assert_eq!(surf3, reference_frame(&f4, size2, stride3));

    let f5 = parity_list_scene(size2, clip2, 260.0);
    let p5 = painter.paint(&Scene::new(&f5, &atlas, &images, size2, PARITY_CLEAR).srgb_blend(true), &mut Target::with_stride(&mut buf3, size2.0, size2.1, stride3)).unwrap();
    let plan5 = painter.upload_plan_for(&p5, size2, stride3);
    assert!(plan5.blit.is_some(), "steady padded stride scroll must emit scroll blit");
    apply_scroll_plan(&mut surf3, &buf3, size2, stride3, &plan5);
    assert_eq!(surf3, reference_frame(&f5, size2, stride3));

    // Phase 4: forget() invalidates both prior Painted and next frame's scroll blit.
    painter.forget();
    assert!(painter.upload_plan_for(&p5, size2, stride3).blit.is_none(), "forget() must reject prior Painted");
    let f6 = parity_list_scene(size2, clip2, 276.0);
    let p6 = painter.paint(&Scene::new(&f6, &atlas, &images, size2, PARITY_CLEAR).srgb_blend(true), &mut Target::with_stride(&mut buf3, size2.0, size2.1, stride3)).unwrap();
    let plan6 = painter.upload_plan_for(&p6, size2, stride3);
    assert!(plan6.blit.is_none(), "first frame after forget() must not emit scroll blit");
    apply_scroll_plan(&mut surf3, &buf3, size2, stride3, &plan6);
    assert_eq!(surf3, reference_frame(&f6, size2, stride3));
}

#[test]
fn scrolling_animated_image_repaints_mutated_texels_at_unchanged_uvs_and_keeps_static_image_clean() {
    let size = (384u32, 320u32);
    let stride = size.0 as usize * 4;
    let clip = [0.0, 32.0, 384.0, 320.0];
    let atlas = Atlas::new();
    let mut images = ImageAtlas::default();

    let red = [255u8, 0, 0, 255];
    let blue = [0u8, 0, 255, 255];
    let green = [0u8, 255, 0, 255];
    let yellow = [255u8, 255, 0, 255];

    let img_px = rune_image::Pixels::from_rgba(8, 8, red.repeat(64));
    let slot = images.place(&img_px, [32.0, 32.0]).expect("place animated image");

    let rewrite_slot = |images: &mut ImageAtlas, rgba: [u8; 4], mark_dirty: bool| {
        let page = &mut images.pages[slot.page];
        let pw = page.width as usize;
        let data = page.data_mut();
        for y in slot.rect[1] as usize..(slot.rect[1] + slot.rect[3]) as usize {
            for x in slot.rect[0] as usize..(slot.rect[0] + slot.rect[2]) as usize {
                let at = (y * pw + x) * 4;
                data[at..at + 4].copy_from_slice(&rgba);
            }
        }
        page.dirty = mark_dirty.then_some((slot.rect[1], slot.rect[1] + slot.rect[3]));
    };

    let build = |scroll_y: f32| -> Vec<Instance> {
        let mut out = parity_list_scene(size, clip, scroll_y);
        // Animated image inside the scrolling viewport at unchanged atlas UVs.
        out.push(Instance {
            rect: [128.0, 360.0 - scroll_y, 32.0, 32.0],
            fill: [1.0; 4],
            uv: slot.rect.map(|v| v as f32),
            clip,
            params: [slot.page as f32, KIND_IMAGE, 0.0, 1.0],
            ..Instance::zeroed()
        });
        out
    };

    let ref_with_images = |insts: &[Instance], images: &ImageAtlas| -> Vec<u8> {
        let scene = Scene::new(insts, &atlas, images, size, PARITY_CLEAR).srgb_blend(true);
        let mut out = vec![0u8; stride * size.1 as usize];
        paint(&scene, &mut Target::new(&mut out, size.0, size.1), 1).expect("reference paint");
        out
    };

    let mut painter = CpuPainter::new(2);
    let mut cpu_buf = vec![0u8; stride * size.1 as usize];
    let mut blit_surface = vec![0u8; stride * size.1 as usize];
    let mut present_surface = vec![0u8; stride * size.1 as usize];

    // Frame 0: initial paint with red image at y = 180.
    let f0 = build(180.0);
    let p0 = painter
        .paint(&Scene::new(&f0, &atlas, &images, size, PARITY_CLEAR).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1))
        .expect("frame 0");
    let plan0 = painter.upload_plan_for(&p0, size, stride);
    apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan0);
    apply_present_rects(&mut present_surface, &cpu_buf, size, stride, plan0.present_rects);
    let r0 = ref_with_images(&f0, &images);
    assert_eq!(cpu_buf, r0);
    assert_eq!(blit_surface, r0);
    assert_eq!(present_surface, r0);

    // Frame 1: scroll by +16 while rewriting the animated image to blue at identical atlas UVs.
    // The scroll blit may still shift clean cards, but the animated image tile MUST repaint blue.
    rewrite_slot(&mut images, blue, true);
    let f1 = build(196.0);
    let p1 = painter
        .paint(&Scene::new(&f1, &atlas, &images, size, PARITY_CLEAR).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1))
        .expect("frame 1");
    let plan1 = painter.upload_plan_for(&p1, size, stride);
    assert!(plan1.blit.is_some(), "surrounding list rows should still scroll-blit");
    apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan1);
    apply_present_rects(&mut present_surface, &cpu_buf, size, stride, plan1.present_rects);
    let r1 = ref_with_images(&f1, &images);
    assert_eq!(cpu_buf, r1, "frame 1: cpu_buf kept stale animated image pixels across scroll");
    assert_eq!(blit_surface, r1, "frame 1: scroll-copy surface kept stale animated image pixels");
    assert_eq!(present_surface, r1, "frame 1: present_rects surface diverged");

    // Frame 2: scroll by +16 while image stays blue (even with ImagePage::dirty still set, as on
    // CPU-only windows): unchanged image texels stay clean and produce exact parity.
    assert!(images.pages[slot.page].dirty.is_some());
    let f2 = build(212.0);
    let p2 = painter
        .paint(&Scene::new(&f2, &atlas, &images, size, PARITY_CLEAR).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1))
        .expect("frame 2");
    let plan2 = painter.upload_plan_for(&p2, size, stride);
    assert!(plan2.blit.is_some(), "frame 2: static image scroll should still emit scroll blit");
    assert!(p2.dirty_tiles < p1.dirty_tiles, "frame 2: unchanged image tile should stay clean");
    apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan2);
    apply_present_rects(&mut present_surface, &cpu_buf, size, stride, plan2.present_rects);
    let r2 = ref_with_images(&f2, &images);
    assert_eq!(cpu_buf, r2);
    assert_eq!(blit_surface, r2);
    assert_eq!(present_surface, r2);

    // Frame 3: scroll by +16 while mutating texels to green with dirty cleared (e.g. after a GPU
    // upload cleared ImagePage::dirty): content hash still catches the mutation and repaints green.
    rewrite_slot(&mut images, green, false);
    let f3 = build(228.0);
    let p3 = painter
        .paint(&Scene::new(&f3, &atlas, &images, size, PARITY_CLEAR).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1))
        .expect("frame 3");
    let plan3 = painter.upload_plan_for(&p3, size, stride);
    apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan3);
    apply_present_rects(&mut present_surface, &cpu_buf, size, stride, plan3.present_rects);
    let r3 = ref_with_images(&f3, &images);
    assert_eq!(cpu_buf, r3, "frame 3: mutated image with cleared dirty flag must still repaint");
    assert_eq!(blit_surface, r3);
    assert_eq!(present_surface, r3);

    // Frame 4: stationary recoloured update to yellow (no scroll), then Frame 5 scrolls while
    // reverting back to green: Prev must track Frame 4's yellow hash so Frame 5 repaints green.
    rewrite_slot(&mut images, yellow, true);
    let p4 = painter
        .paint(&Scene::new(&f3, &atlas, &images, size, PARITY_CLEAR).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1))
        .expect("frame 4");
    let plan4 = painter.upload_plan_for(&p4, size, stride);
    apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan4);
    apply_present_rects(&mut present_surface, &cpu_buf, size, stride, plan4.present_rects);
    assert_eq!(blit_surface, ref_with_images(&f3, &images));

    rewrite_slot(&mut images, green, true);
    let f5 = build(244.0);
    let p5 = painter
        .paint(&Scene::new(&f5, &atlas, &images, size, PARITY_CLEAR).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1))
        .expect("frame 5");
    let plan5 = painter.upload_plan_for(&p5, size, stride);
    apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan5);
    apply_present_rects(&mut present_surface, &cpu_buf, size, stride, plan5.present_rects);
    let r5 = ref_with_images(&f5, &images);
    assert_eq!(cpu_buf, r5, "frame 5: scrolling after recoloured update must repaint reverted pixels");
    assert_eq!(blit_surface, r5);
    assert_eq!(present_surface, r5);
}

#[test]
fn scroll_scratch_reuses_buffers_shrinks_with_hysteresis_and_releases_on_rest() {
    let size = (256u32, 320u32);
    let clip = [0.0, 16.0, 256.0, 304.0];
    let build = |rows: u32, dy: f32| -> Vec<Instance> {
        (0..rows)
            .map(|row| Instance {
                rect: [8.0 + (row % 8) as f32 * 24.0, 32.0 + (row / 8) as f32 * 16.0 + dy, 20.0, 12.0],
                radii: [2.0; 4],
                fill: [0.1 + row as f32 * 0.003, 0.3, 0.5, 1.0],
                params: [0.0, KIND_RECT, 0.0, 0.0],
                clip,
                ..Instance::zeroed()
            })
            .collect()
    };
    let atlas = Atlas::new();
    let images = ImageAtlas::default();
    let stamps = ImageStamps::default();
    let mut scratch = ScrollScratch::default();
    assert_eq!(scratch.retained_bytes(), 0);

    // 1. Burst scroll populates high-capacity `by_key` and tile arrays.
    let burst_old = build(240, 0.0);
    let burst_prev = Prev {
        bins: Bins::of(&Scene::new(&burst_old, &atlas, &images, size, [0.0; 4])),
        flags: Scene::new(&burst_old, &atlas, &images, size, [0.0; 4]).flags(),
        instances: burst_old,
        spatial_nodes: Vec::new(),
        image_hashes: Vec::new(), atlas_resets: 0,
    };
    let burst_new = build(240, -16.0);
    let burst_scene = Scene::new(&burst_new, &atlas, &images, size, [0.0; 4]);
    let burst_bins = Bins::of(&burst_scene);
    let mut fresh = ScrollScratch::default();
    let expected_burst =
        plan(&burst_prev, &burst_scene, &burst_bins, &stamps, &Spawn(1), &mut fresh)
            .expect("burst scroll shift");
    let got_burst =
        plan(&burst_prev, &burst_scene, &burst_bins, &stamps, &Spawn(1), &mut scratch)
            .expect("reused burst scroll shift");
    assert_eq!((got_burst.rect, got_burst.dx, got_burst.dy), (expected_burst.rect, expected_burst.dx, expected_burst.dy));
    assert_eq!(got_burst.clean, expected_burst.clean);
    let burst_caps = scratch.capacities();
    assert!(burst_caps.0 >= 240);
    assert!(scratch.retained_bytes() > 0);

    // First trim keeps peak from the burst window warm (capacity <= 2 * peak).
    scratch.trim_unused();
    assert!(scratch.retained_bytes() > 0);

    // 2. Smaller steady scrolling reuses buffers without growing and matches fresh scratch.
    let small_old = build(24, 0.0);
    let small_prev = Prev {
        bins: Bins::of(&Scene::new(&small_old, &atlas, &images, size, [0.0; 4])),
        flags: Scene::new(&small_old, &atlas, &images, size, [0.0; 4]).flags(),
        instances: small_old,
        spatial_nodes: Vec::new(),
        image_hashes: Vec::new(), atlas_resets: 0,
    };
    let small_new = build(24, -16.0);
    let small_scene = Scene::new(&small_new, &atlas, &images, size, [0.0; 4]);
    let small_bins = Bins::of(&small_scene);
    let caps_before = scratch.capacities();
    for _ in 0..3 {
        let mut fresh_small = ScrollScratch::default();
        let expected =
            plan(&small_prev, &small_scene, &small_bins, &stamps, &Spawn(1), &mut fresh_small)
                .expect("fresh small scroll");
        let got = plan(&small_prev, &small_scene, &small_bins, &stamps, &Spawn(1), &mut scratch)
            .expect("reused small scroll");
        assert_eq!((got.rect, got.dx, got.dy), (expected.rect, expected.dx, expected.dy));
        assert_eq!(got.clean, expected.clean);
    }
    assert_eq!(scratch.capacities(), caps_before, "steady scrolls must not grow scratch capacity");

    // 3. Active trim after smaller window shrinks `by_key` via 2× hysteresis while staying warm.
    scratch.trim_unused();
    let shrunk_caps = scratch.capacities();
    assert!(shrunk_caps.0 < burst_caps.0, "2× hysteresis must shrink burst by_key slack");
    assert!(scratch.retained_bytes() > 0);

    // 4. Active trim with zero scroll usage since previous trim drops all buffers to empty.
    scratch.trim_unused();
    assert_eq!(scratch.retained_bytes(), 0);

    // 5. Rest release_all drops active buffers immediately to zero bytes.
    assert!(
        plan(&small_prev, &small_scene, &small_bins, &stamps, &Spawn(1), &mut scratch).is_some()
    );
    assert!(scratch.retained_bytes() > 0);
    scratch.release_all();
    assert_eq!(scratch.retained_bytes(), 0);
}

#[test]
fn scrolled_isolated_render_layers_and_clipped_tall_layers_keep_scroll_blit_and_pixel_parity() {
    use rune_paint::LayerSpec;

    let (size, clip) = ((384u32, 320u32), [0.0, 32.0, 384.0, 320.0]);
    let (stride, atlas, images) = (size.0 as usize * 4, Atlas::new(), ImageAtlas::default());
    let build = |scroll_y: f32, card_opacity: f32| -> Vec<Instance> {
        let mut out = parity_list_scene(size, clip, scroll_y);
        // 1. Tall scrolled `Show::Render` layer whose bounds stay clamped to `clip` on both ends.
        out.push(Instance::begin_layer([20.0, -120.0 - scroll_y, 120.0, 900.0], clip, LayerSpec { opacity: 0.85, ..LayerSpec::default() }));
        for row in 0..24u32 {
            let y = -100.0 + row as f32 * 36.0 - scroll_y;
            out.push(box_inst([28.0, y, 80.0, 20.0], [0.2 + (row % 5) as f32 * 0.15, 0.7, 0.4, 0.9], clip));
        }
        out.push(Instance::end_layer());
        // 2. Stationary in-place `Show::Render` wrapper with scrolling children inside.
        out.push(Instance::begin_layer([160.0, 32.0, 80.0, 288.0], clip, LayerSpec { opacity: 0.75, ..LayerSpec::default() }));
        for row in 0..24u32 {
            let y = 38.0 + row as f32 * 36.0 - scroll_y;
            out.push(box_inst([168.0, y, 64.0, 20.0], [0.85, 0.35 + (row % 4) as f32 * 0.15, 0.25, 1.0], clip));
        }
        out.push(Instance::end_layer());
        // 3. Per-item scrolled `Show::Render` cards whose `LayerEnd` bytes are identical each frame.
        for row in 0..24u32 {
            let y = 40.0 + row as f32 * 36.0 - scroll_y;
            out.push(Instance::begin_layer([260.0, y, 100.0, 24.0], clip, LayerSpec { opacity: card_opacity, ..LayerSpec::default() }));
            out.push(box_inst([260.0, y, 100.0, 24.0], [0.3, 0.4 + (row % 5) as f32 * 0.1, 0.9, 1.0], clip));
            out.push(Instance::end_layer());
        }
        out
    };
    let (mut painter, bytes) = (CpuPainter::new(2), stride * size.1 as usize);
    let (mut cpu_buf, mut blit_surface, mut present_surface) = (vec![0u8; bytes], vec![0u8; bytes], vec![0u8; bytes]);
    for (step, (scroll_y, opacity)) in [(180.0, 0.7), (196.0, 0.7), (212.0, 0.7), (196.0, 0.7), (180.0, 0.45)].into_iter().enumerate() {
        let insts = build(scroll_y, opacity);
        let p = painter.paint(&Scene::new(&insts, &atlas, &images, size, PARITY_CLEAR).srgb_blend(true), &mut Target::new(&mut cpu_buf, size.0, size.1)).expect("paint");
        let plan = painter.upload_plan_for(&p, size, stride);
        if (1..=3).contains(&step) {
            assert!(plan.blit.is_some(), "step {step}: scrolled isolated layers must keep scroll blit");
            assert!(p.dirty_tiles <= 12, "step {step}: expected only exposed edge tiles dirty, got {}", p.dirty_tiles);
        } else if step == 4 {
            assert!(p.dirty_tiles >= 16, "step {step}: changed layer opacity must repaint card tiles");
        }
        apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan);
        apply_present_rects(&mut present_surface, &cpu_buf, size, stride, plan.present_rects);
        let expected = reference_frame(&insts, size, stride);
        assert_eq!(cpu_buf, expected, "step {step}: cpu_buf diverged");
        assert_eq!(blit_surface, expected, "step {step}: blit_surface diverged");
        assert_eq!(present_surface, expected, "step {step}: present_surface diverged");
    }
}

#[test]
fn inline_cutout_image_keeps_scroll_clean_across_sibling_atlas_upload_and_repaints_on_own_mutation() {
    use rune_paint::LayerSpec;
    use crate::bin::Show;

    let (size, clip) = ((384u32, 320u32), [0.0, 32.0, 384.0, 320.0]);
    let stride = size.0 as usize * 4;
    let (atlas, mut images) = (Atlas::new(), ImageAtlas::default());
    let slot = images.place(&rune_image::Pixels::from_rgba(8, 8, [255, 0, 0, 255].repeat(64)), [32.0, 32.0]).expect("place avatar");
    let build = |scroll_y: f32| -> Vec<Instance> {
        let mut out = parity_list_scene(size, clip, scroll_y);
        let y = 360.0 - scroll_y;
        let mut open = Instance::begin_layer([128.0, y, 32.0, 32.0], clip, LayerSpec::default());
        open.radii = [144.0, y + 16.0, 4.0, 6.0];
        out.push(open);
        out.push(Instance { rect: [128.0, y, 32.0, 32.0], fill: [1.0; 4], uv: slot.rect.map(|v| v as f32), clip, params: [slot.page as f32, KIND_IMAGE, 0.0, 1.0], ..Instance::zeroed() });
        out.push(Instance::end_layer());
        out
    };
    let f0 = build(180.0);
    let bins0 = Bins::of(&Scene::new(&f0, &atlas, &images, size, PARITY_CLEAR).srgb_blend(true));
    assert!(bins0.layers.iter().any(|l| matches!(l.show, Show::InlineCutout(_))));
    let (mut painter, bytes) = (CpuPainter::new(2), stride * size.1 as usize);
    let (mut cpu_buf, mut blit_surface, mut present_surface) = (vec![0u8; bytes], vec![0u8; bytes], vec![0u8; bytes]);
    let mut dirty = [0usize; 3];
    for (step, scroll_y) in [180.0, 196.0, 212.0].into_iter().enumerate() {
        if step == 1 {
            let gen_before = images.pages[slot.page].content_gen();
            let sibling = images.place(&rune_image::Pixels::from_rgba(8, 8, [0, 255, 0, 255].repeat(64)), [32.0, 32.0]).expect("place sibling");
            assert_eq!(sibling.page, slot.page);
            assert_ne!(images.pages[slot.page].content_gen(), gen_before);
        } else if step == 2 {
            let page = &mut images.pages[slot.page];
            let pw = page.width as usize;
            let data = page.data_mut();
            for y in slot.rect[1] as usize..(slot.rect[1] + slot.rect[3]) as usize {
                for x in slot.rect[0] as usize..(slot.rect[0] + slot.rect[2]) as usize {
                    data[(y * pw + x) * 4..][..4].copy_from_slice(&[0, 0, 255, 255]);
                }
            }
        }
        let insts = build(scroll_y);
        let scene = Scene::new(&insts, &atlas, &images, size, PARITY_CLEAR).srgb_blend(true);
        let p = painter.paint(&scene, &mut Target::new(&mut cpu_buf, size.0, size.1)).expect("paint");
        dirty[step] = p.dirty_tiles;
        let plan = painter.upload_plan_for(&p, size, stride);
        if step >= 1 { assert!(plan.blit.is_some(), "step {step}: expected scroll blit"); }
        apply_scroll_plan(&mut blit_surface, &cpu_buf, size, stride, &plan);
        apply_present_rects(&mut present_surface, &cpu_buf, size, stride, plan.present_rects);
        let mut expected = vec![0u8; stride * size.1 as usize];
        paint(&scene, &mut Target::new(&mut expected, size.0, size.1), 1).expect("reference paint");
        assert_eq!(cpu_buf, expected, "step {step}: cpu_buf diverged");
        assert_eq!(blit_surface, expected, "step {step}: blit_surface diverged");
        assert_eq!(present_surface, expected, "step {step}: present_surface diverged");
    }
    assert_eq!(dirty[1], 6, "sibling atlas upload must leave scrolled inline-cutout image tiles clean");
    assert!(dirty[2] > dirty[1], "mutating inline-cutout image's own texels must repaint its tiles");
}
