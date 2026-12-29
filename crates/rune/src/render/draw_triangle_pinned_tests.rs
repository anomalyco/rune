use bytemuck::Zeroable as _;

use super::draw::{
    MAX_RUNS, MIN_TRIANGLE_PINNED_RUN, RunKind, RunPipeline, SpanRunPolicy,
    coalesced_pipeline_runs, emit_span_draws, pipeline_runs,
};
use super::{Instance, KIND_SEGMENT, KIND_TRIANGLE, NO_CLIP};

const MASK_NONE: [bool; super::variant::PINNED_SLOTS] = [false; super::variant::PINNED_SLOTS];
const MASK_DX12: [bool; super::variant::PINNED_SLOTS] = [true, true, true, false, false, false, false, false, false, false, false, false];
const MASK_DX12_TRI: [bool; super::variant::PINNED_SLOTS] = [true, true, true, false, false, false, false, true, false, false, false, false];
const MASK_VULKAN: [bool; super::variant::PINNED_SLOTS] = [true, true, true, true, true, true, true, false, false, false, false, true];

fn inst(kind: f32) -> Instance {
    Instance {
        rect: [0.0, 0.0, 16.0, 16.0],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [0.0, kind, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn collect_draws(
    kinds: &[RunKind],
    span: std::ops::Range<u32>,
    pinned: Option<[bool; super::variant::PINNED_SLOTS]>,
    lcd_pass: bool,
    force_split: bool,
) -> (bool, Vec<(std::ops::Range<u32>, RunPipeline)>) {
    let mut draws = Vec::new();
    let split = emit_span_draws(kinds, span.clone(), pinned, lcd_pass, force_split, SpanRunPolicy::Standard, |run, slot| {
        draws.push((run, slot));
    });
    if span.is_empty() {
        assert!(draws.is_empty(), "empty span {span:?} must emit no draws");
    } else {
        assert_eq!(draws.first().map(|(r, _)| r.start), Some(span.start));
        assert_eq!(draws.last().map(|(r, _)| r.end), Some(span.end));
        for pair in draws.windows(2) {
            assert_eq!(pair[0].0.end, pair[1].0.start, "draw batches must stay contiguous and ordered");
            assert!(!pair[0].0.is_empty() && !pair[1].0.is_empty());
        }
    }
    (split, draws)
}

#[test]
fn pinned_triangle_routing_fallback_and_mixed_run_order() {
    assert_eq!(
        (RunKind::of(&inst(KIND_TRIANGLE)), RunKind::of(&inst(KIND_SEGMENT)), RunKind::of(&inst(6.1))),
        (RunKind::Triangle, RunKind::Other, RunKind::Unknown),
    );

    // Slot 7 (`PINNED_SLOT_TRIANGLE`) routes `Triangle` to `PinnedTriangle`; slot 6 (`Layer`) alone does not.
    let (mut tri_only, mut layer_only) = (MASK_NONE, MASK_NONE);
    tri_only[super::variant::PINNED_SLOT_TRIANGLE] = true;
    layer_only[super::variant::PINNED_SLOT_LAYER] = true;
    for lcd in [false, true] {
        assert_eq!(RunKind::Triangle.pipeline(MASK_DX12_TRI, lcd), RunPipeline::PinnedTriangle);
    }
    for off in [MASK_DX12, MASK_VULKAN, layer_only] {
        assert_eq!(RunKind::Triangle.pipeline(off, false), RunPipeline::General);
    }
    let tri_other = [RunKind::Triangle, RunKind::Triangle, RunKind::Other, RunKind::Triangle];
    let tri_lcd = [RunKind::Triangle, RunKind::LcdGlyph, RunKind::Other, RunKind::Triangle];
    assert_eq!(collect_draws(&tri_other, 0..4, Some(MASK_DX12), false, false), (true, vec![(0..4, RunPipeline::General)]));
    // Cold start (no draw-pinned pipelines ready): glyph-free spans stay on single-source `General`
    // even in an LCD pass, while spans containing `LcdGlyph` still emit `Lcd`.
    for cold in [None, Some(MASK_NONE), Some(layer_only)] {
        for lcd in [false, true] {
            assert_eq!(collect_draws(&tri_other, 0..4, cold, lcd, false), (false, vec![(0..4, RunPipeline::General)]));
        }
        assert_eq!(collect_draws(&tri_lcd, 0..4, cold, false, false), (false, vec![(0..4, RunPipeline::General)]));
        assert_eq!(collect_draws(&tri_lcd, 0..4, cold, true, false), (false, vec![(0..4, RunPipeline::Lcd)]));
    }

    // Threshold: runs shorter than `MIN_TRIANGLE_PINNED_RUN` stay `General`, while `>= MIN_TRIANGLE_PINNED_RUN`
    // dispatch `PinnedTriangle` on both plain and LCD passes.
    let short_n = MIN_TRIANGLE_PINNED_RUN - 1;
    let short_tris = vec![RunKind::Triangle; short_n];
    let long_tris = vec![RunKind::Triangle; MIN_TRIANGLE_PINNED_RUN];
    for lcd in [false, true] {
        assert_eq!(
            collect_draws(&short_tris, 0..short_n as u32, Some(tri_only), lcd, false),
            (true, vec![(0..short_n as u32, RunPipeline::General)]),
        );
        assert_eq!(
            collect_draws(&long_tris, 0..MIN_TRIANGLE_PINNED_RUN as u32, Some(tri_only), lcd, false),
            (true, vec![(0..MIN_TRIANGLE_PINNED_RUN as u32, RunPipeline::PinnedTriangle)]),
        );
    }

    // Interleaved atlas, outline, RGB LCD glyphs and unknown kinds stay in exact painter order.
    let mixed: Vec<RunKind> = [
        (RunKind::Rect, 10), (RunKind::Triangle, MIN_TRIANGLE_PINNED_RUN), (RunKind::AtlasGlyph, 10),
        (RunKind::LcdGlyph, 10), (RunKind::OutlineGlyph, 10), (RunKind::Triangle, MIN_TRIANGLE_PINNED_RUN),
        (RunKind::Unknown, 10),
    ]
    .into_iter()
    .flat_map(|(k, n)| std::iter::repeat_n(k, n))
    .collect();
    let len = mixed.len() as u32;
    let t = MIN_TRIANGLE_PINNED_RUN as u32;
    assert_eq!(
        collect_draws(&mixed, 0..len, Some(MASK_DX12_TRI), true, false),
        (true, vec![
            (0..10, RunPipeline::PinnedRect),
            (10..10 + t, RunPipeline::PinnedTriangle),
            (10 + t..20 + t, RunPipeline::PinnedGlyph),
            (20 + t..30 + t, RunPipeline::Lcd),
            (30 + t..40 + t, RunPipeline::PinnedGlyph),
            (40 + t..40 + 2 * t, RunPipeline::PinnedTriangle),
            (40 + 2 * t..50 + 2 * t, RunPipeline::Lcd),
        ]),
    );
    assert_eq!(
        collect_draws(&mixed, 0..len, Some(MASK_DX12_TRI), false, false),
        (true, vec![
            (0..10, RunPipeline::PinnedRect),
            (10..10 + t, RunPipeline::PinnedTriangle),
            (10 + t..40 + t, RunPipeline::PinnedGlyph),
            (40 + t..40 + 2 * t, RunPipeline::PinnedTriangle),
            (40 + 2 * t..50 + 2 * t, RunPipeline::General),
        ]),
    );

    // Chip spans and > MAX_RUNS long triangle/rect runs never trigger 256-run Vulkan splits on DX12.
    let chips: Vec<RunKind> = (0..40)
        .flat_map(|_| [RunKind::Rect, RunKind::AtlasGlyph, RunKind::AtlasGlyph, RunKind::AtlasGlyph])
        .collect();
    assert!(!collect_draws(&chips, 0..chips.len() as u32, Some(MASK_DX12_TRI), false, false).0);
    let over_cap: Vec<RunKind> = (0..=MAX_RUNS)
        .flat_map(|r| std::iter::repeat_n(if r % 2 == 0 { RunKind::Triangle } else { RunKind::Rect }, MIN_TRIANGLE_PINNED_RUN))
        .collect();
    let over_len = over_cap.len() as u32;
    assert_eq!(
        collect_draws(&over_cap, 0..over_len, Some(MASK_DX12_TRI), false, false),
        (false, vec![(0..over_len, RunPipeline::General)]),
    );
    assert_eq!(
        collect_draws(&over_cap, 0..over_len, Some(MASK_DX12_TRI), true, false),
        (false, vec![(0..over_len, RunPipeline::General)]),
    );
}

#[test]
fn short_triangle_islands_coalesce_into_single_general_draw() {
    // Counterexample 1: `[15 segments, 1 triangle] x 32` (512 instances) has 64 raw runs whose
    // span average equals `MIN_RUN` (8), but short triangle islands must coalesce back into
    // `General` so the batch stays 1 General draw instead of 64 alternating draws.
    let mut instances = Vec::with_capacity(32 * 16);
    for _ in 0..32 {
        instances.extend(std::iter::repeat_n(inst(KIND_SEGMENT), 15));
        instances.push(inst(KIND_TRIANGLE));
    }
    let kinds: Vec<RunKind> = instances.iter().map(RunKind::of).collect();
    let len = kinds.len() as u32;

    assert_eq!(pipeline_runs(&kinds, 0..len, MASK_DX12_TRI, false).count(), 64);
    assert_eq!(
        coalesced_pipeline_runs(&kinds, 0..len, MASK_DX12_TRI, false).collect::<Vec<_>>(),
        vec![(0..len, RunPipeline::General)],
    );
    for lcd in [false, true] {
        assert_eq!(
            collect_draws(&kinds, 0..len, Some(MASK_DX12_TRI), lcd, false),
            (true, vec![(0..len, RunPipeline::General)]),
            "lcd={lcd}: short triangle islands must stay 1 General draw",
        );
    }

    // Flanking short triangle islands (`< MIN_TRIANGLE_PINNED_RUN`) merge into adjacent `Other`
    // runs while an interior long triangle run (`>= MIN_TRIANGLE_PINNED_RUN`) keeps `PinnedTriangle`.
    let short_n = MIN_TRIANGLE_PINNED_RUN - 1;
    let mut surrounded_short = Vec::new();
    surrounded_short.extend(std::iter::repeat_n(RunKind::Other, 15));
    surrounded_short.extend(std::iter::repeat_n(RunKind::Triangle, short_n));
    surrounded_short.extend(std::iter::repeat_n(RunKind::Other, 15));
    let ss_len = surrounded_short.len() as u32;
    assert_eq!(
        collect_draws(&surrounded_short, 0..ss_len, Some(MASK_DX12_TRI), false, false),
        (true, vec![(0..ss_len, RunPipeline::General)]),
    );

    let mut mixed_islands = Vec::new();
    mixed_islands.extend(std::iter::repeat_n(RunKind::Triangle, short_n));
    mixed_islands.push(RunKind::Other);
    let long_start = mixed_islands.len() as u32;
    mixed_islands.extend(std::iter::repeat_n(RunKind::Triangle, MIN_TRIANGLE_PINNED_RUN));
    let long_end = mixed_islands.len() as u32;
    mixed_islands.push(RunKind::Other);
    mixed_islands.extend(std::iter::repeat_n(RunKind::Triangle, short_n));
    let mi_len = mixed_islands.len() as u32;
    assert_eq!(
        collect_draws(&mixed_islands, 0..mi_len, Some(MASK_DX12_TRI), false, false),
        (true, vec![
            (0..long_start, RunPipeline::General),
            (long_start..long_end, RunPipeline::PinnedTriangle),
            (long_end..mi_len, RunPipeline::General),
        ]),
    );
}

#[test]
fn short_alternating_segment_triangle_in_lcd_window_stays_general() {
    // Counterexample 2: short alternating segment/triangle spans in an LCD window with zero LCD
    // glyphs must stay 1 single-source `General` draw and never fall back to dual-source `Lcd`.
    let alt_1x1: Vec<RunKind> = (0..16)
        .map(|i| if i % 2 == 0 { RunKind::Other } else { RunKind::Triangle })
        .collect();
    assert_eq!(
        collect_draws(&alt_1x1, 0..16, Some(MASK_DX12_TRI), true, false),
        (true, vec![(0..16, RunPipeline::General)]),
    );

    let mut alt_2x3 = Vec::new();
    for _ in 0..6 {
        alt_2x3.extend([RunKind::Other, RunKind::Other, RunKind::Triangle, RunKind::Triangle, RunKind::Triangle]);
    }
    let alt_len = alt_2x3.len() as u32;
    assert_eq!(
        collect_draws(&alt_2x3, 0..alt_len, Some(MASK_DX12_TRI), true, false),
        (true, vec![(0..alt_len, RunPipeline::General)]),
    );

    // Even when a long triangle run is bracketed so `runs * MIN_RUN > len` (unsplit fallback),
    // a span with zero `LcdGlyph`/`Unknown` instances still falls back to `General`, never `Lcd`.
    let mut bracketed = Vec::with_capacity(MIN_TRIANGLE_PINNED_RUN + 2);
    bracketed.push(RunKind::Other);
    bracketed.extend(std::iter::repeat_n(RunKind::Triangle, MIN_TRIANGLE_PINNED_RUN));
    bracketed.push(RunKind::Other);
    let b_len = bracketed.len() as u32;
    assert_eq!(
        collect_draws(&bracketed, 0..b_len, Some(MASK_DX12_TRI), true, false),
        (false, vec![(0..b_len, RunPipeline::General)]),
    );

    let tiny_tri_rect: Vec<RunKind> = (0..32)
        .map(|i| if i % 2 == 0 { RunKind::Triangle } else { RunKind::Rect })
        .collect();
    assert_eq!(
        collect_draws(&tiny_tri_rect, 0..32, Some(MASK_DX12_TRI), true, false),
        (false, vec![(0..32, RunPipeline::General)]),
    );

    // Presence of an actual `LcdGlyph` in an unsplit span still conservatively uses `Lcd`.
    let mut with_lcd = Vec::with_capacity(MIN_TRIANGLE_PINNED_RUN + 2);
    with_lcd.push(RunKind::Other);
    with_lcd.extend(std::iter::repeat_n(RunKind::Triangle, MIN_TRIANGLE_PINNED_RUN));
    with_lcd.push(RunKind::LcdGlyph);
    let wl_len = with_lcd.len() as u32;
    assert_eq!(
        collect_draws(&with_lcd, 0..wl_len, Some(MASK_DX12_TRI), true, false),
        (false, vec![(0..wl_len, RunPipeline::Lcd)]),
    );
}

#[cfg(not(target_arch = "wasm32"))]
fn tri_inst(
    a: [f32; 2],
    b: [f32; 2],
    c: [f32; 2],
    aa_mask: u32,
    fill: [f32; 4],
    clip: [f32; 4],
    fade: [u32; 4],
) -> Instance {
    let min_x = a[0].min(b[0]).min(c[0]) - 2.0;
    let min_y = a[1].min(b[1]).min(c[1]) - 2.0;
    let max_x = a[0].max(b[0]).max(c[0]) + 2.0;
    let max_y = a[1].max(b[1]).max(c[1]) + 2.0;
    Instance {
        rect: [min_x, min_y, max_x - min_x, max_y - min_y],
        radii: [a[0], a[1], b[0], b[1]],
        fill,
        border: [0.0; 4],
        params: [aa_mask as f32, KIND_TRIANGLE, 0.0, 1.0],
        uv: [c[0], c[1], 0.0, 0.0],
        clip,
        fade,
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn pinned_triangle_pipeline_matches_uber_shader_pixels() {
    let Some(gpu) = super::Gpu::test_headless() else { return };
    crate::gpu::register_wgsl_compiler();
    let (device, queue) = (&gpu.device, &gpu.queue);
    let (w, h) = (160u32, 128u32);

    let round_clip = [88.0, 8.0, 152.0, 72.0];
    let mut round_clip_fade = [0u32; 4];
    round_clip_fade[3] = super::pack_clip_radii(round_clip, [14.0; 4]);
    let soft_clip = [8.0, 72.0, 84.0, 120.0];
    let soft_fade = super::pack_fade([14.0, 10.0, 0.0, 0.0], soft_clip, soft_clip);

    // Contiguous run >= `MIN_TRIANGLE_PINNED_RUN` covering fractional AA edges, hard shared
    // interior diagonals, translucent overlaps, rectangular/rounded clips, and soft fade.
    let mut instances = vec![
        // 1. Fractional-coordinate triangle with all 3 edges antialiased (`aa = 7`).
        tri_inst([10.3, 12.7], [68.6, 18.2], [32.4, 62.8], 7, [0.92, 0.34, 0.22, 1.0], NO_CLIP, [0; 4]),
        // 2-3. Adjacent triangles sharing a hard diagonal (`a->c` / `b->a`) to exercise `owns()`.
        tri_inst([16.0, 20.0], [74.0, 22.0], [70.0, 66.0], 3, [0.14 * 0.55, 0.78 * 0.55, 0.42 * 0.55, 0.55], NO_CLIP, [0; 4]),
        tri_inst([16.0, 20.0], [70.0, 66.0], [18.0, 64.0], 6, [0.14 * 0.55, 0.78 * 0.55, 0.42 * 0.55, 0.55], NO_CLIP, [0; 4]),
        // 4. Translucent overlapping triangle over the pair above.
        tri_inst([24.5, 10.25], [82.75, 58.5], [14.25, 54.75], 7, [0.18 * 0.45, 0.46 * 0.45, 0.96 * 0.45, 0.45], NO_CLIP, [0; 4]),
        // 5. Rounded-clip translucent triangle.
        tri_inst([84.2, 12.4], [154.6, 20.8], [116.5, 74.3], 7, [0.95 * 0.72, 0.72 * 0.72, 0.16 * 0.72, 0.72], round_clip, round_clip_fade),
        // 6. Soft-fade + rectangular-clip triangle.
        tri_inst([6.5, 70.2], [86.8, 76.6], [42.1, 122.4], 7, [0.85 * 0.80, 0.28 * 0.80, 0.74 * 0.80, 0.80], soft_clip, soft_fade),
    ];
    // Add 12 fan triangles (18 total >= `MIN_TRIANGLE_PINNED_RUN`) with alternating AA masks and translucency.
    for i in 0..12u32 {
        let x0 = 90.0 + i as f32 * 5.25;
        let x1 = x0 + 11.5;
        let y_top = 74.2 + (i % 3) as f32 * 3.3;
        let alpha = 0.35 + (i % 4) as f32 * 0.18;
        let r = (0.2 + 0.06 * i as f32).min(1.0);
        let g = (0.85 - 0.05 * i as f32).max(0.1);
        let b = 0.55;
        let aa = if i % 2 == 0 { 7 } else { 5 };
        instances.push(tri_inst(
            [x0, 120.4],
            [x1, 118.8],
            [0.5 * (x0 + x1) + 0.35, y_top],
            aa,
            [r * alpha, g * alpha, b * alpha, alpha],
            [88.0, 72.0, 156.0, 124.0],
            [0; 4],
        ));
    }
    assert!(instances.len() >= MIN_TRIANGLE_PINNED_RUN);

    let mut tri_only = MASK_NONE;
    tri_only[super::variant::PINNED_SLOT_TRIANGLE] = true;

    for format in [
        super::OFFSCREEN_FORMAT,
        super::OFFSCREEN_FORMAT_LINEAR,
        rune_gpu::TextureFormat::Rgba16Float,
    ] {
        let mut atlas = crate::text::Atlas::new();
        let mut renderer = super::Renderer::try_create(device, format, false).expect("windfoil renderer");
        let target = super::Offscreen::with_format(device, w, h, format);

        let compile_wgsl = || {
            let wgsl = super::variant::pinned_wgsl(super::Kind::Triangle.as_u32())
                .expect("pinned triangle wgsl");
            let shader = super::dxbc::Shaders::one(device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
                label: Some("test pinned triangle"),
                source: rune_gpu::ShaderSource::Wgsl(wgsl.into()),
            }));
            super::Renderer::pipeline_with(
                device,
                &renderer.layout,
                &shader,
                format,
                renderer.vertex_entry,
                "test pinned triangle",
                super::blend_state(super::Blend::SourceOver),
            )
        };
        #[cfg(target_os = "windows")]
        let pinned_tri = super::dxbc::uber_pinned_slot(
            device,
            super::variant::PINNED_SLOT_TRIANGLE,
            |shader| {
                super::Renderer::pipeline(
                    device,
                    &renderer.layout,
                    shader,
                    format,
                    renderer.vertex_entry,
                    super::Blend::SourceOver,
                )
            },
        )
        .map(|(_, p)| p)
        .unwrap_or_else(compile_wgsl);
        #[cfg(not(target_os = "windows"))]
        let pinned_tri = compile_wgsl();

        // Reference draw: monolithic uber pipeline only (`pinned = empty`).
        renderer.pinned_building.cancel_and_join();
        renderer.pinned = Some(Vec::new());
        renderer.prepare(device, queue, &mut atlas, &instances, (w, h));
        let len = renderer.kinds.len() as u32;
        assert!(renderer.kinds.iter().all(|&k| k == RunKind::Triangle));
        assert_eq!(
            collect_draws(&renderer.kinds, 0..len, Some(tri_only), false, false),
            (true, vec![(0..len, RunPipeline::PinnedTriangle)]),
        );

        let clear = [0.12, 0.16, 0.22, 1.0];
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, clear);
        target.copy(&mut enc);
        renderer.submit(queue, enc);
        let reference = target.read(device);

        // Specialized draw: slot 7 (`PINNED_SLOT_TRIANGLE`) active.
        let mut slots: Vec<Option<rune_gpu::RenderPipeline>> = (0..super::variant::PINNED_SLOTS).map(|_| None).collect();
        slots[super::variant::PINNED_SLOT_TRIANGLE] = Some(pinned_tri);
        renderer.pinned = Some(slots);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, clear);
        target.copy(&mut enc);
        renderer.submit(queue, enc);
        let specialized = target.read(device);

        assert_eq!(reference.len(), specialized.len());
        if format == rune_gpu::TextureFormat::Rgba16Float {
            assert_eq!(reference.len(), (w * h * 8) as usize);
            assert!(
                reference
                    .chunks_exact(8)
                    .any(|px| super::f16_bits_to_f32(u16::from_le_bytes([px[0], px[1]])) > 0.7),
                "{format:?}: expected rendered triangles to be visibly non-blank",
            );
            // Constant-folded pinned shaders and the monolithic uber shader can differ in compiler
            // FMA contraction/instruction scheduling across backends, so allow up to 2 f16 ULPs
            // near 1.0 (2/1024).
            let mut max_diff = 0.0f32;
            for (a, b) in reference.chunks_exact(2).zip(specialized.chunks_exact(2)) {
                let fa = super::f16_bits_to_f32(u16::from_le_bytes([a[0], a[1]]));
                let fb = super::f16_bits_to_f32(u16::from_le_bytes([b[0], b[1]]));
                assert!(fa.is_finite() && fb.is_finite(), "{format:?}: non-finite pixel ({fa}, {fb})");
                max_diff = max_diff.max((fa - fb).abs());
            }
            assert!(
                max_diff <= 2.0 / 1024.0,
                "{format:?}: pinned triangle pipeline drifted from uber shader by {max_diff} (expected <= 2/1024)",
            );
        } else {
            assert_eq!(reference.len(), (w * h * 4) as usize);
            assert!(
                reference.chunks_exact(4).any(|px| px[0] > 180),
                "{format:?}: expected rendered triangles to be visibly non-blank",
            );
            // Constant-folded pinned shaders and the monolithic uber shader can differ in compiler
            // FMA contraction/instruction scheduling across backends, which may cross an 8-bit
            // quantization boundary by 1 LSB on fractional AA edges.
            let mut max_diff = 0u8;
            for (&a, &b) in reference.iter().zip(&specialized) {
                max_diff = max_diff.max(a.abs_diff(b));
            }
            assert!(
                max_diff <= 1,
                "{format:?}: pinned triangle pipeline drifted from uber shader by {max_diff} LSB (expected <= 1)",
            );
        }
    }
}
