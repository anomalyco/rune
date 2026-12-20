//! Unit tests for the fast `Kind::Rect` specialization pipelines:
//! - `RunKind::RectOpaqueFlat` / `RectOpaqueFlatLarge` (`rect_opaque.wgsl`, write-only `blend: None`)
//! - `RunKind::RectFast` / `RectFastLarge` (`rect_fast.wgsl`, blended solid & circular-rounded rects)
//! - fallback to `RunKind::Rect` / `RectLarge` (`uber.fs-k0`) for continuous corners, slant,
//!   per-side borders, and soft/rounded clips (`fade != [0; 4]`)
//! - run coalescing (`MIN_OPAQUE_RECT_RUN`) preventing pipeline-bind explosion when tiny opaque
//!   rects interleave with rounded/fast rects
//! - GPU pixel-identity parity across `Rgba8Unorm`, `Rgba8UnormSrgb`, `Bgra8Unorm`,
//!   `Bgra8UnormSrgb`, and `Rgba16Float` (including HDR fill and direct-byte `flat_fill` rounding).

use super::draw::{
    LARGE_IMAGE_MIN_AREA, MAX_IMAGE_SPAN_RUNS, MIN_OPAQUE_RECT_RUN, RunKind, RunPipeline,
    SpanRunPolicy, coalesced_pipeline_runs, emit_span_draws, is_fast_rect, is_opaque_flat_rect,
    pipeline_runs,
};
use super::{Instance, KIND_GLYPH, KIND_RECT, NO_CLIP};

