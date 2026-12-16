//! Deterministic CPU unit tests for `El::effect_backdrop(true)` parity (#7699), covering
//! zero-overhead non-backdrop slots, multi-threaded W3C blend determinism, `#7565` bounded/coalesced
//! sub-rect batching and out-of-scissor clamping, isolated `Show::Render` layers with CSS Backdrop
//! Root, `EffectFallback` suppression, and retained multi-frame `CpuPainter` soundness.

use std::collections::HashMap;

use super::effect::{CPU_EFFECT_GAUGE, MAX_RETAINED_EFFECT_BUF_BYTES};
use super::{
    CpuEffectSite, CpuPainter, CpuPixelFormat, NeedsGpu, Scene, Target, paint, paint_with,
};
use crate::render::BlendMode;
use crate::{Color, El, Env, Runtime, effect, el};

fn srgb(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color {
        r: rune_motion::srgb_decode(f32::from(r) / 255.0),
        g: rune_motion::srgb_decode(f32::from(g) / 255.0),
        b: rune_motion::srgb_decode(f32::from(b) / 255.0),
        a: f32::from(a) / 255.0,
    }
}

fn px_at(buf: &[u8], stride: usize, x: u32, y: u32) -> [u8; 4] {
    let i = y as usize * stride + x as usize * 4;
    [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
}

fn build_rt<S: 'static>(
    state: S,
    view: fn(&S, &mut crate::Cx<S>) -> El,
    size: (u32, u32),
) -> Runtime<S> {
    let mut rt = Runtime::new(
        state,
        view,
        (size.0 as f32, size.1 as f32),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt
}

fn scene_of<S: 'static>(rt: &Runtime<S>, size: (u32, u32), clear: [f32; 4]) -> Scene<'_> {
    Scene::new(&rt.instances, &rt.text.atlas, &rt.images, size, clear)
        .srgb_blend(true)
        .fade_stops(rt.fade_stops())
        .backdrop_filters(rt.core().backdrop_filters())
        .effect_backdrops(rt.core().effect_backdrops())
}

#[test]
fn non_backdrop_slot_and_plain_paint_have_zero_effect_scratch_overhead() {
    assert_eq!(CPU_EFFECT_GAUGE.kind(), procwatch::GaugeKind::Heap);
    let rt = build_rt(
        (),
        |_, _| {
            el().w_full()
                .h_full()
                .fill(srgb(20, 40, 60, 255))
                .child(effect(1).absolute(8.0, 8.0).size(32.0, 24.0))
        },
        (64, 64),
    );

    let mut painter = CpuPainter::new(2);
    let mut buf = vec![0u8; 64 * 64 * 4];
    let scene = scene_of(&rt, (64, 64), [0.0, 0.0, 0.0, 1.0]);

    // Plain `paint` without a hook leaves effect scratch completely unallocated.
    painter
        .paint(&scene, &mut Target::new(&mut buf, 64, 64))
        .expect("plain paint");
    assert_eq!(painter.effect_scratch_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(painter.effect_scratch_gauge_bytes(), 0);
    }

    // `paint_with` on a slot with `effect_backdrop(false)` receives `backdrop == None`
    // and keeps effect scratch at zero capacity.
    let mut saw_slot = false;
    painter
        .paint_with(&scene, &mut Target::new(&mut buf, 64, 64), &mut |site| {
            saw_slot = true;
            assert_eq!(site.mark, 1);
            assert_eq!(site.format, CpuPixelFormat::Bgra8Premul);
            assert!(site.backdrop.is_none(), "effect_backdrop(false) must pass None backdrop");
            let [sx, sy, sw, sh] = site.scissor;
            for y in sy..sy + sh {
                for x in sx..sx + sw {
                    let p = [site.origin[0] + x as f32 + 0.5, site.origin[1] + y as f32 + 0.5];
                    let cov = site.box_coverage(p) * site.clip_alpha(p);
                    if cov > 0.0 {
                        site.target.blend_over_rgba(x, y, [0.0, cov, 0.0, cov]);
                    }
                }
            }
        })
        .expect("paint_with non-backdrop");
    assert!(saw_slot);
    assert_eq!(painter.effect_scratch_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(painter.effect_scratch_gauge_bytes(), 0);
    }
    // Inside slot: pure green (BGRA = [0, 255, 0, 255]). Outside slot: background [60, 40, 20, 255].
    assert_eq!(px_at(&buf, 64 * 4, 16, 16), [0, 255, 0, 255]);
    assert_eq!(px_at(&buf, 64 * 4, 2, 2), [60, 40, 20, 255]);
}

#[test]
fn deterministic_backdrop_w3c_blend_is_bit_exact_across_thread_counts() {
    let rt = build_rt(
        (),
        |_, _| {
            el().w_full()
                .h_full()
                .fill(srgb(240, 120, 60, 255))
                .child(
                    el().absolute(12.0, 12.0)
                        .size(160.0, 96.0)
                        .fill(srgb(80, 180, 220, 255)),
                )
                .child(
                    effect(7)
                        .absolute(40.0, 24.0)
                        .size(120.0, 80.0)
                        .effect_backdrop(true),
                )
                // Later primitive drawn on top of the effect slot must land AFTER the effect hook.
                .child(
                    el().absolute(100.0, 56.0)
                        .size(32.0, 24.0)
                        .fill(srgb(10, 20, 30, 255)),
                )
        },
        (256, 160),
    );
    let scene = scene_of(&rt, (256, 160), [0.0, 0.0, 0.0, 1.0]).compositor(true);
    // Without `paint_with`, `compositor(true)` still reports `NeedsGpu::Effect`.
    assert_eq!(scene.needs_gpu(), Some(NeedsGpu::Effect));

    let run_with_threads = |threads: usize| -> Vec<u8> {
        let mut buf = vec![0u8; 256 * 160 * 4];
        paint_with(&scene, &mut Target::new(&mut buf, 256, 160), threads, &mut |site| {
            let bd = site.backdrop.expect("effect_backdrop(true) provides snapshot");
            assert_eq!(bd.rect(), [0, 0, 256, 160]);
            let [sx, sy, sw, sh] = site.scissor;
            for y in sy..sy + sh {
                for x in sx..sx + sw {
                    let p = [site.origin[0] + x as f32 + 0.5, site.origin[1] + y as f32 + 0.5];
                    let cov = site.box_coverage(p) * site.clip_alpha(p);
                    if cov <= 0.0 {
                        continue;
                    }
                    let below = bd.get_premul_rgba(x, y).expect("pixel inside full backdrop");
                    let tint = [0.5 * cov, 0.25 * cov, 0.75 * cov, cov];
                    let blended = BlendMode::Multiply.blend_premul_f32(tint, below);
                    site.target.write_premul_rgba(x, y, blended);
                }
            }
        })
        .expect("paint_with succeeds even when compositor(true)");
        buf
    };

    let single = run_with_threads(1);
    let quad = run_with_threads(4);
    assert_eq!(single, quad, "1-thread and 4-thread CPU effect backdrop must be bit-exact");

    // Top-of-effect sibling rect must overwrite the effect at (110, 64).
    assert_eq!(px_at(&single, 256 * 4, 110, 64), [30, 20, 10, 255]);
    // Inside effect slot over the cyan rect (80, 180, 220), Multiply with (0.5, 0.25, 0.75) yields
    // approximately R=40, G=45, B=165 (BGRA=[165, 45, 40, 255]).
    let inside = px_at(&single, 256 * 4, 60, 40);
    assert!((i16::from(inside[2]) - 40).abs() <= 1, "R={}", inside[2]);
    assert!((i16::from(inside[1]) - 45).abs() <= 1, "G={}", inside[1]);
    assert!((i16::from(inside[0]) - 165).abs() <= 1, "B={}", inside[0]);
    assert_eq!(inside[3], 255);
}

#[test]
fn bounded_sub_rect_coalescing_and_stride_clamping_match_unbounded_parity() {
    let build_scene_rt = |coalesce: bool| {
        build_rt(
            coalesce,
            |&coal, _| {
                el().w_full()
                    .h_full()
                    .fill(srgb(30, 60, 90, 255))
                    .child(
                        el().absolute(16.0, 16.0)
                            .size(40.0, 40.0)
                            .fill(srgb(200, 40, 40, 255)),
                    )
                    .child(
                        el().absolute(140.0, 16.0)
                            .size(40.0, 40.0)
                            .fill(srgb(40, 200, 40, 255)),
                    )
                    .child(
                        effect(10)
                            .absolute(16.0, 16.0)
                            .size(40.0, 40.0)
                            .effect_backdrop(true)
                            .effect_backdrop_bounded(true)
                            .effect_backdrop_coalesce(coal),
                    )
                    // Disjoint sibling between coalesced slots must not break coalescing or clobber slots.
                    .child(
                        el().absolute(80.0, 16.0)
                            .size(32.0, 32.0)
                            .fill(srgb(240, 220, 30, 255)),
                    )
                    .child(
                        effect(20)
                            .absolute(140.0, 16.0)
                            .size(40.0, 40.0)
                            .effect_backdrop(true)
                            .effect_backdrop_rect([4.0, 4.0, 32.0, 32.0])
                            .effect_backdrop_coalesce(coal),
                    )
            },
            (220, 80),
        )
    };

    let rt_unbatched = build_scene_rt(false);
    let rt_coalesced = build_scene_rt(true);

    // Verify coalescing merges the two disjoint bounded slots into 1 barrier instead of 2!
    let sc_unbatched = scene_of(&rt_unbatched, (220, 80), [0.0, 0.0, 0.0, 1.0]);
    let sc_coalesced = scene_of(&rt_coalesced, (220, 80), [0.0, 0.0, 0.0, 1.0]);
    let bins_unbatched = super::bin::Bins::of(&sc_unbatched.with_cpu_effects(true));
    let bins_coalesced = super::bin::Bins::of(&sc_coalesced.with_cpu_effects(true));
    assert_eq!(bins_unbatched.barriers.len(), 2);
    assert_eq!(bins_coalesced.barriers.len(), 1, "disjoint opted-in bounded slots must coalesce into 1 barrier");

    // Paint with padded stride (`stride > width * 4`) and deliberately attempt out-of-scissor writes.
    let stride = 220 * 4 + 96;
    let sentinel = 0xA5u8;
    let paint_padded = |scene: &Scene<'_>| -> (Vec<u8>, Vec<(u32, [u32; 4], [u32; 4])>) {
        let mut buf = vec![sentinel; stride * 80];
        let mut seen = Vec::new();
        paint_with(scene, &mut Target::with_stride(&mut buf, 220, 80, stride), 2, &mut |site| {
            let bd = site.backdrop.expect("bounded backdrop");
            seen.push((site.mark, site.scissor, bd.rect()));
            // Bounded backdrop rect must match scissor exactly; out-of-rect reads return None.
            assert_eq!(bd.rect(), site.scissor);
            let [sx, sy, sw, sh] = site.scissor;
            assert!(bd.get_bgra(sx.saturating_sub(1), sy).is_none() || sx == 0);
            assert!(bd.get_bgra(sx + sw, sy).is_none());
            // Out-of-scissor writes (including into stride padding!) must be rejected.
            assert!(!site.target.write_bgra(sx + sw, sy, [0xFF; 4]));
            assert!(!site.target.write_bgra(219, 79, [0xFF; 4]));
            assert!(!site.target.blend_over_rgba(sx, sy + sh, [1.0; 4]));
            // Invert RGB strictly inside scissor.
            for y in sy..sy + sh {
                for x in sx..sx + sw {
                    let [b, g, r, a] = bd.get_bgra(x, y).expect("in scissor");
                    assert!(site.target.write_bgra(x, y, [255 - b, 255 - g, 255 - r, a]));
                }
            }
        })
        .expect("padded paint_with");
        // Verify stride padding bytes after column 220 on every row were NEVER touched.
        for y in 0..80 {
            let pad = &buf[y * stride + 220 * 4..(y + 1) * stride];
            assert!(pad.iter().all(|&b| b == sentinel), "stride padding corrupted on row {y}");
        }
        (buf, seen)
    };

    let (buf_unbatched, seen_u) = paint_padded(&sc_unbatched);
    let (buf_coalesced, seen_c) = paint_padded(&sc_coalesced);
    assert_eq!(buf_unbatched, buf_coalesced, "coalesced batch pixels must match unbatched byte-for-byte");
    assert_eq!(seen_u, seen_c);
    assert_eq!(seen_c[0], (10, [16, 16, 40, 40], [16, 16, 40, 40]));
    // Slot 20 had explicit element-local `effect_backdrop_rect([4, 4, 32, 32])` -> [144, 20, 32, 32].
    assert_eq!(seen_c[1], (20, [144, 20, 32, 32], [144, 20, 32, 32]));
    // Pixel (141, 17) is inside slot 20's element rect but OUTSIDE its explicit backdrop_rect -> untouched green!
    assert_eq!(px_at(&buf_coalesced, stride, 141, 17), [40, 200, 40, 255]);
    // Pixel (150, 30) is inside slot 20's explicit backdrop_rect -> inverted green [215, 55, 215, 255]!
    assert_eq!(px_at(&buf_coalesced, stride, 150, 30), [215, 55, 215, 255]);
    // Disjoint sibling at (90, 24) painted cleanly in phase 1!
    assert_eq!(px_at(&buf_coalesced, stride, 90, 24), [30, 220, 240, 255]);
}

