use super::super::{CpuPainter, Scene, Target, paint};
use super::{Bins, BinsScratch, Show, plan_layers, plan_layers_into};
use crate::pixels::ImageAtlas;
use crate::render::{Instance, KIND_BACKDROP_BLUR, KIND_RECT, LayerSpec, NO_CLIP};
use crate::text::Atlas;

const SIZE: (u32, u32) = (64, 32);
const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

fn quad(bounds: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance { rect: bounds, radii: [0.0; 4], fill, border: [0.0; 4], params: [0.0, KIND_RECT, 0.0, 1.0], uv: [0.0; 4], clip: NO_CLIP, fade: [0; 4] }
}

fn layer() -> Instance { Instance::begin_layer([0.0, 0.0, 64.0, 32.0], NO_CLIP, LayerSpec { opacity: 0.5, ..LayerSpec::default() }) }

/// Paints `instances` twice through a painter into one buffer (the second frame diffs against the
/// first) and once through `paint`, returning the pixel at (4, 4) and the one at (40, 20) of each.
fn painted(instances: &[Instance]) -> Vec<[[u8; 4]; 2]> {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(instances, &atlas, &images, SIZE, [0.0, 0.0, 0.0, 1.0]).srgb_blend(true);
    let at = |buf: &[u8], x: usize, y: usize| { let i = (y * SIZE.0 as usize + x) * 4; [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]] };
    let mut frames = Vec::new();
    let mut painter = CpuPainter::new(2);
    let mut out = vec![0u8; (SIZE.0 * SIZE.1 * 4) as usize];
    for _ in 0..2 {
        painter.paint(&scene, &mut Target::new(&mut out, SIZE.0, SIZE.1)).expect("a painter paints the frame");
        frames.push([at(&out, 4, 4), at(&out, 40, 20)]);
    }
    let mut out = vec![0u8; (SIZE.0 * SIZE.1 * 4) as usize];
    paint(&scene, &mut Target::new(&mut out, SIZE.0, SIZE.1), 2).expect("paint paints the frame");
    frames.push([at(&out, 4, 4), at(&out, 40, 20)]);
    frames
}

/// A layer opened after the frame's first instance and never closed draws nothing, and what came
/// before it still paints.
#[test]
fn an_unclosed_layer_after_the_first_instance_paints_nothing() {
    let red = quad([0.0, 0.0, 16.0, 16.0], RED);
    let instances = [red, layer(), quad([32.0, 16.0, 16.0, 16.0], BLUE)];
    let bins = Bins::of(&Scene::new(&instances, &Atlas::new(), &ImageAtlas::default(), SIZE, [0.0; 4]).srgb_blend(true));
    assert_eq!((bins.layers[0].show, bins.layers[0].end), (Show::Hidden, 2), "the scope runs to the frame's end, hidden");
    for [left, right] in painted(&instances) {
        assert_eq!(left, [0, 0, 255, 255], "the quad before the layer paints");
        assert_eq!(right, [0, 0, 0, 255], "the unclosed layer's contents don't");
    }
}

/// An outer layer left open around a closed inner one hides both; a stray end closes nothing.
#[test]
fn unbalanced_layer_ends_paint_what_is_outside_them() {
    let red = quad([0.0, 0.0, 16.0, 16.0], RED);
    let blue = quad([32.0, 16.0, 16.0, 16.0], BLUE);
    for [left, right] in painted(&[red, layer(), layer(), blue, Instance::end_layer()]) {
        assert_eq!((left, right), ([0, 0, 255, 255], [0, 0, 0, 255]), "only the quad outside the open layer paints");
    }
    for [left, right] in painted(&[Instance::end_layer(), red, Instance::end_layer(), blue]) {
        assert_eq!((left, right), ([0, 0, 255, 255], [255, 0, 0, 255]), "stray ends draw nothing and hide nothing");
    }
}

