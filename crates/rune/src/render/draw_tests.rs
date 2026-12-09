use bytemuck::Zeroable as _;

use super::draw::{
    MAX_RUNS, MIN_RUN, RunKind, RunPipeline, can_use_pinned, emit_span_draws, pipeline_runs,
};
use super::{
    Instance, KIND_BACKDROP_BLUR, KIND_DASHED, KIND_EFFECT, KIND_GLYPH, KIND_GRADIENT, KIND_IMAGE,
    KIND_INSET, KIND_LAYER, KIND_LAYER_END, KIND_RADIAL, KIND_RECT, KIND_SEGMENT, KIND_SHADOW,
    KIND_TRIANGLE, NO_CLIP, shader_consts,
};

fn inst(kind: f32) -> Instance {
    Instance {
        rect: [0.0, 0.0, 16.0, 16.0],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [0.0, kind, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn gray_atlas_glyph() -> Instance {
    inst(KIND_GLYPH)
}

fn lcd_atlas_glyph() -> Instance {
    Instance { radii: [1.0, 0.0, 0.0, 0.0], ..inst(KIND_GLYPH) }
}

fn outline_glyph(mode: f32) -> Instance {
    Instance {
        radii: [4.0, 12.0, 1.0, 1.0],
        border: [0.0, 0.0, 0.5, mode],
        ..inst(KIND_GLYPH)
    }
}

fn collect_draws(
    kinds: &[RunKind],
    span: std::ops::Range<u32>,
    pinned: Option<[bool; 3]>,
    lcd_pass: bool,
    force_split: bool,
) -> (bool, Vec<(std::ops::Range<u32>, RunPipeline)>) {
    let mut draws = Vec::new();
    let split = emit_span_draws(kinds, span.clone(), pinned, lcd_pass, force_split, |run, slot| {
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
fn instance_is_lcd_glyph_matches_shader_branches() {
    for kind in [
        KIND_RECT, KIND_SHADOW, KIND_INSET, KIND_GRADIENT, KIND_SEGMENT, KIND_TRIANGLE,
        KIND_IMAGE, KIND_LAYER, KIND_LAYER_END, KIND_DASHED, KIND_RADIAL, KIND_EFFECT,
        KIND_BACKDROP_BLUR, 2.1, -1.0, f32::NAN,
    ] {
        let mut i = inst(kind);
        i.radii[0] = 1.0;
        assert!(!i.is_lcd_glyph(), "non-glyph kind {kind:?} must never report LCD glyph");
    }

    // Atlas glyph masks (`radii[3] <= 0.0`).
    assert!(!gray_atlas_glyph().is_lcd_glyph());
    assert!(lcd_atlas_glyph().is_lcd_glyph());
    assert!(!Instance { radii: [0.5, 0.0, 0.0, 0.0], ..inst(KIND_GLYPH) }.is_lcd_glyph());
    assert!(Instance { radii: [0.501, 0.0, 0.0, 0.0], ..inst(KIND_GLYPH) }.is_lcd_glyph());
    // Filtered (`uv[2] > 0`) or rotated (`params[0] != 0`) atlas glyphs skip `lcd_mask`.
    assert!(!Instance { uv: [0.0, 0.0, 12.0, 12.0], ..lcd_atlas_glyph() }.is_lcd_glyph());
    assert!(!Instance { params: [0.25, KIND_GLYPH, 0.0, 1.0], ..lcd_atlas_glyph() }.is_lcd_glyph());
    assert!(!Instance { params: [-0.25, KIND_GLYPH, 0.0, 1.0], ..lcd_atlas_glyph() }.is_lcd_glyph());
    assert!(Instance { params: [-0.0, KIND_GLYPH, 0.0, 1.0], ..lcd_atlas_glyph() }.is_lcd_glyph());
    // `NaN > 0.0` is false in both WGSL and Rust, so `radii[3] = NaN` takes the atlas branch.
    assert!(Instance { radii: [1.0, 0.0, 0.0, f32::NAN], ..inst(KIND_GLYPH) }.is_lcd_glyph());

    // Outline glyphs (`radii[3] > 0.0`): only `OUTLINE_MODE_RGB` calls `outline_rgb`.
    let rgb = shader_consts::OUTLINE_MODE_RGB as f32;
    assert!(!outline_glyph(0.0).is_lcd_glyph());
    assert!(!outline_glyph(shader_consts::OUTLINE_MODE_SLUG as f32).is_lcd_glyph());
    assert!(outline_glyph(rgb).is_lcd_glyph());
    assert!(!outline_glyph(shader_consts::OUTLINE_MODE_SUBPIXEL_MASK as f32).is_lcd_glyph());
    assert!(!outline_glyph(1.49).is_lcd_glyph());
    assert!(outline_glyph(1.5).is_lcd_glyph());
    assert!(outline_glyph(2.49).is_lcd_glyph());
    assert!(!outline_glyph(2.5).is_lcd_glyph());
    assert!(!outline_glyph(f32::NAN).is_lcd_glyph());
}

#[test]
fn can_use_pinned_allows_plain_and_lcd_window_passes_only() {
    for is_plain in [false, true] {
        for is_lcd in [false, true] {
            for is_window in [false, true] {
                for same_format in [false, true] {
                    let expected = (is_plain || is_lcd) && is_window && same_format;
                    assert_eq!(
                        can_use_pinned(is_plain, is_lcd, is_window, same_format),
                        expected,
                        "plain={is_plain} lcd={is_lcd} window={is_window} fmt={same_format}",
                    );
                }
            }
        }
    }
}

#[test]
fn lcd_frame_keeps_pinned_rect_shadow_and_grayscale_glyph_in_order() {
    let rgb = shader_consts::OUTLINE_MODE_RGB as f32;
    let mut instances = Vec::new();
    instances.extend(std::iter::repeat_n(inst(KIND_RECT), 10));
    instances.extend(std::iter::repeat_n(inst(KIND_SHADOW), 10));
    instances.extend(std::iter::repeat_n(gray_atlas_glyph(), 10));
    instances.extend(std::iter::repeat_n(lcd_atlas_glyph(), 10));
    instances.extend(std::iter::repeat_n(outline_glyph(0.0), 10));
    instances.extend(std::iter::repeat_n(outline_glyph(rgb), 10));
    instances.extend(std::iter::repeat_n(inst(KIND_GRADIENT), 10));
    instances.extend(std::iter::repeat_n(inst(KIND_RECT), 10));
    let kinds: Vec<RunKind> = instances.iter().map(RunKind::of).collect();
    let len = kinds.len() as u32;

    // `lcd_frame == true`: Rect/Shadow/grayscale glyphs keep PINNED pipelines; only LCD glyphs use Lcd.
    let (split_lcd, draws_lcd) = collect_draws(&kinds, 0..len, Some([true, true, true]), true, false);
    assert!(split_lcd);
    assert_eq!(
        draws_lcd,
        vec![
            (0..10, RunPipeline::PinnedRect),
            (10..20, RunPipeline::PinnedShadow),
            (20..30, RunPipeline::PinnedGlyph),
            (30..40, RunPipeline::Lcd),
            (40..50, RunPipeline::PinnedGlyph),
            (50..60, RunPipeline::Lcd),
            (60..70, RunPipeline::General),
            (70..80, RunPipeline::PinnedRect),
        ],
    );

    // `lcd_frame == false`: adjacent grayscale and LCD glyphs coalesce onto a single PinnedGlyph run.
    let (split_plain, draws_plain) = collect_draws(&kinds, 0..len, Some([true, true, true]), false, false);
    assert!(split_plain);
    assert_eq!(
        draws_plain,
        vec![
            (0..10, RunPipeline::PinnedRect),
            (10..20, RunPipeline::PinnedShadow),
            (20..60, RunPipeline::PinnedGlyph),
            (60..70, RunPipeline::General),
            (70..80, RunPipeline::PinnedRect),
        ],
    );
}

#[test]
fn partial_or_absent_pinned_pipelines_coalesce_cleanly_in_lcd_and_plain_frames() {
    let mut kinds = Vec::new();
    kinds.extend(std::iter::repeat_n(RunKind::Rect, 10));
    kinds.extend(std::iter::repeat_n(RunKind::Shadow, 10));
    kinds.extend(std::iter::repeat_n(RunKind::GrayGlyph, 10));
    kinds.extend(std::iter::repeat_n(RunKind::Other, 10));
    kinds.extend(std::iter::repeat_n(RunKind::LcdGlyph, 10));
    let len = kinds.len() as u32;

    // Only Rect and Shadow pinned: GrayGlyph + Other merge into one General batch; LcdGlyph stays Lcd.
    let (split, draws) = collect_draws(&kinds, 0..len, Some([true, true, false]), true, false);
    assert!(split);
    assert_eq!(
        draws,
        vec![
            (0..10, RunPipeline::PinnedRect),
            (10..20, RunPipeline::PinnedShadow),
            (20..40, RunPipeline::General),
            (40..50, RunPipeline::Lcd),
        ],
    );

    // Only Rect pinned: Shadow + GrayGlyph + Other merge into one General batch.
    let (split, draws) = collect_draws(&kinds, 0..len, Some([true, false, false]), true, false);
    assert!(split);
    assert_eq!(
        draws,
        vec![
            (0..10, RunPipeline::PinnedRect),
            (10..40, RunPipeline::General),
            (40..50, RunPipeline::Lcd),
        ],
    );

    // No pinned pipelines ready: unsplit draw on pass fallback (Lcd or General).
    for pinned in [None, Some([false, false, false])] {
        assert_eq!(collect_draws(&kinds, 0..len, pinned, true, false), (false, vec![(0..len, RunPipeline::Lcd)]));
        assert_eq!(collect_draws(&kinds, 0..len, pinned, false, false), (false, vec![(0..len, RunPipeline::General)]));
    }
}

#[test]
fn high_alternation_and_run_cap_keep_span_unsplit_unless_forced() {
    let alternating: Vec<RunKind> = (0..16)
        .map(|i| if i % 2 == 0 { RunKind::Rect } else { RunKind::LcdGlyph })
        .collect();

    assert_eq!(
        collect_draws(&alternating, 0..16, Some([true, true, true]), true, false),
        (false, vec![(0..16, RunPipeline::Lcd)]),
    );
    assert_eq!(
        collect_draws(&alternating, 0..16, Some([true, true, true]), false, false),
        (false, vec![(0..16, RunPipeline::General)]),
    );

    let (forced_split, forced_draws) =
        collect_draws(&alternating, 0..16, Some([true, true, true]), true, true);
    assert!(forced_split);
    assert_eq!(forced_draws.len(), 16);
    for (i, (run, slot)) in forced_draws.into_iter().enumerate() {
        assert_eq!(run, i as u32..i as u32 + 1);
        assert_eq!(slot, if i % 2 == 0 { RunPipeline::PinnedRect } else { RunPipeline::Lcd });
    }

    // Exactly `MAX_RUNS` runs of `MIN_RUN` instances each still splits.
    let mut at_cap = Vec::with_capacity(MAX_RUNS * MIN_RUN);
    for r in 0..MAX_RUNS {
        let kind = if r % 2 == 0 { RunKind::Rect } else { RunKind::LcdGlyph };
        at_cap.extend(std::iter::repeat_n(kind, MIN_RUN));
    }
    let (split_at, draws_at) =
        collect_draws(&at_cap, 0..at_cap.len() as u32, Some([true, true, true]), true, false);
    assert!(split_at);
    assert_eq!(draws_at.len(), MAX_RUNS);

    // One run over `MAX_RUNS` stays unsplit even when every run is longer than `MIN_RUN`.
    let mut over_cap = Vec::with_capacity((MAX_RUNS + 1) * (MIN_RUN + 2));
    for r in 0..=MAX_RUNS {
        let kind = if r % 2 == 0 { RunKind::Rect } else { RunKind::LcdGlyph };
        over_cap.extend(std::iter::repeat_n(kind, MIN_RUN + 2));
    }
    let len = over_cap.len() as u32;
    assert_eq!(
        collect_draws(&over_cap, 0..len, Some([true, true, true]), true, false),
        (false, vec![(0..len, RunPipeline::Lcd)]),
    );
}

#[test]
fn single_run_other_unknown_and_empty_spans_route_correctly() {
    for (kind, lcd_expected, plain_expected) in [
        (RunKind::Rect, RunPipeline::PinnedRect, RunPipeline::PinnedRect),
        (RunKind::Shadow, RunPipeline::PinnedShadow, RunPipeline::PinnedShadow),
        (RunKind::GrayGlyph, RunPipeline::PinnedGlyph, RunPipeline::PinnedGlyph),
        (RunKind::LcdGlyph, RunPipeline::Lcd, RunPipeline::PinnedGlyph),
        (RunKind::Other, RunPipeline::General, RunPipeline::General),
        (RunKind::Unknown, RunPipeline::Lcd, RunPipeline::General),
    ] {
        let kinds = [kind];
        assert_eq!(collect_draws(&kinds, 0..1, Some([true, true, true]), true, false), (true, vec![(0..1, lcd_expected)]));
        assert_eq!(collect_draws(&kinds, 0..1, Some([true, true, true]), false, false), (true, vec![(0..1, plain_expected)]));
    }

    // All non-pinned known kinds coalesce into a single `General` draw on both passes.
    let other_kinds: Vec<RunKind> = [
        KIND_INSET, KIND_GRADIENT, KIND_SEGMENT, KIND_TRIANGLE, KIND_IMAGE, KIND_LAYER,
        KIND_LAYER_END, KIND_DASHED, KIND_RADIAL, KIND_EFFECT, KIND_BACKDROP_BLUR,
    ]
    .into_iter()
    .map(|k| RunKind::of(&inst(k)))
    .collect();
    let len = other_kinds.len() as u32;
    assert!(other_kinds.iter().all(|&k| k == RunKind::Other));
    assert_eq!(collect_draws(&other_kinds, 0..len, Some([true, true, true]), true, false), (true, vec![(0..len, RunPipeline::General)]));
    assert_eq!(collect_draws(&other_kinds, 0..len, Some([true, true, true]), false, false), (true, vec![(0..len, RunPipeline::General)]));

    // Non-integer kind (`2.1`) becomes `RunKind::Unknown` so it stays on `frame_pipeline`.
    assert_eq!(RunKind::of(&inst(2.1)), RunKind::Unknown);

    // Empty / inverted spans emit nothing.
    let kinds = [RunKind::Rect, RunKind::Shadow];
    assert_eq!(collect_draws(&kinds, 0..0, Some([true, true, true]), true, false), (false, vec![]));
    assert_eq!(collect_draws(&kinds, 2..2, Some([true, true, true]), true, false), (false, vec![]));
    #[allow(clippy::reversed_empty_ranges, reason = "intentionally tests inverted empty span handling")]
    let inverted = 2..1;
    assert_eq!(collect_draws(&kinds, inverted.clone(), Some([true, true, true]), true, false), (false, vec![]));
    assert_eq!(pipeline_runs(&kinds, inverted, [true, true, true], true).count(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn prepare_rebatches_when_glyph_lcd_classification_changes() {
    let Some(gpu) = super::Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = super::Renderer::new(device, super::OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let size = (64, 32);

    let mut instances = vec![
        inst(KIND_RECT),
        inst(KIND_SHADOW),
        gray_atlas_glyph(),
        lcd_atlas_glyph(),
        outline_glyph(0.0),
    ];
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(
        renderer.kinds,
        vec![RunKind::Rect, RunKind::Shadow, RunKind::GrayGlyph, RunKind::LcdGlyph, RunKind::GrayGlyph],
    );

    // Toggle atlas LCD flag (`radii[0]`) with identical `params` (`write_span` path).
    instances[2].radii[0] = 1.0;
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.kinds[2], RunKind::LcdGlyph);

    // Toggle scaled/filtered width (`uv[2]`) on an LCD atlas glyph (`write_span` path).
    instances[3].uv[2] = 12.0;
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.kinds[3], RunKind::GrayGlyph);
    instances[3].uv[2] = 0.0;
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.kinds[3], RunKind::LcdGlyph);

    // Toggle outline coverage mode (`border[3]`) to `OUTLINE_MODE_RGB` (`write_span` path).
    instances[4].border[3] = shader_consts::OUTLINE_MODE_RGB as f32;
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.kinds[4], RunKind::LcdGlyph);

    // Patched rotation (`write_patched` path): LCD glyph leaving/returning to 0 rebatches.
    instances[2] = gray_atlas_glyph();
    renderer.next_instances(7, None, &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    let runs_before = renderer.uploads.batch_runs;

    // Rotating a grayscale glyph must NOT rebatch.
    instances[2].params[0] = 0.5;
    renderer.next_instances(7, Some(vec![2]), &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.uploads.batch_runs, runs_before);
    assert_eq!(renderer.kinds[2], RunKind::GrayGlyph);

    // Rotating an unscaled LCD atlas glyph switches it to grayscale (`GrayGlyph`).
    instances[3].params[0] = 0.5;
    renderer.next_instances(7, Some(vec![3]), &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.uploads.batch_runs, runs_before + 1);
    assert_eq!(renderer.kinds[3], RunKind::GrayGlyph);

    // Returning rotation to 0.0 restores `LcdGlyph`.
    instances[3].params[0] = 0.0;
    renderer.next_instances(7, Some(vec![3]), &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.uploads.batch_runs, runs_before + 2);
    assert_eq!(renderer.kinds[3], RunKind::LcdGlyph);
}