#[test]
fn isolated_layers_enforce_css_backdrop_root_and_composite_modifiers() {
    let rt = build_rt(
        (),
        |_, _| {
            el().w_full()
                .h_full()
                .fill(srgb(255, 0, 0, 255))
                // Isolated opacity < 1.0 + rounded clip layer containing an effect_backdrop(true) slot.
                .child(
                    el().absolute(16.0, 16.0)
                        .size(64.0, 64.0)
                        .opacity(0.5)
                        .clip_rounded(12.0)
                        .child(
                            el().absolute(0.0, 0.0)
                                .size(32.0, 64.0)
                                .fill(srgb(0, 0, 255, 255)),
                        )
                        .child(
                            effect(31)
                                .absolute(0.0, 0.0)
                                .size(64.0, 64.0)
                                .effect_backdrop(true),
                        ),
                )
                // 90-degree turned isolated layer containing an effect slot.
                .child(
                    el().absolute(100.0, 16.0)
                        .size(48.0, 48.0)
                        .rotate(std::f32::consts::FRAC_PI_2)
                        .child(
                            effect(32)
                                .absolute(0.0, 0.0)
                                .size(48.0, 48.0)
                                .effect_backdrop(true),
                        ),
                )
        },
        (180, 96),
    );

    let scene = scene_of(&rt, (180, 96), [0.0, 0.0, 0.0, 1.0]);
    let mut buf = vec![0u8; 180 * 96 * 4];
    let mut saw_opacity_layer = false;
    let mut saw_turned_layer = false;

    paint_with(&scene, &mut Target::new(&mut buf, 180, 96), 2, &mut |site| {
        assert!(site.in_layer, "effect inside isolated Show::Render layer must report in_layer=true");
        let bd = site.backdrop.expect("layer backdrop snapshot");
        match site.mark {
            31 => {
                saw_opacity_layer = true;
                assert_eq!(site.origin, [16.0, 16.0]);
                // Root window-space `instance.rect` is preserved even inside isolated layer!
                assert_eq!(site.instance.rect, [16.0, 16.0, 64.0, 64.0]);
                // CSS Backdrop Root: left half of layer has blue rect; right half MUST be cleared
                // transparent `[0, 0, 0, 0]` (NOT the red window background behind the layer!).
                assert_eq!(bd.get_bgra(8, 32), Some([255, 0, 0, 255]));
                assert_eq!(bd.get_bgra(48, 32), Some([0, 0, 0, 0]));
                // Paint solid green on right half so parent opacity=0.5 blends 50% green over red.
                let [sx, sy, sw, sh] = site.scissor;
                for y in sy..sy + sh {
                    for x in sx..sx + sw {
                        if x >= 32 {
                            site.target.write_bgra(x, y, [0, 255, 0, 255]);
                        }
                    }
                }
            }
            32 => {
                saw_turned_layer = true;
                // CSS Backdrop Root inside 90° turned layer is also cleared transparent.
                assert_eq!(bd.get_bgra(4, 4), Some([0, 0, 0, 0]));
                // Paint top half cyan (in upright coords); 90° clockwise rotation moves top to right!
                let [sx, sy, sw, sh] = site.scissor;
                for y in sy..sy + sh {
                    for x in sx..sx + sw {
                        if y < sh / 2 {
                            site.target.write_bgra(x, y, [255, 255, 0, 255]);
                        }
                    }
                }
            }
            other => panic!("unexpected mark {other}"),
        }
    })
    .expect("isolated layer paint_with");

    assert!(saw_opacity_layer && saw_turned_layer);
    // At (64, 48) (right half of opacity=0.5 layer over red bg): ~50% green + ~50% red -> [0, ~128, ~128, 255].
    let blended = px_at(&buf, 180 * 4, 64, 48);
    assert!((i16::from(blended[1]) - 128).abs() <= 2, "G={}", blended[1]);
    assert!((i16::from(blended[2]) - 128).abs() <= 2, "R={}", blended[2]);
    // At rounded corner (16, 16) clipped out by clip_rounded(12.0): pure red background survives!
    assert_eq!(px_at(&buf, 180 * 4, 16, 16), [0, 0, 255, 255]);
    // Turned layer: 90° CW moved upright top half (cyan) onto right half of [100..148, 16..64].
    assert_eq!(px_at(&buf, 180 * 4, 140, 40), [255, 255, 0, 255]);
    assert_eq!(px_at(&buf, 180 * 4, 108, 40), [0, 0, 255, 255]);
}