#[test]
fn bins_refill_and_painter_reuse_match_fresh_bins_across_shrinking_scenes() {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let blur = Instance {
        rect: [8.0, 8.0, 48.0, 24.0],
        radii: [0.0; 4],
        fill: [0.2, 0.2, 0.2, 0.5],
        border: [0.0; 4],
        params: [8.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    let rich = [
        quad([0.0, 0.0, 128.0, 64.0], RED),
        blur,
        Instance::begin_layer([4.0, 4.0, 60.0, 28.0], NO_CLIP, LayerSpec { opacity: 0.75, ..LayerSpec::default() }),
        quad([8.0, 8.0, 32.0, 16.0], BLUE),
        Instance::end_layer(),
        Instance::begin_layer([0.0, 0.0, 64.0, 32.0], NO_CLIP, LayerSpec { opacity: 1.0, ..LayerSpec::default() }),
        quad([64.0, 32.0, 64.0, 32.0], BLUE),
        Instance::end_layer(),
    ];
    let small = [quad([2.0, 2.0, 20.0, 10.0], BLUE)];
    let empty: [Instance; 0] = [];

    let mut reused = Bins::default();
    let mut scratch = BinsScratch::default();
    let mut plans_into = Vec::new();
    let mut scope_into = rune_core::fx::FxHashMap::default();
    let mut open_into = Vec::new();
    for (insts, size) in [(&rich[..], (128, 64)), (&small[..], SIZE), (&empty[..], (32, 16)), (&rich[..], (128, 64))] {
        let scene = Scene::new(insts, &atlas, &images, size, [0.0, 0.0, 0.0, 1.0]).srgb_blend(true);
        let fresh = Bins::of(&scene);
        reused.refill(&scene, &mut scratch);
        assert_eq!((reused.cols, reused.rows), (fresh.cols, fresh.rows));
        assert_eq!(reused.bounds, fresh.bounds);
        assert_eq!(reused.covered, fresh.covered);
        assert_eq!(reused.within, fresh.within);
        assert_eq!(reused.quiet, fresh.quiet);
        assert_eq!(reused.culled, fresh.culled);
        assert_eq!(reused.blurs.len(), fresh.blurs.len());
        assert_eq!(reused.scope, fresh.scope);
        assert_eq!(reused.layers.len(), fresh.layers.len());
        for (a, b) in reused.layers.iter().zip(&fresh.layers) {
            assert_eq!((a.begin, a.end, a.show, a.bounds, a.additive, a.hole, a.turn), (b.begin, b.end, b.show, b.bounds, b.additive, b.hole, b.turn));
        }
        for t in 0..fresh.tile_count() {
            assert_eq!(reused.tile(t), fresh.tile(t), "tile {t} mismatch");
        }
        let (want_plans, want_scope) = plan_layers(insts, size);
        plan_layers_into(insts, size, &mut plans_into, &mut scope_into, &mut open_into);
        assert_eq!(scope_into, want_scope);
        assert_eq!(plans_into.len(), want_plans.len());
    }

    // Multi-frame CpuPainter sequence exercising spare_bins swap, redo reuse, prev.instances reuse, and forget().
    let mut painter = CpuPainter::new(2);
    let mut retained = vec![0u8; 128 * 64 * 4];
    let mut fresh_buf = vec![0u8; 128 * 64 * 4];
    let step2 = [
        quad([0.0, 0.0, 128.0, 64.0], RED),
        blur,
        quad([16.0, 16.0, 48.0, 24.0], BLUE),
    ];
    let step3 = [
        quad([0.0, 0.0, 128.0, 64.0], BLUE),
        blur,
        quad([16.0, 16.0, 48.0, 24.0], RED),
    ];
    for (idx, insts) in [&rich[..], &step2[..], &step3[..], &small[..]].into_iter().enumerate() {
        if idx == 2 {
            painter.forget();
            retained.fill(0);
        }
        let scene = Scene::new(insts, &atlas, &images, (128, 64), [0.0, 0.0, 0.0, 1.0]).srgb_blend(true);
        painter.paint(&scene, &mut Target::new(&mut retained, 128, 64)).expect("painter frame");
        fresh_buf.fill(0);
        paint(&scene, &mut Target::new(&mut fresh_buf, 128, 64), 2).expect("fresh frame");
        assert_eq!(retained, fresh_buf, "frame {idx} retained paint must match fresh paint");
    }
}

#[test]
fn parallel_binning_and_damage_hashes_match_sequential_on_large_non_aligned_scene() {
    use super::super::cache::LayerCache;
    use super::super::damage;
    use super::super::raster::Spawn;

    // Non-tile-aligned viewport (270 x 140) exercises partial right/bottom edge tiles in both
    // flat-tile hashing and full-tile occlusion candidate checks.
    let size = (270u32, 140u32);
    let mut instances = Vec::with_capacity(2600);
    // Flat background + edge-covering rect.
    instances.push(quad([0.0, 0.0, 270.0, 140.0], [0.1, 0.1, 0.12, 1.0]));
    instances.push(quad([256.0, 128.0, 64.0, 32.0], [0.2, 0.3, 0.4, 1.0]));
    // Over PARALLEL_BIN_MIN (2048) contiguous non-scope instances containing a top-level
    // BackdropBlur and a full-tile opaque rect.
    for k in 0..2300u32 {
        if k == 1100 {
            instances.push(Instance {
                rect: [64.0, 32.0, 64.0, 32.0],
                radii: [0.0; 4],
                fill: [0.2, 0.2, 0.2, 0.5],
                border: [0.0; 4],
                params: [4.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
                uv: [0.0; 4],
                clip: NO_CLIP,
                fade: [0; 4],
            });
            continue;
        }
        if k == 1500 {
            instances.push(quad([128.0, 64.0, 64.0, 32.0], BLUE));
            continue;
        }
        let x = ((k * 37) % 250) as f32;
        let y = ((k * 53) % 126) as f32;
        instances.push(quad([x, y, 8.0, 6.0], if k.is_multiple_of(2) { RED } else { BLUE }));
    }
    // Scissored flat layer containing another non-scope run plus a nested degraded blur.
    instances.push(Instance::begin_layer([10.0, 10.0, 200.0, 100.0], [10.0, 10.0, 210.0, 110.0], LayerSpec::default()));
    instances.push(quad([20.0, 20.0, 80.0, 40.0], RED));
    instances.push(Instance::end_layer());

    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(&instances, &atlas, &images, size, [0.0, 0.0, 0.0, 1.0]).srgb_blend(true);

    let seq_bins = Bins::of(&scene);
    let mut par_bins = Bins::default();
    let mut scratch = BinsScratch::default();
    let mut cache = LayerCache::default();
    let exec_par = Spawn(4);
    let mut cache_stamps = super::super::image_stamps::ImageStamps::default();
    par_bins.refill_with_cache(&scene, &mut scratch, Some((&mut cache, &mut cache_stamps, &exec_par)));

    assert_eq!(par_bins.bounds, seq_bins.bounds);
    assert_eq!(par_bins.within, seq_bins.within);
    assert_eq!(par_bins.covered, seq_bins.covered);
    assert_eq!(par_bins.quiet, seq_bins.quiet);
    assert_eq!(par_bins.culled, seq_bins.culled);
    assert_eq!(par_bins.blurs.len(), seq_bins.blurs.len());
    for t in 0..seq_bins.tile_count() {
        assert_eq!(par_bins.tile(t), seq_bins.tile(t), "tile {t} mismatch");
    }

    let (mut each_seq, mut out_seq, mut flats_seq) = (Vec::new(), Vec::new(), Vec::new());
    let (mut each_par, mut out_par, mut flats_par) = (Vec::new(), Vec::new(), Vec::new());
    let exec_seq = Spawn(1);
    let mut stamps_seq = super::super::image_stamps::ImageStamps::default();
    let mut stamps_par = super::super::image_stamps::ImageStamps::default();
    damage::hashes(&scene, &seq_bins, &mut each_seq, &mut out_seq, &mut flats_seq, &mut stamps_seq, &exec_seq);
    damage::hashes(&scene, &par_bins, &mut each_par, &mut out_par, &mut flats_par, &mut stamps_par, &exec_par);
    assert_eq!(each_par, each_seq, "parallel instance hashes must match sequential");
    assert_eq!(out_par, out_seq, "parallel tile hashes must match sequential");
}

#[test]
fn empty_and_inverted_fractional_clips_hide_layers_and_paint_zero_pixels() {
    use crate::render::pack_u64_f32;

    let size = (64u32, 64u32);
    let box_r = [0.0, 0.0, 64.0, 64.0];
    let body = quad(box_r, RED);
    let empty_clips = [
        [10.4, 20.4, 10.4, 20.4],
        [10.4, 20.6, 10.4, 50.0],
        [10.6, 20.4, 10.4, 50.0],
    ];

    let mut instances = Vec::new();
    for clip in empty_clips {
        let clipped_quad = Instance { clip, ..body };
        assert_eq!(
            clipped_quad.pixel_bounds(size.0 as i32, size.1 as i32),
            [0; 4],
            "empty/inverted fractional clip {clip:?} must yield empty pixel_bounds"
        );
        instances.push(clipped_quad);

        let mut rounded = Instance::begin_layer(box_r, clip, LayerSpec::default());
        rounded.round_clip_corners([6.0; 4]);
        let mut cached = Instance::begin_layer(box_r, clip, LayerSpec::default());
        cached.params[3] = 1.0;
        cached.radii = pack_u64_f32(77);
        cached.uv = pack_u64_f32(3);

        let layer_cases = [
            // Opacity layer
            Instance::begin_layer(box_r, clip, LayerSpec { opacity: 0.5, ..LayerSpec::default() }),
            body,
            Instance::end_layer(),
            // Rounded clip layer
            rounded,
            body,
            Instance::end_layer(),
            // Quarter-turned layer
            Instance::begin_layer(box_r, clip, LayerSpec::default()).turned(std::f32::consts::FRAC_PI_2, [32.0, 32.0]),
            body,
            Instance::end_layer(),
            // Cached layer
            cached,
            body,
            Instance::end_layer(),
            // Inline flat layer
            Instance::begin_layer(box_r, clip, LayerSpec::default()),
            body,
            Instance::end_layer(),
        ];
        let (plans, _) = plan_layers(&layer_cases, size);
        for plan in &plans {
            assert_eq!(plan.show, Show::Hidden, "clip {clip:?} must plan Show::Hidden: {plan:?}");
            assert_eq!(plan.bounds, [0; 4], "clip {clip:?} must have empty bounds: {plan:?}");
            assert_eq!(plan.vis, [0; 4], "clip {clip:?} must have empty vis: {plan:?}");
        }
        instances.extend(layer_cases);
    }

    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(&instances, &atlas, &images, size, [0.0; 4]).srgb_blend(true);
    let mut out = vec![0u8; (size.0 * size.1 * 4) as usize];
    paint(&scene, &mut Target::new(&mut out, size.0, size.1), 1).expect("cpu paints empty clip scene");
    assert!(
        out.iter().all(|&b| b == 0),
        "empty/inverted fractional clips must emit zero non-zero pixels on cpu_boot"
    );

    // Non-empty subpixel clip still produces positive pixel bounds and red coverage at (10, 20).
    let sub_quad = Instance { clip: [10.4, 20.4, 10.6, 20.6], ..body };
    let b = sub_quad.pixel_bounds(size.0 as i32, size.1 as i32);
    assert!(b[2] > b[0] && b[3] > b[1], "non-empty subpixel clip must have non-empty bounds: {b:?}");
    let sub_scene = Scene::new(std::slice::from_ref(&sub_quad), &atlas, &images, size, [0.0; 4]).srgb_blend(true);
    out.fill(0);
    paint(&sub_scene, &mut Target::new(&mut out, size.0, size.1), 1).expect("cpu paints subpixel clip");
    let at = ((20 * size.0 + 10) * 4) as usize;
    assert!(
        out[at + 2] > 0 && out[at + 3] > 0,
        "non-empty subpixel clip must render red coverage at (10, 20), got BGRA={:?}",
        &out[at..at + 4]
    );
}

#[test]
fn bins_patch_tiles_matches_fresh_bins_across_adds_removes_and_edge_tiles() {
    use super::pack_edit;

    let size = (256u32, 96u32); // 4x3 = 12 tiles
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let mut insts = vec![
        quad([4.0, 4.0, 16.0, 12.0], RED),     // inst 0: tile 0
        quad([70.0, 4.0, 16.0, 12.0], BLUE),   // inst 1: tile 1
        quad([200.0, 70.0, 20.0, 16.0], RED),  // inst 2: tile 11 (last tile)
        quad([10.0, 40.0, 120.0, 16.0], BLUE), // inst 3: tiles 4, 5, 6
    ];
    let scene0 = Scene::new(&insts, &atlas, &images, size, [0.0; 4]).srgb_blend(true);
    let mut patched = Bins::of(&scene0);
    let mut spare = Bins::default();

    // Move inst 0 from tile 0 -> tile 1 (consecutive edited tiles 0, 1), move inst 2 from last tile
    // 11 -> tile 0, and move inst 3 from tiles 4..=6 -> tiles 5..=7.
    insts[0].rect = [72.0, 6.0, 16.0, 12.0];
    insts[2].rect = [8.0, 6.0, 20.0, 16.0];
    insts[3].rect = [80.0, 40.0, 120.0, 16.0];
    let scene1 = Scene::new(&insts, &atlas, &images, size, [0.0; 4]).srgb_blend(true);
    let fresh = Bins::of(&scene1);

    let mut edits = vec![
        pack_edit(0, 0, false),
        pack_edit(1, 0, true),
        pack_edit(11, 2, false),
        pack_edit(0, 2, true),
        pack_edit(4, 3, false),
        pack_edit(7, 3, true),
    ];
    edits.sort_unstable();
    patched.patch_tiles(&mut spare, &edits);
    for idx in [0usize, 2, 3] {
        patched.bounds[idx] = super::pixel_bounds(&insts[idx], size.0 as i32, size.1 as i32);
    }

    assert_eq!(patched.bounds, fresh.bounds);
    assert_eq!(patched.len(), fresh.len());
    for t in 0..fresh.tile_count() {
        assert_eq!(patched.tile(t), fresh.tile(t), "patched tile {t} diverged from fresh");
    }
}

#[test]
fn clip_row_span_matches_clip_alpha_across_vertical_fade_plain_and_rounded() {
    use super::super::shade::Clip;
    use super::{EMPTY, clip_row_span, clip_span};
    use crate::render::pack_fade;

    let clip_rect = [16.0, 12.0, 112.0, 84.0];
    let make = |rect: [f32; 4], fade_w: [f32; 4], rounded: bool| -> Clip {
        let mut inst = quad([0.0, 0.0, 128.0, 96.0], RED);
        inst.clip = rect;
        if fade_w != [0.0; 4] {
            inst.fade = pack_fade(fade_w, rect, rect);
        }
        if rounded {
            inst.round_clip_corners([10.0; 4]);
        }
        Clip::of(&inst)
    };

    let cases = [
        ("fractional_plain", make([16.25, 12.25, 111.75, 83.75], [0.0; 4], false), false),
        ("vertical_smoothstep", make(clip_rect, [0.0, 24.0, 0.0, 24.0], false), true),
        ("vertical_linear", make(clip_rect, [0.0, -24.0, 0.0, -24.0], false), true),
        ("rounded_vertical_fade", make(clip_rect, [0.0, 24.0, 0.0, 24.0], true), true),
        ("overlapping_vertical_fade", make([16.0, 20.0, 112.0, 52.0], [0.0, 24.0, 0.0, 24.0], false), true),
    ];

    for (label, clip, expect_faded_hits) in cases {
        let mut faded_hits = 0usize;
        for y in 0..96u32 {
            let py = y as f32 + 0.5;
            let (span, row_alpha) = clip_row_span(&clip, py);
            let full = clip_span(&clip, py);
            if full.0 > full.1 && span.0 <= span.1 && row_alpha > 0.0 && row_alpha < 1.0 {
                faded_hits += 1;
            }
            if span.0 <= span.1 {
                for x in 0..128u32 {
                    let px = x as f32 + 0.5;
                    if px >= span.0 && px <= span.1 {
                        assert_eq!(
                            row_alpha.to_bits(),
                            clip.alpha([px, py]).to_bits(),
                            "{label}: row_alpha mismatch at ({px}, {py})",
                        );
                    }
                }
            }
        }
        if expect_faded_hits {
            assert!(faded_hits > 0, "{label}: expected non-empty faded row spans");
        }
    }

    let inv = make([40.0, 40.0, 40.0, 60.0], [0.0, 8.0, 0.0, 8.0], false);
    assert_eq!(clip_row_span(&inv, 45.5), (EMPTY, 0.0));
}

#[test]
fn parallel_bins_across_many_layer_scopes_matches_single_thread() {
    use super::super::cache::LayerCache;
    use super::super::image_stamps::ImageStamps;
    use super::super::raster::Spawn;

    let size = (512u32, 320u32);
    let mut insts = Vec::with_capacity(2200);
    insts.push(quad([0.0, 0.0, 512.0, 320.0], RED));

    // 32 small non-scope runs (~55 instances each = ~1,760 visible non-scope instances > PARALLEL_BIN_MIN)
    // interleaved with Flat, Render, Hidden layers, full-tile rects, and a top-level BackdropBlur.
    for group in 0..32u32 {
        let gx = (group % 8) as f32 * 64.0;
        let gy = (group / 8) as f32 * 80.0;
        match group % 4 {
            0 => {
                for k in 0..55u32 {
                    let x = gx + (k % 11) as f32 * 5.0;
                    let y = gy + (k / 11) as f32 * 14.0;
                    insts.push(quad([x, y, 20.0, 12.0], BLUE));
                }
                if group == 4 {
                    insts.push(Instance {
                        rect: [128.0, 96.0, 40.0, 35.0],
                        radii: [8.0; 4],
                        fill: [0.0, 0.0, 0.0, 0.8],
                        border: [0.0; 4],
                        params: [6.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
                        uv: [0.0; 4],
                        clip: NO_CLIP,
                        fade: [0; 4],
                    });
                }
                if group == 12 {
                    insts.push(quad([0.0, 0.0, 128.0, 64.0], RED));
                }
            }
            1 => {
                let clip = [gx, gy, gx + 64.0, gy + 80.0];
                insts.push(Instance::begin_layer([gx, gy, 64.0, 80.0], clip, LayerSpec::default()));
                for k in 0..55u32 {
                    insts.push(quad([gx + (k % 8) as f32 * 7.0, gy + (k / 8) as f32 * 10.0, 16.0, 10.0], BLUE));
                }
                insts.push(Instance::end_layer());
            }
            2 => {
                insts.push(Instance::begin_layer(
                    [gx, gy, 64.0, 80.0],
                    NO_CLIP,
                    LayerSpec { opacity: 0.65, ..LayerSpec::default() },
                ));
                for k in 0..55u32 {
                    insts.push(quad([gx + (k % 8) as f32 * 7.0, gy + (k / 8) as f32 * 10.0, 16.0, 10.0], RED));
                }
                insts.push(Instance::end_layer());
            }
            _ => {
                insts.push(Instance::begin_layer(
                    [gx, gy, 64.0, 80.0],
                    NO_CLIP,
                    LayerSpec { opacity: 0.0, ..LayerSpec::default() },
                ));
                for k in 0..20u32 {
                    insts.push(quad([gx + k as f32, gy, 10.0, 10.0], RED));
                }
                insts.push(Instance::end_layer());
                for k in 0..55u32 {
                    insts.push(quad([gx + (k % 8) as f32 * 7.0, gy + (k / 8) as f32 * 10.0, 16.0, 10.0], BLUE));
                }
            }
        }
    }

    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(&insts, &atlas, &images, size, [0.0, 0.0, 0.0, 1.0]).srgb_blend(true);

    let mut single = Bins::default();
    let mut single_scratch = BinsScratch::default();
    let mut single_cache = LayerCache::default();
    let mut single_stamps = ImageStamps::default();
    single.refill_with_cache(
        &scene,
        &mut single_scratch,
        Some((&mut single_cache, &mut single_stamps, &Spawn(1))),
    );

    let mut multi = Bins::default();
    let mut multi_scratch = BinsScratch::default();
    let mut multi_cache = LayerCache::default();
    let mut multi_stamps = ImageStamps::default();
    multi.refill_with_cache(
        &scene,
        &mut multi_scratch,
        Some((&mut multi_cache, &mut multi_stamps, &Spawn(4))),
    );

    assert_eq!(multi.bounds, single.bounds);
    assert_eq!(multi.within, single.within);
    assert_eq!(multi.covered, single.covered);
    assert_eq!(multi.quiet, single.quiet);
    assert_eq!(multi.culled, single.culled);
    assert_eq!(multi.blurs.len(), single.blurs.len());
    for (a, b) in multi.blurs.iter().zip(&single.blurs) {
        assert_eq!(a.0, b.0);
        assert_eq!(a.1.region, b.1.region);
    }
    assert_eq!(multi.scope, single.scope);
    assert_eq!(multi.layers.len(), single.layers.len());
    for t in 0..single.tile_count() {
        assert_eq!(multi.tile(t), single.tile(t), "parallel tile {t} diverged from single-threaded");
    }
}