fn opaque_rect(x: f32, y: f32, w: f32, h: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        radii: [0.0; 4],
        fill: [0.12, 0.24, 0.36, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

fn mask_with(slots: &[usize]) -> [bool; super::variant::PINNED_SLOTS] {
    let mut mask = [false; super::variant::PINNED_SLOTS];
    for &slot in slots {
        mask[slot] = true;
    }
    mask
}

fn mask_dx12_fast() -> [bool; super::variant::PINNED_SLOTS] {
    use super::variant::{
        PINNED_SLOT_GLYPH, PINNED_SLOT_GLYPH_ATLAS, PINNED_SLOT_RECT, PINNED_SLOT_RECT_FAST,
        PINNED_SLOT_RECT_OPAQUE, PINNED_SLOT_SHADOW, PINNED_SLOT_TRIANGLE,
    };
    mask_with(&[
        PINNED_SLOT_RECT,
        PINNED_SLOT_SHADOW,
        PINNED_SLOT_GLYPH,
        PINNED_SLOT_GLYPH_ATLAS,
        PINNED_SLOT_TRIANGLE,
        PINNED_SLOT_RECT_OPAQUE,
        PINNED_SLOT_RECT_FAST,
    ])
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
        assert!(draws.is_empty());
    } else {
        assert_eq!(draws.first().map(|(r, _)| r.start), Some(span.start));
        assert_eq!(draws.last().map(|(r, _)| r.end), Some(span.end));
        for pair in draws.windows(2) {
            assert_eq!(pair[0].0.end, pair[1].0.start);
            assert!(!pair[0].0.is_empty() && !pair[1].0.is_empty());
        }
    }
    (split, draws)
}

#[test]
fn rect_classification_distinguishes_opaque_flat_fast_and_general_uber() {
    // 1. Integer-aligned opaque flat rects (small vs large, NO_CLIP, explicit integer clip, HDR RGB).
    let small = opaque_rect(10.0, 20.0, 32.0, 32.0);
    let large = opaque_rect(0.0, 0.0, 1920.0, 1080.0);
    let clipped_int = Instance { clip: [0.0, 48.0, 1920.0, 1080.0], ..large };
    let hdr_opaque = Instance { fill: [1.5, 0.25, 2.0, 1.0], ..large };
    let boundary_large = opaque_rect(0.0, 0.0, 64.0, 64.0);
    assert_eq!(boundary_large.rect[2] * boundary_large.rect[3], LARGE_IMAGE_MIN_AREA);

    for (label, inst, expected) in [
        ("small opaque flat", small, RunKind::RectOpaqueFlat),
        ("large opaque flat", large, RunKind::RectOpaqueFlatLarge),
        ("explicit int clip", clipped_int, RunKind::RectOpaqueFlatLarge),
        ("hdr rgb opaque", hdr_opaque, RunKind::RectOpaqueFlatLarge),
        ("exact area threshold", boundary_large, RunKind::RectOpaqueFlatLarge),
    ] {
        assert!(is_opaque_flat_rect(&inst), "{label} must be opaque flat");
        assert!(is_fast_rect(&inst), "{label} must also satisfy fast rect");
        assert_eq!(RunKind::of(&inst), expected, "{label}");
    }

    // 2. Rejections from RectOpaqueFlat that qualify for RectFast / RectFastLarge.
    let fast_cases: [(&str, Instance); 20] = [
        ("translucent fill", Instance { fill: [0.2, 0.2, 0.2, 0.95], ..large }),
        ("transparent fill", Instance { fill: [0.0, 0.0, 0.0, 0.0], ..large }),
        ("alpha > 1.0 (unclamped HDR blend)", Instance { fill: [1.0, 1.0, 1.0, 1.2], ..large }),
        ("circular radius (panel bg_base)", Instance { radii: [10.0; 4], ..large }),
        ("asymmetric circular radii", Instance { radii: [0.0, 8.0, 12.0, 4.0], ..small }),
        ("uniform border", Instance { border: [0.5, 0.5, 0.5, 1.0], params: [1.0, KIND_RECT, 0.0, 1.0], ..large }),
        ("non-zero border colour with bw=0", Instance { border: [1.0, 0.0, 0.0, 1.0], ..small }),
        ("feathered soft edge", Instance { params: [0.0, KIND_RECT, 1.5, 1.0], ..large }),
        ("banded border ring", Instance {
            fill: [0.0; 4],
            border: [0.8, 0.8, 0.8, 1.0],
            params: [1.0, KIND_RECT, 0.0, 1.0],
            uv: [-1.0, -1.0, -1921.0, 20.0],
            ..large
        }),
        ("fractional rect.x", Instance { rect: [10.5, 20.0, 100.0, 100.0], ..large }),
        ("fractional rect.y", Instance { rect: [10.0, 20.25, 100.0, 100.0], ..large }),
        ("fractional rect.w", Instance { rect: [10.0, 20.0, 100.5, 100.0], ..large }),
        ("fractional rect.h", Instance { rect: [10.0, 20.0, 100.0, 100.75], ..large }),
        ("fractional clip.x0", Instance { clip: [0.5, 0.0, 200.0, 200.0], ..large }),
        ("fractional clip.y0", Instance { clip: [0.0, 0.5, 200.0, 200.0], ..large }),
        ("fractional clip.x1", Instance { clip: [0.0, 0.0, 200.5, 200.0], ..large }),
        ("fractional clip.y1", Instance { clip: [0.0, 0.0, 200.0, 200.5], ..large }),
        ("huge rect coord > 2^20", Instance { rect: [2_000_000.0, 0.0, 100.0, 100.0], ..large }),
        ("huge clip coord > 2^20", Instance { clip: [-2_000_000.0, -1e6, 1e6, 1e6], ..large }),
        ("zero width", Instance { rect: [0.0, 0.0, 0.0, 100.0], ..small }),
    ];
    for (label, inst) in fast_cases {
        assert!(!is_opaque_flat_rect(&inst), "{label} must NOT be opaque flat");
        assert!(is_fast_rect(&inst), "{label} MUST still qualify for rect_fast");
        let area = inst.rect[2] * inst.rect[3];
        let expected = if inst.rect[2] > 0.0 && inst.rect[3] > 0.0 && area >= LARGE_IMAGE_MIN_AREA {
            RunKind::RectFastLarge
        } else {
            RunKind::RectFast
        };
        assert_eq!(RunKind::of(&inst), expected, "{label}");
    }

    // 3. Rejections from RectFast that must fall back to general uber Rect / RectLarge.
    let mut round_clip_fade = [0u32; 4];
    round_clip_fade[3] = super::pack_clip_radii([0.0, 0.0, 200.0, 200.0], [12.0; 4]);
    let soft_fade = super::pack_fade([16.0, 0.0, 0.0, 0.0], [0.0, 0.0, 200.0, 200.0], [0.0, 0.0, 200.0, 200.0]);
    let general_cases: [(&str, Instance); 13] = [
        ("continuous corner tl", Instance { radii: [-8.0, 0.0, 0.0, 0.0], ..large }),
        ("continuous corner br", Instance { radii: [0.0, 0.0, -6.0, 0.0], ..small }),
        ("slanted rect", Instance { uv: [0.25, 0.0, 0.0, -1.0], ..large }),
        ("per-side border top", Instance { params: [2.0, KIND_RECT, 0.0, 1.0], uv: [2.0, 0.0, 0.0, 0.0], ..large }),
        ("per-side border right", Instance { params: [2.0, KIND_RECT, 0.0, 1.0], uv: [0.0, 2.0, 0.0, 0.0], ..large }),
        ("per-side border bottom", Instance { params: [2.0, KIND_RECT, 0.0, 1.0], uv: [0.0, 0.0, 2.0, 0.0], ..large }),
        ("per-side border left", Instance { params: [2.0, KIND_RECT, 0.0, 1.0], uv: [0.0, 0.0, 0.0, 2.0], ..large }),
        ("soft clip fade", Instance { clip: [0.0, 0.0, 200.0, 200.0], fade: soft_fade, ..large }),
        ("rounded clip mask", Instance { clip: [0.0, 0.0, 200.0, 200.0], fade: round_clip_fade, ..large }),
        ("NaN radius", Instance { radii: [f32::NAN, 0.0, 0.0, 0.0], ..small }),
        ("Inf clip", Instance { clip: [f32::NEG_INFINITY, 0.0, 100.0, 100.0], ..small }),
        ("negative border width", Instance { params: [-1.0, KIND_RECT, 0.0, 1.0], ..small }),
        ("non-rect kind", Instance { params: [0.0, KIND_GLYPH, 0.0, 1.0], ..small }),
    ];
    for (label, inst) in general_cases {
        assert!(!is_opaque_flat_rect(&inst), "{label} must NOT be opaque flat");
        assert!(!is_fast_rect(&inst), "{label} must NOT be rect_fast");
        if inst.kind() == Some(crate::render::Kind::Rect) {
            let area = inst.rect[2] * inst.rect[3];
            let expected = if inst.rect[2] > 0.0 && inst.rect[3] > 0.0 && area >= LARGE_IMAGE_MIN_AREA {
                RunKind::RectLarge
            } else {
                RunKind::Rect
            };
            assert_eq!(RunKind::of(&inst), expected, "{label}");
        }
    }
}

#[test]
fn rect_fast_pipeline_fallback_cascade_respects_available_slots() {
    use super::variant::{PINNED_SLOT_RECT, PINNED_SLOT_RECT_FAST, PINNED_SLOT_RECT_OPAQUE};

    let all_three = mask_with(&[PINNED_SLOT_RECT, PINNED_SLOT_RECT_FAST, PINNED_SLOT_RECT_OPAQUE]);
    let fast_and_uber = mask_with(&[PINNED_SLOT_RECT, PINNED_SLOT_RECT_FAST]);
    let opaque_and_uber = mask_with(&[PINNED_SLOT_RECT, PINNED_SLOT_RECT_OPAQUE]);
    let uber_only = mask_with(&[PINNED_SLOT_RECT]);
    let none = mask_with(&[]);

    for lcd in [false, true] {
        for (mask, exp_opaque, exp_fast, exp_general) in [
            (all_three, RunPipeline::PinnedRectOpaque, RunPipeline::PinnedRectFast, RunPipeline::PinnedRect),
            (fast_and_uber, RunPipeline::PinnedRectFast, RunPipeline::PinnedRectFast, RunPipeline::PinnedRect),
            (opaque_and_uber, RunPipeline::PinnedRectOpaque, RunPipeline::PinnedRect, RunPipeline::PinnedRect),
            (uber_only, RunPipeline::PinnedRect, RunPipeline::PinnedRect, RunPipeline::PinnedRect),
            (none, RunPipeline::General, RunPipeline::General, RunPipeline::General),
        ] {
            for k in [RunKind::RectOpaqueFlat, RunKind::RectOpaqueFlatLarge] {
                assert_eq!(k.pipeline(mask, lcd), exp_opaque, "kind={k:?} lcd={lcd}");
            }
            for k in [RunKind::RectFast, RunKind::RectFastLarge] {
                assert_eq!(k.pipeline(mask, lcd), exp_fast, "kind={k:?} lcd={lcd}");
            }
            for k in [RunKind::Rect, RunKind::RectLarge] {
                assert_eq!(k.pipeline(mask, lcd), exp_general, "kind={k:?} lcd={lcd}");
            }
        }
    }
}

#[test]
fn tiny_interleaved_opaque_rects_coalesce_without_splitting_fast_rect_runs() {
    let mask = mask_dx12_fast();

    // 1. 40 rounded cards interleaved with 40 1-px opaque dividers: MUST merge into 1 single
    //    `PinnedRectFast` draw instead of 80 alternating pipeline binds.
    let mut interleaved = Vec::new();
    for _ in 0..40 {
        interleaved.push(RunKind::RectFastLarge);
        interleaved.push(RunKind::RectOpaqueFlat);
    }
    let len = interleaved.len() as u32;
    assert_eq!(pipeline_runs(&interleaved, 0..len, mask, false).count(), 80);
    let coalesced: Vec<_> = coalesced_pipeline_runs(&interleaved, 0..len, mask, false).collect();
    assert_eq!(coalesced, vec![(0..len, RunPipeline::PinnedRectFast)]);
    assert_eq!(
        collect_draws(&interleaved, 0..len, Some(mask), false, false),
        (true, vec![(0..len, RunPipeline::PinnedRectFast)]),
    );

    // 2. Force-split (`RUNE_PINNED=all`) bypasses coalescing so every tiny opaque rect can be
    //    exercised directly on `PinnedRectOpaque`.
    let (forced, forced_draws) = collect_draws(&interleaved, 0..len, Some(mask), false, true);
    assert!(forced);
    assert_eq!(forced_draws.len(), 80);
    assert!(forced_draws.iter().skip(1).step_by(2).all(|(_, p)| *p == RunPipeline::PinnedRectOpaque));

    // 3. Large opaque rect (`bg_deep`, sidebar) surrounded by rounded cards MUST stay `PinnedRectOpaque`.
    let mixed_large = [
        RunKind::RectFastLarge,
        RunKind::RectOpaqueFlatLarge,
        RunKind::RectFastLarge,
    ];
    assert_eq!(
        collect_draws(&mixed_large, 0..3, Some(mask), false, false),
        (true, vec![
            (0..1, RunPipeline::PinnedRectFast),
            (1..2, RunPipeline::PinnedRectOpaque),
            (2..3, RunPipeline::PinnedRectFast),
        ]),
    );

    // 4. Contiguous run of small opaque rects (e.g. terminal cells): `< MIN_OPAQUE_RECT_RUN`
    //    coalesces into `PinnedRectFast`; `>= MIN_OPAQUE_RECT_RUN` stays `PinnedRectOpaque`.
    let mut below = vec![RunKind::RectFast];
    below.extend(std::iter::repeat_n(RunKind::RectOpaqueFlat, MIN_OPAQUE_RECT_RUN - 1));
    below.push(RunKind::RectFast);
    let below_len = below.len() as u32;
    assert_eq!(
        collect_draws(&below, 0..below_len, Some(mask), false, false),
        (true, vec![(0..below_len, RunPipeline::PinnedRectFast)]),
    );

    let mut at_thresh = vec![RunKind::RectFast];
    at_thresh.extend(std::iter::repeat_n(RunKind::RectOpaqueFlat, MIN_OPAQUE_RECT_RUN));
    at_thresh.push(RunKind::RectFast);
    let at_len = at_thresh.len() as u32;
    let mid_end = 1 + MIN_OPAQUE_RECT_RUN as u32;
    assert_eq!(
        collect_draws(&at_thresh, 0..at_len, Some(mask), false, false),
        (true, vec![
            (0..1, RunPipeline::PinnedRectFast),
            (1..mid_end, RunPipeline::PinnedRectOpaque),
            (mid_end..at_len, RunPipeline::PinnedRectFast),
        ]),
    );

    // 5. Small opaque rects adjacent to a `RectOpaqueFlatLarge` share the single `PinnedRectOpaque` run.
    let adjacent_large = [
        RunKind::RectFast,
        RunKind::RectOpaqueFlat,
        RunKind::RectOpaqueFlatLarge,
        RunKind::RectOpaqueFlat,
        RunKind::RectFast,
    ];
    assert_eq!(
        collect_draws(&adjacent_large, 0..5, Some(mask), false, false),
        (true, vec![
            (0..1, RunPipeline::PinnedRectFast),
            (1..4, RunPipeline::PinnedRectOpaque),
            (4..5, RunPipeline::PinnedRectFast),
        ]),
    );

    // 6. Dense hybrid span (> MAX_IMAGE_SPAN_RUNS) keeps large opaque & fast panels promoted.
    let mut dense = vec![RunKind::RectOpaqueFlatLarge, RunKind::RectFastLarge];
    for _ in 0..150 {
        dense.push(RunKind::RectFast);
        dense.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 3));
    }
    let dlen = dense.len() as u32;
    assert!(coalesced_pipeline_runs(&dense, 0..dlen, mask, false).count() > MAX_IMAGE_SPAN_RUNS);
    let (hsplit, hdraws) = collect_draws(&dense, 0..dlen, Some(mask), false, false);
    assert!(hsplit && hdraws.len() <= MAX_IMAGE_SPAN_RUNS);
    assert_eq!(hdraws[0], (0..1, RunPipeline::PinnedRectOpaque));
    assert_eq!(hdraws[1], (1..3, RunPipeline::PinnedRectFast));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn prepare_rebatches_on_rect_opaque_fast_and_general_transitions() {
    let Some(gpu) = super::Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = super::Renderer::new(device, super::OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let size = (256, 256);

    let mut instances = vec![opaque_rect(0.0, 0.0, 128.0, 128.0)];
    renderer.next_instances(1, None, &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.kinds, vec![RunKind::RectOpaqueFlatLarge]);
    let mut runs = renderer.uploads.batch_runs;

    // Fractional shift: RectOpaqueFlatLarge -> RectFastLarge MUST rebatch.
    instances[0].rect[0] = 0.5;
    renderer.next_instances(2, None, &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    runs += 1;
    assert_eq!(renderer.uploads.batch_runs, runs);
    assert_eq!(renderer.kinds, vec![RunKind::RectFastLarge]);

    // Continuous corner: RectFastLarge -> RectLarge MUST rebatch.
    instances[0].radii = [-10.0; 4];
    renderer.next_instances(3, None, &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    runs += 1;
    assert_eq!(renderer.uploads.batch_runs, runs);
    assert_eq!(renderer.kinds, vec![RunKind::RectLarge]);

    // Back to integer opaque flat via patched slot update MUST rebatch.
    instances[0] = opaque_rect(16.0, 16.0, 128.0, 128.0);
    renderer.next_instances(3, Some(vec![0]), &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    runs += 1;
    assert_eq!(renderer.uploads.batch_runs, runs);
    assert_eq!(renderer.kinds, vec![RunKind::RectOpaqueFlatLarge]);

    // Alpha fade below 1.0 via patched slot update: RectOpaqueFlatLarge -> RectFastLarge MUST rebatch.
    instances[0].fill[3] = 0.8;
    renderer.next_instances(3, Some(vec![0]), &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    runs += 1;
    assert_eq!(renderer.uploads.batch_runs, runs);
    assert_eq!(renderer.kinds, vec![RunKind::RectFastLarge]);
}

#[cfg(not(target_arch = "wasm32"))]
fn build_rect_pinned_slots(
    device: &rune_gpu::Device,
    renderer: &super::Renderer,
    format: rune_gpu::TextureFormat,
) -> Vec<Option<rune_gpu::RenderPipeline>> {
    crate::gpu::register_wgsl_compiler();
    let compile_pipe = |wgsl: &str, label: &str, blend: Option<rune_gpu::BlendState>| {
        let shader = super::dxbc::Shaders::one(device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
            label: Some(label),
            source: rune_gpu::ShaderSource::Wgsl(wgsl.into()),
        }));
        super::Renderer::pipeline_with_blend(
            device,
            &renderer.layout,
            &shader,
            format,
            renderer.vertex_entry,
            label,
            blend,
        )
    };
    let pinned_rect = compile_pipe(
        &super::variant::pinned_classic_wgsl(super::Kind::Rect.as_u32()).expect("pinned classic rect"),
        "test pinned rect",
        Some(super::blend_state(super::Blend::SourceOver)),
    );
    let pinned_opaque = compile_pipe(
        super::variant::rect_opaque_wgsl(),
        "test pinned rect opaque",
        None,
    );
    let pinned_fast = compile_pipe(
        super::variant::rect_fast_wgsl(),
        "test pinned rect fast",
        Some(super::blend_state(super::Blend::SourceOver)),
    );
    let mut slots: Vec<Option<rune_gpu::RenderPipeline>> =
        (0..super::variant::PINNED_SLOTS).map(|_| None).collect();
    slots[super::variant::PINNED_SLOT_RECT] = Some(pinned_rect);
    slots[super::variant::PINNED_SLOT_RECT_OPAQUE] = Some(pinned_opaque);
    slots[super::variant::PINNED_SLOT_RECT_FAST] = Some(pinned_fast);
    slots
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn rect_opaque_and_rect_fast_match_uber_shader_across_formats() {
    let Some(gpu) = super::Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let (w, h) = (192u32, 160u32);

    let formats = [
        rune_gpu::TextureFormat::Rgba8Unorm,
        rune_gpu::TextureFormat::Rgba8UnormSrgb,
        rune_gpu::TextureFormat::Bgra8Unorm,
        rune_gpu::TextureFormat::Bgra8UnormSrgb,
        rune_gpu::TextureFormat::Rgba16Float,
    ];

    let mut round_clip_fade = [0u32; 4];
    round_clip_fade[3] = super::pack_clip_radii([140.0, 110.0, 184.0, 152.0], [10.0; 4]);

    for format in formats {
        let is_hdr = format == rune_gpu::TextureFormat::Rgba16Float;
        let hdr_fill = if is_hdr { [1.5, 0.35, 2.0, 1.0] } else { [0.92, 0.35, 0.18, 1.0] };
        let instances = vec![
            // 0: Full-viewport integer opaque flat background (RectOpaqueFlatLarge, blend: None).
            Instance {
                rect: [0.0, 0.0, w as f32, h as f32],
                fill: [0.08, 0.10, 0.14, 1.0],
                ..opaque_rect(0.0, 0.0, w as f32, h as f32)
            },
            // 1 & 2: Adjacent integer opaque flat panels sharing exact edge x = 96 (seam check) + explicit clip.
            Instance {
                rect: [8.0, 8.0, 88.0, 64.0],
                fill: [0.16, 0.28, 0.44, 1.0],
                clip: [12.0, 10.0, 96.0, 68.0],
                ..opaque_rect(8.0, 8.0, 88.0, 64.0)
            },
            Instance {
                rect: [96.0, 8.0, 88.0, 64.0],
                fill: hdr_fill,
                clip: [96.0, 10.0, 180.0, 68.0],
                ..opaque_rect(96.0, 8.0, 88.0, 64.0)
            },
            // 3: Circular-rounded panel with opaque uniform border (RectFastLarge, border_over shrink).
            Instance {
                rect: [12.0, 76.0, 84.0, 72.0],
                radii: [12.0, 8.0, 14.0, 6.0],
                fill: [0.18, 0.42, 0.30, 1.0],
                border: [0.85, 0.72, 0.25, 1.0],
                params: [3.0, KIND_RECT, 0.0, 1.0],
                uv: [0.0; 4],
                clip: NO_CLIP,
                fade: [0; 4],
            },
            // 4: Translucent flat rect over panel (tests `flat_fill` direct-byte rounding parity).
            Instance {
                rect: [24.0, 88.0, 60.0, 44.0],
                radii: [0.0; 4],
                fill: [0.42, 0.14, 0.28, 0.57],
                border: [0.0; 4],
                params: [0.0, KIND_RECT, 0.0, 1.0],
                uv: [0.0; 4],
                clip: NO_CLIP,
                fade: [0; 4],
            },
            // 5: Translucent circular-rounded rect with translucent border + fractional coords + feather.
            Instance {
                rect: [104.25, 76.5, 75.5, 30.25],
                radii: [9.0; 4],
                fill: [0.14, 0.28, 0.56, 0.70],
                border: [0.54, 0.12, 0.36, 0.60],
                params: [2.0, KIND_RECT, 0.75, 0.85],
                uv: [0.0; 4],
                clip: [100.5, 74.25, 182.75, 108.5],
                fade: [0; 4],
            },
            // 6: Banded border ring (uv.z < 0, RectFast).
            Instance {
                rect: [104.0, 110.0, 32.0, 42.0],
                radii: [6.0; 4],
                fill: [0.0; 4],
                border: [0.90, 0.45, 0.15, 1.0],
                params: [2.0, KIND_RECT, 0.0, 1.0],
                uv: [-1.0, -1.0, -33.0, 12.0],
                clip: NO_CLIP,
                fade: [0; 4],
            },
            // 7: General uber rect (continuous corner + rounded clip fade -> stays on PinnedRect).
            Instance {
                rect: [142.0, 112.0, 40.0, 38.0],
                radii: [-8.0; 4],
                fill: [0.65, 0.22, 0.78, 0.90],
                border: [0.0; 4],
                params: [0.0, KIND_RECT, 0.0, 1.0],
                uv: [0.0; 4],
                clip: [140.0, 110.0, 184.0, 152.0],
                fade: round_clip_fade,
            },
        ];

        let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
        let mut renderer = super::Renderer::try_create(device, format, false).expect("windfoil renderer");
        let target = super::Offscreen::with_format(device, w, h, format);
        let slots = build_rect_pinned_slots(device, &renderer, format);

        renderer.pinned_building.cancel_and_join();
        renderer.pinned = Some(Vec::new());
        renderer.prepare(device, queue, &mut text.atlas, &instances, (w, h));
        assert_eq!(
            renderer.kinds,
            vec![
                RunKind::RectOpaqueFlatLarge,
                RunKind::RectOpaqueFlatLarge,
                RunKind::RectOpaqueFlatLarge,
                RunKind::RectFastLarge,
                RunKind::RectFast,
                RunKind::RectFast,
                RunKind::RectFast,
                RunKind::Rect,
            ],
        );

        let clear = [0.03, 0.04, 0.05, 1.0];
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, clear);
        target.copy(&mut enc);
        renderer.submit(queue, enc);
        let want = target.read(device);

        renderer.pinned = Some(slots);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, clear);
        target.copy(&mut enc);
        renderer.submit(queue, enc);
        let got = target.read(device);

        assert_eq!(
            got, want,
            "{format:?}: rect fast pipelines must match uber raw readback byte-for-byte",
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn rect_opaque_disables_under_shrunk_and_caller_scaled_viewports() {
    let Some(gpu) = super::Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let (prep_w, prep_h) = (192u32, 160u32);
    let clear = [0.04, 0.06, 0.10, 1.0];

    // Odd integer coords so 0.5x downscaling places edges on half-pixel centres where
    // write-only `blend: None` would diverge from blended AA if not masked off.
    let instances = vec![
        Instance {
            rect: [0.0, 0.0, prep_w as f32, prep_h as f32],
            fill: [0.10, 0.14, 0.20, 1.0],
            ..opaque_rect(0.0, 0.0, prep_w as f32, prep_h as f32)
        },
        Instance {
            rect: [13.0, 17.0, 95.0, 81.0],
            fill: [0.85, 0.22, 0.18, 1.0],
            clip: [15.0, 19.0, 105.0, 95.0],
            ..opaque_rect(13.0, 17.0, 95.0, 81.0)
        },
        Instance {
            rect: [108.0, 17.0, 71.0, 81.0],
            fill: [0.18, 0.72, 0.34, 1.0],
            ..opaque_rect(108.0, 17.0, 71.0, 81.0)
        },
    ];

    for format in [super::OFFSCREEN_FORMAT, super::OFFSCREEN_FORMAT_LINEAR] {
        let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
        let mut renderer = super::Renderer::try_create(device, format, false).expect("windfoil renderer");
        let slots = build_rect_pinned_slots(device, &renderer, format);
        renderer.pinned_building.cancel_and_join();
        renderer.pinned = Some(Vec::new());
        renderer.prepare(device, queue, &mut text.atlas, &instances, (prep_w, prep_h));
        assert!(renderer.kinds.iter().all(|&k| k == RunKind::RectOpaqueFlatLarge));

        // 1. Target texture smaller than prepared viewport (`96x80` < `192x160`):
        //    `apply_subrect_viewport` shrinks hardware viewport and must disable `PinnedRectOpaque`.
        let shrunk = super::Offscreen::with_format(device, prep_w / 2, prep_h / 2, format);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &shrunk.view, clear);
        shrunk.copy(&mut enc);
        renderer.submit(queue, enc);
        let want_shrunk = shrunk.read(device);

        renderer.pinned = Some(slots);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &shrunk.view, clear);
        shrunk.copy(&mut enc);
        renderer.submit(queue, enc);
        let got_shrunk = shrunk.read(device);
        assert_eq!(
            got_shrunk, want_shrunk,
            "{format:?}: shrunk target viewport must mask off PinnedRectOpaque and match uber byte-for-byte",
        );

        // 2. Caller-owned `draw_range` with an offset & scaled viewport (`(7, 5, 96, 80)`):
        //    must fail closed and disable `PinnedRectOpaque`.
        let caller_target = super::Offscreen::with_format(device, 128, 100, format);
        let draw_caller = |r: &super::Renderer| {
            let mut enc = device.create_command_encoder(&Default::default());
            {
                let mut pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                    label: Some("caller-scaled-viewport"),
                    color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                        view: &caller_target.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: rune_gpu::Operations {
                            load: rune_gpu::LoadOp::Clear(rune_gpu::Color {
                                r: clear[0] as f64,
                                g: clear[1] as f64,
                                b: clear[2] as f64,
                                a: clear[3] as f64,
                            }),
                            store: rune_gpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_viewport(7.0, 5.0, 96.0, 80.0, 0.0, 1.0);
                r.draw_range(&mut pass, format, 0..instances.len() as u32);
            }
            caller_target.copy(&mut enc);
            r.submit(queue, enc);
            caller_target.read(device)
        };
        let got_caller = draw_caller(&renderer);
        renderer.pinned = Some(Vec::new());
        let want_caller = draw_caller(&renderer);
        assert_eq!(
            got_caller, want_caller,
            "{format:?}: caller-owned draw_range with scaled/offset viewport must match uber byte-for-byte",
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn rect_opaque_disables_on_fractional_and_scaled_pose_only_projections() {
    let Some(gpu) = super::Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let (w, h) = (192u32, 160u32);
    let clear = [0.05, 0.07, 0.11, 1.0];

    let prefix = [Instance {
        rect: [0.0, 0.0, w as f32, 24.0],
        fill: [0.12, 0.16, 0.24, 1.0],
        ..opaque_rect(0.0, 0.0, w as f32, 24.0)
    }];
    let retained = [
        Instance {
            rect: [12.0, 28.0, 80.0, 68.0],
            fill: [0.84, 0.28, 0.20, 1.0],
            ..opaque_rect(12.0, 28.0, 80.0, 68.0)
        },
        Instance {
            rect: [96.0, 32.0, 84.0, 64.0],
            fill: [0.22, 0.68, 0.42, 1.0],
            clip: [96.0, 32.0, 176.0, 96.0],
            ..opaque_rect(96.0, 32.0, 84.0, 64.0)
        },
    ];
    let suffix = [Instance {
        rect: [0.0, 136.0, w as f32, 24.0],
        fill: [0.16, 0.20, 0.28, 1.0],
        ..opaque_rect(0.0, 136.0, w as f32, 24.0)
    }];
    let total = (prefix.len() + retained.len() + suffix.len()) as u32;

    let make_plan = |frame_id: u64, projection: [f32; 4]| rune_present::PosePlan {
        encoded_frame_id: rune_present::FrameId(frame_id),
        layer_id: rune_present::RetainedLayerId(1),
        content_key: rune_present::LayerContentKey(1),
        prefix_end: prefix.len() as u32,
        retained_start: prefix.len() as u32,
        retained_end: (prefix.len() + retained.len()) as u32,
        total_instances: total,
        projection,
        scissor_px: [0, 24, w, h - 48],
        chrome_count: 0,
        chrome: [rune_present::PoseChromeQuad::default(); rune_present::POSE_MAX_CHROME_QUADS],
        stationary_span_count: 0,
        stationary_spans: Default::default(),
        fade_count: 0,
        fade_quads: rune_present::PosePlan::ZERO_FADE_QUADS,
        rows_scissor_top_px: 0,
    };

    for format in [super::OFFSCREEN_FORMAT, super::OFFSCREEN_FORMAT_LINEAR] {
        let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
        let mut renderer = super::Renderer::try_create(device, format, false).expect("windfoil renderer");
        let slots = build_rect_pinned_slots(device, &renderer, format);
        let target = super::Offscreen::with_format(device, w, h, format);

        let arm_plan = make_plan(1, [0.0, 0.0, 0.0, 0.0]);
        renderer.pinned_building.cancel_and_join();
        assert!(renderer.arm_pose_ui(device, queue, &mut text.atlas, &prefix, &retained, &suffix, (w, h), arm_plan));
        assert!(renderer.kinds.iter().all(|&k| k == RunKind::RectOpaqueFlatLarge));

        for (step, (label, projection)) in [
            ("fractional xy scroll", [0.35, -4.4, 0.0, 0.0]),
            ("non-zero projection.z viewport", [0.0, -4.0, 160.0, 128.0]),
            ("exact integer scroll", [0.0, -4.0, 0.0, 0.0]),
        ]
        .into_iter()
        .enumerate()
        {
            let plan = make_plan(2 + step as u64, projection);

            renderer.pinned = Some(Vec::new());
            let mut enc = device.create_command_encoder(&Default::default());
            assert!(renderer.draw_pose_only(device, queue, &mut enc, &target.view, clear, plan));
            target.copy(&mut enc);
            renderer.submit(queue, enc);
            let want = target.read(device);

            renderer.pinned = Some(slots.clone());
            let mut enc = device.create_command_encoder(&Default::default());
            assert!(renderer.draw_pose_only(device, queue, &mut enc, &target.view, clear, plan));
            target.copy(&mut enc);
            renderer.submit(queue, enc);
            let got = target.read(device);

            assert_eq!(
                got, want,
                "{format:?} ({label}): PoseOnly draw must match uber raw readback byte-for-byte",
            );
        }

        // Shrunk PoseOnly target (96x80 attachment for a 192x160 prepared pose) must clamp
        // scissor restoration to the attachment bounds and match uber raw readback byte-for-byte.
        let shrunk = super::Offscreen::with_format(device, w / 2, h / 2, format);
        let plan = make_plan(99, [0.0, -4.0, 0.0, 0.0]);
        renderer.pinned = Some(Vec::new());
        let mut enc = device.create_command_encoder(&Default::default());
        assert!(renderer.draw_pose_only(device, queue, &mut enc, &shrunk.view, clear, plan));
        shrunk.copy(&mut enc);
        renderer.submit(queue, enc);
        let want_shrunk = shrunk.read(device);

        renderer.pinned = Some(slots);
        let mut enc = device.create_command_encoder(&Default::default());
        assert!(renderer.draw_pose_only(device, queue, &mut enc, &shrunk.view, clear, plan));
        shrunk.copy(&mut enc);
        renderer.submit(queue, enc);
        let got_shrunk = shrunk.read(device);
        assert_eq!(
            got_shrunk, want_shrunk,
            "{format:?}: shrunk PoseOnly target must match uber raw readback byte-for-byte",
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_metal_start_pinned_populates_rect_fast_without_validation_errors() {
    let Some(gpu) = super::Gpu::test_headless() else { return };
    if !super::metallib::metallib_enabled() || !super::metallib::native(&gpu.device) {
        return;
    }
    let scope = gpu.device.push_error_scope(rune_gpu::ErrorFilter::Validation);
    let mut classic = super::Renderer::new_classic(&gpu.device, super::OFFSCREEN_FORMAT);
    classic.start_pinned(&gpu.device);
    classic.wait_pinned();
    let classic_pipe = classic
        .pinned
        .as_ref()
        .and_then(|p| p.get(super::variant::PINNED_SLOT_RECT_FAST))
        .and_then(Option::as_ref)
        .cloned()
        .expect("macOS Classic start_pinned must populate PINNED_SLOT_RECT_FAST from builtin_native.metallib");

    let mut classic_reuse = super::Renderer::new_classic(&gpu.device, super::OFFSCREEN_FORMAT);
    classic_reuse.start_pinned(&gpu.device);
    classic_reuse.wait_pinned();
    let reuse_pipe = classic_reuse
        .pinned
        .as_ref()
        .and_then(|p| p.get(super::variant::PINNED_SLOT_RECT_FAST))
        .and_then(Option::as_ref)
        .cloned()
        .expect("second macOS Classic renderer must receive cached PINNED_SLOT_RECT_FAST");
    assert_eq!(classic_pipe, reuse_pipe, "macOS Classic renderers must share cached PINNED_SLOT_RECT_FAST");

    let mut windfoil = super::Renderer::try_create(&gpu.device, super::OFFSCREEN_FORMAT, false)
        .expect("windfoil renderer");
    windfoil.start_pinned(&gpu.device);
    windfoil.wait_pinned();
    let windfoil_pipe = windfoil
        .pinned
        .as_ref()
        .and_then(|p| p.get(super::variant::PINNED_SLOT_RECT_FAST))
        .and_then(Option::as_ref)
        .cloned()
        .expect("macOS Windfoil start_pinned must populate PINNED_SLOT_RECT_FAST from builtin_native.metallib");
    if matches!(windfoil.uber, super::variant::Uber::Windfoil { .. }) {
        assert_ne!(
            classic_pipe, windfoil_pipe,
            "Classic and Windfoil pinned entries must not collide in DevicePipelineCache",
        );
    }
    assert!(
        rune_core::task::block_on(scope.pop()).is_none(),
        "macOS PINNED_SLOT_RECT_FAST creation must emit zero Metal validation errors",
    );
}