#[test]
fn active_hook_suppresses_effect_fallback_culling_and_supports_paint_fallback() {
    let rt = build_rt(
        (),
        |_, _| {
            el().w_full()
                .h_full()
                .fill(srgb(240, 200, 40, 255))
                // Full-viewport opaque effect_fallback would cull background if not suppressed when cpu_effects=true!
                .child(
                    effect(40)
                        .w_full()
                        .h_full()
                        .effect_backdrop(true)
                        .effect_fallback(srgb(10, 20, 30, 255)),
                )
        },
        (128, 64),
    );
    let scene = scene_of(&rt, (128, 64), [0.0, 0.0, 0.0, 1.0]);

    // 1. Without a hook, fallback paints [30, 20, 10, 255].
    let mut plain_buf = vec![0u8; 128 * 64 * 4];
    paint(&scene, &mut Target::new(&mut plain_buf, 128, 64), 1).expect("plain fallback");
    assert_eq!(px_at(&plain_buf, 128 * 4, 32, 32), [30, 20, 10, 255]);

    // 2. With an active hook, fallback NEVER culls the yellow background underneath!
    let mut hook_buf = vec![0u8; 128 * 64 * 4];
    let mut saw_bg = [0u8; 4];
    paint_with(&scene, &mut Target::new(&mut hook_buf, 128, 64), 2, &mut |site| {
        saw_bg = site.backdrop.expect("backdrop").get_bgra(32, 32).expect("px");
    })
    .expect("active hook");
    assert_eq!(saw_bg, [40, 200, 240, 255], "fallback must never cull backdrop under active hook");
    assert_eq!(px_at(&hook_buf, 128 * 4, 32, 32), [40, 200, 240, 255]);

    // 3. Explicit `site.paint_fallback()` draws the packed fallback on demand.
    let mut fb_buf = vec![0u8; 128 * 64 * 4];
    paint_with(&scene, &mut Target::new(&mut fb_buf, 128, 64), 1, &mut |site| {
        assert!(site.paint_fallback());
    })
    .expect("explicit paint_fallback");
    assert_eq!(fb_buf, plain_buf);
}

#[test]
fn retained_painter_soundness_partial_damage_idle_zero_tiles_and_memory_bounds() {
    #[derive(Clone, Copy)]
    struct State {
        left_r: u8,
        right_b: u8,
    }
    fn view(s: &State, _: &mut crate::Cx<State>) -> El {
        el().w_full()
            .h_full()
            .fill(srgb(20, 20, 20, 255))
            // Left bounded backdrop effect spanning 2 tiles horizontally ([16..96, 8..28]).
            .child(
                el().absolute(16.0, 8.0)
                    .size(40.0, 20.0)
                    .fill(srgb(s.left_r, 40, 40, 255)),
            )
            .child(
                effect(51)
                    .absolute(16.0, 8.0)
                    .size(80.0, 20.0)
                    .effect_backdrop(true)
                    .effect_backdrop_bounded(true),
            )
            // Stationary right rect far outside the bounded slot.
            .child(
                el().absolute(200.0, 8.0)
                    .size(40.0, 20.0)
                    .fill(srgb(40, 40, s.right_b, 255)),
            )
    }

    let size = (256u32, 64u32);
    let mut rt = build_rt(State { left_r: 100, right_b: 180 }, view, size);
    let mut painter = CpuPainter::new(2);
    let mut retained = vec![0u8; (size.0 * size.1 * 4) as usize];

    let blend_hook = |site: &mut CpuEffectSite<'_>| {
        let _bd = site.backdrop.expect("bounded backdrop");
        let [sx, sy, sw, sh] = site.scissor;
        for y in sy..sy + sh {
            for x in sx..sx + sw {
                // Semi-transparent blend: would visibly double-blend if partial tiles weren't repainted cleanly!
                site.target.blend_over_rgba(x, y, [0.0, 0.5, 0.0, 0.5]);
            }
        }
    };

    // Frame 1: initial full paint.
    let s1 = scene_of(&rt, size, [0.0, 0.0, 0.0, 1.0]).effects_unchanged(true);
    let p1 = painter
        .paint_with(&s1, &mut Target::new(&mut retained, size.0, size.1), &mut |s| blend_hook(s))
        .expect("frame 1");
    assert_eq!(p1.dirty_tiles, p1.tiles);

    // Frame 2: identical scene with `effects_unchanged(true)` -> 0 dirty tiles, 0 hook calls!
    let mut calls = 0usize;
    let p2 = painter
        .paint_with(&s1, &mut Target::new(&mut retained, size.0, size.1), &mut |s| {
            calls += 1;
            blend_hook(s);
        })
        .expect("frame 2 idle");
    assert_eq!(p2.dirty_tiles, 0, "idle frame with effects_unchanged(true) must paint 0 tiles");
    assert_eq!(calls, 0);

    // Frame 3: change ONLY the left tile under the bounded effect -> must expand across BOTH tiles
    // of the bounded effect (no double-blending on tile 1!) while keeping right-side tiles clean!
    rt.update(|s, tx| { s.left_r = 220; tx.instant(); });
    rt.frame(0.016);
    let s3 = scene_of(&rt, size, [0.0, 0.0, 0.0, 1.0]).effects_unchanged(true);
    let p3 = painter
        .paint_with(&s3, &mut Target::new(&mut retained, size.0, size.1), &mut |s| blend_hook(s))
        .expect("frame 3 partial");
    assert!(p3.dirty_tiles > 0 && p3.dirty_tiles < p3.tiles, "bounded partial damage must stay < total tiles ({}/{})", p3.dirty_tiles, p3.tiles);

    let mut fresh = vec![0u8; (size.0 * size.1 * 4) as usize];
    paint_with(&s3, &mut Target::new(&mut fresh, size.0, size.1), 1, &mut |s| blend_hook(s))
        .expect("fresh reference");
    assert_eq!(retained, fresh, "retained multi-frame paint_with must match fresh paint bit-for-bit (no double-blending)");

    // Frame 4: change ONLY right-side rect outside bounded slot -> effect hook is NOT called!
    rt.update(|s, tx| { s.right_b = 250; tx.instant(); });
    rt.frame(0.016);
    let s4 = scene_of(&rt, size, [0.0, 0.0, 0.0, 1.0]).effects_unchanged(true);
    let mut right_calls = 0usize;
    let p4 = painter
        .paint_with(&s4, &mut Target::new(&mut retained, size.0, size.1), &mut |s| {
            right_calls += 1;
            blend_hook(s);
        })
        .expect("frame 4 right only");
    assert!(p4.dirty_tiles > 0 && p4.dirty_tiles < p4.tiles);
    assert_eq!(right_calls, 0, "stationary bounded effect outside dirty region must not re-run");

    // Memory lifecycle: `trim_unused` (after idle trim window) & `give_back` release scratch to 0.
    let mut resident = HashMap::new();
    painter.trim_unused(&mut resident); // first trim resets used_since_trim
    painter.trim_unused(&mut resident); // second trim while idle frees to 0
    assert_eq!(painter.effect_scratch_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(painter.effect_scratch_gauge_bytes(), 0);
    }

    // Oversized (> 1 MiB) unbounded backdrop releases immediately at `end_frame()`.
    let big_size = (640u32, 512u32); // 640 * 512 * 4 = 1.31 MiB > MAX_RETAINED_EFFECT_BUF_BYTES
    assert!(big_size.0 as usize * big_size.1 as usize * 4 > MAX_RETAINED_EFFECT_BUF_BYTES);
    let big_rt = build_rt(
        (),
        |_, _| effect(99).w_full().h_full().effect_backdrop(true),
        big_size,
    );
    let big_scene = scene_of(&big_rt, big_size, [0.1, 0.2, 0.3, 1.0]);
    let mut big_buf = vec![0u8; (big_size.0 * big_size.1 * 4) as usize];
    painter
        .paint_with(&big_scene, &mut Target::new(&mut big_buf, big_size.0, big_size.1), &mut |site| {
            assert_eq!(site.backdrop.expect("big backdrop").rect(), [0, 0, 640, 512]);
        })
        .expect("big paint_with");
    assert!(
        painter.effect_scratch_bytes() <= 1024,
        "oversized > 1 MiB snapshot must release at end_frame(), kept {} B",
        painter.effect_scratch_bytes()
    );
    painter.give_back(true, &mut resident);
    assert_eq!(painter.effect_scratch_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(painter.effect_scratch_gauge_bytes(), 0);
    }
}

#[test]
fn strict_painter_order_interleaves_top_level_and_isolated_layer_effect_hooks() {
    let rt = build_rt(
        (),
        |_, _| {
            el().w_full()
                .h_full()
                .fill(srgb(20, 40, 60, 255))
                // Top-level slot 1 (even with coalesce=true, must NOT jump ahead of slot 2!).
                .child(
                    effect(1)
                        .absolute(8.0, 8.0)
                        .size(32.0, 32.0)
                        .effect_backdrop(true)
                        .effect_backdrop_bounded(true)
                        .effect_backdrop_coalesce(true),
                )
                // Isolated opacity < 1.0 layer containing slot 2.
                .child(
                    el().absolute(56.0, 8.0)
                        .size(32.0, 32.0)
                        .opacity(0.5)
                        .child(
                            effect(2)
                                .absolute(0.0, 0.0)
                                .size(32.0, 32.0)
                                .effect_backdrop(true),
                        ),
                )
                // Top-level slot 3 overlapping slot 2's composited output AND opting into coalesce.
                .child(
                    effect(3)
                        .absolute(56.0, 8.0)
                        .size(32.0, 32.0)
                        .effect_backdrop(true)
                        .effect_backdrop_bounded(true)
                        .effect_backdrop_coalesce(true),
                )
        },
        (128, 64),
    );

    let scene = scene_of(&rt, (128, 64), [0.0, 0.0, 0.0, 1.0]);
    let mut buf = vec![0u8; 128 * 64 * 4];
    let mut order = Vec::new();
    let mut slot3_saw_layer = [0u8; 4];

    paint_with(&scene, &mut Target::new(&mut buf, 128, 64), 2, &mut |site| {
        order.push(site.mark);
        let [sx, sy, sw, sh] = site.scissor;
        match site.mark {
            1 => {
                assert!(!site.in_layer);
                for y in sy..sy + sh {
                    for x in sx..sx + sw {
                        site.target.write_bgra(x, y, [0, 0, 255, 255]);
                    }
                }
            }
            2 => {
                assert!(site.in_layer);
                assert_eq!(site.backdrop.expect("layer backdrop").get_bgra(4, 4), Some([0, 0, 0, 0]));
                for y in sy..sy + sh {
                    for x in sx..sx + sw {
                        site.target.write_bgra(x, y, [0, 255, 0, 255]);
                    }
                }
            }
            3 => {
                assert!(!site.in_layer);
                slot3_saw_layer = site
                    .backdrop
                    .expect("slot 3 backdrop")
                    .get_bgra(64, 16)
                    .expect("slot 3 center");
            }
            other => panic!("unexpected mark {other}"),
        }
    })
    .expect("strict painter-order paint_with");

    assert_eq!(
        order,
        vec![1, 2, 3],
        "top-level and isolated-layer CpuEffectHook callbacks must execute in strict painter order"
    );
    // Slot 3 must see slot 2's opacity=0.5 green layer composited over [60, 40, 20, 255]!
    assert!(slot3_saw_layer[1] > 120, "slot 3 backdrop must include composited isolated layer 2: {slot3_saw_layer:?}");
}