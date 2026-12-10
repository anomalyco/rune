use bytemuck::Zeroable as _;

use super::draw::{
    LARGE_IMAGE_MIN_AREA, MAX_IMAGE_SPAN_RUNS, MAX_RUNS, MIN_RUN, RunKind, RunPipeline,
    can_use_pinned, emit_span_draws, is_fast_image, pipeline_runs,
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

const MASK_NONE: [bool; super::variant::PINNED_SLOTS] = [false; super::variant::PINNED_SLOTS];
const MASK_DX12: [bool; super::variant::PINNED_SLOTS] = [true, true, true, false, false, false, false, false];
const MASK_DX12_TRI: [bool; super::variant::PINNED_SLOTS] = [true, true, true, false, false, false, false, true];
const MASK_VULKAN: [bool; super::variant::PINNED_SLOTS] = [true, true, true, true, true, true, true, false];

fn collect_draws(
    kinds: &[RunKind],
    span: std::ops::Range<u32>,
    pinned: Option<[bool; super::variant::PINNED_SLOTS]>,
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
fn can_use_pinned_allows_plain_same_format_layers_and_lcd_window_passes() {
    for is_plain in [false, true] {
        for is_lcd in [false, true] {
            for is_window in [false, true] {
                for same_format in [false, true] {
                    let expected = (is_plain || (is_lcd && is_window)) && same_format;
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
    let (split_lcd, draws_lcd) = collect_draws(&kinds, 0..len, Some(MASK_DX12), true, false);
    assert!(split_lcd);
    assert_eq!(draws_lcd, vec![
        (0..10, RunPipeline::PinnedRect), (10..20, RunPipeline::PinnedShadow),
        (20..30, RunPipeline::PinnedGlyph), (30..40, RunPipeline::Lcd),
        (40..50, RunPipeline::PinnedGlyph), (50..60, RunPipeline::Lcd),
        (60..70, RunPipeline::General), (70..80, RunPipeline::PinnedRect),
    ]);

    // `lcd_frame == false`: adjacent grayscale and LCD glyphs coalesce onto a single PinnedGlyph run.
    let (split_plain, draws_plain) = collect_draws(&kinds, 0..len, Some(MASK_DX12), false, false);
    assert!(split_plain);
    assert_eq!(draws_plain, vec![
        (0..10, RunPipeline::PinnedRect), (10..20, RunPipeline::PinnedShadow),
        (20..60, RunPipeline::PinnedGlyph), (60..70, RunPipeline::General),
        (70..80, RunPipeline::PinnedRect),
    ]);

    // With outline-free `PinnedGlyphAtlas` active (Vulkan), atlas glyphs take `PinnedGlyphAtlas`
    // while outline and LCD glyphs keep `PinnedGlyph` / `Lcd`.
    let (split_vk, draws_vk) = collect_draws(&kinds, 0..len, Some(MASK_VULKAN), false, false);
    assert!(split_vk);
    assert_eq!(draws_vk, vec![
        (0..10, RunPipeline::PinnedRect), (10..20, RunPipeline::PinnedShadow),
        (20..30, RunPipeline::PinnedGlyphAtlas), (30..60, RunPipeline::PinnedGlyph),
        (60..70, RunPipeline::General), (70..80, RunPipeline::PinnedRect),
    ]);
}

#[test]
fn partial_or_absent_pinned_pipelines_coalesce_cleanly_in_lcd_and_plain_frames() {
    let mut kinds = Vec::new();
    kinds.extend(std::iter::repeat_n(RunKind::Rect, 10));
    kinds.extend(std::iter::repeat_n(RunKind::Shadow, 10));
    kinds.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 10));
    kinds.extend(std::iter::repeat_n(RunKind::Other, 10));
    kinds.extend(std::iter::repeat_n(RunKind::LcdGlyph, 10));
    let len = kinds.len() as u32;

    // Only Rect and Shadow pinned: AtlasGlyph + Other merge into one General batch; LcdGlyph stays Lcd.
    let (split, draws) = collect_draws(&kinds, 0..len, Some([true, true, false, false, false, false, false, false]), true, false);
    assert!(split);
    assert_eq!(draws, vec![
        (0..10, RunPipeline::PinnedRect), (10..20, RunPipeline::PinnedShadow),
        (20..40, RunPipeline::General), (40..50, RunPipeline::Lcd),
    ]);

    // Only Rect pinned: Shadow + AtlasGlyph + Other merge into one General batch.
    let (split, draws) = collect_draws(&kinds, 0..len, Some([true, false, false, false, false, false, false, false]), true, false);
    assert!(split);
    assert_eq!(draws, vec![
        (0..10, RunPipeline::PinnedRect), (10..40, RunPipeline::General), (40..50, RunPipeline::Lcd),
    ]);

    // No pinned pipelines ready: unsplit draw on pass fallback (Lcd or General).
    for pinned in [None, Some(MASK_NONE)] {
        assert_eq!(collect_draws(&kinds, 0..len, pinned, true, false), (false, vec![(0..len, RunPipeline::Lcd)]));
        assert_eq!(collect_draws(&kinds, 0..len, pinned, false, false), (false, vec![(0..len, RunPipeline::General)]));
    }
}

#[test]
fn high_alternation_and_run_cap_keep_span_unsplit_unless_forced() {
    let alternating: Vec<RunKind> = (0..16)
        .map(|i| if i % 2 == 0 { RunKind::Rect } else { RunKind::LcdGlyph })
        .collect();

    assert_eq!(collect_draws(&alternating, 0..16, Some(MASK_DX12), true, false), (false, vec![(0..16, RunPipeline::Lcd)]));
    assert_eq!(collect_draws(&alternating, 0..16, Some(MASK_DX12), false, false), (false, vec![(0..16, RunPipeline::General)]));

    let (forced_split, forced_draws) = collect_draws(&alternating, 0..16, Some(MASK_DX12), true, true);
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
    let (split_at, draws_at) = collect_draws(&at_cap, 0..at_cap.len() as u32, Some(MASK_DX12), true, false);
    assert!(split_at);
    assert_eq!(draws_at.len(), MAX_RUNS);

    // One run over `MAX_RUNS` stays unsplit even when every run is longer than `MIN_RUN`.
    let mut over_cap = Vec::with_capacity((MAX_RUNS + 1) * (MIN_RUN + 2));
    for r in 0..=MAX_RUNS {
        let kind = if r % 2 == 0 { RunKind::Rect } else { RunKind::LcdGlyph };
        over_cap.extend(std::iter::repeat_n(kind, MIN_RUN + 2));
    }
    let len = over_cap.len() as u32;
    assert_eq!(collect_draws(&over_cap, 0..len, Some(MASK_DX12), true, false), (false, vec![(0..len, RunPipeline::Lcd)]));
}

#[test]
fn single_run_other_unknown_and_empty_spans_route_correctly() {
    for (kind, lcd_expected, plain_expected) in [
        (RunKind::Rect, RunPipeline::PinnedRect, RunPipeline::PinnedRect),
        (RunKind::RectLarge, RunPipeline::PinnedRect, RunPipeline::PinnedRect),
        (RunKind::Shadow, RunPipeline::PinnedShadow, RunPipeline::PinnedShadow),
        (RunKind::AtlasGlyph, RunPipeline::PinnedGlyph, RunPipeline::PinnedGlyph),
        (RunKind::OutlineGlyph, RunPipeline::PinnedGlyph, RunPipeline::PinnedGlyph),
        (RunKind::LcdGlyph, RunPipeline::Lcd, RunPipeline::PinnedGlyph),
        (RunKind::Triangle, RunPipeline::General, RunPipeline::General),
        (RunKind::Other, RunPipeline::General, RunPipeline::General),
        (RunKind::Unknown, RunPipeline::Lcd, RunPipeline::General),
    ] {
        let kinds = [kind];
        assert_eq!(collect_draws(&kinds, 0..1, Some(MASK_DX12), true, false), (true, vec![(0..1, lcd_expected)]));
        assert_eq!(collect_draws(&kinds, 0..1, Some(MASK_DX12), false, false), (true, vec![(0..1, plain_expected)]));
    }

    // All non-pinned known kinds coalesce into a single `General` draw on both passes.
    let other_kinds: Vec<RunKind> = [
        KIND_INSET, KIND_GRADIENT, KIND_SEGMENT, KIND_LAYER,
        KIND_LAYER_END, KIND_DASHED, KIND_RADIAL, KIND_EFFECT, KIND_BACKDROP_BLUR,
    ]
    .into_iter()
    .map(|k| RunKind::of(&inst(k)))
    .collect();
    let len = other_kinds.len() as u32;
    assert!(other_kinds.iter().all(|&k| k == RunKind::Other));
    assert_eq!(collect_draws(&other_kinds, 0..len, Some(MASK_DX12), true, false), (true, vec![(0..len, RunPipeline::General)]));
    assert_eq!(collect_draws(&other_kinds, 0..len, Some(MASK_DX12), false, false), (true, vec![(0..len, RunPipeline::General)]));

    // Non-integer kind (`2.1`) becomes `RunKind::Unknown` so it stays on `frame_pipeline`.
    assert_eq!(RunKind::of(&inst(2.1)), RunKind::Unknown);

    // Empty / inverted spans emit nothing.
    let kinds = [RunKind::Rect, RunKind::Shadow];
    assert_eq!(collect_draws(&kinds, 0..0, Some(MASK_DX12), true, false), (false, vec![]));
    assert_eq!(collect_draws(&kinds, 2..2, Some(MASK_DX12), true, false), (false, vec![]));
    #[allow(clippy::reversed_empty_ranges, reason = "intentionally tests inverted empty span handling")]
    let inverted = 2..1;
    assert_eq!(collect_draws(&kinds, inverted.clone(), Some(MASK_DX12), true, false), (false, vec![]));
    assert_eq!(pipeline_runs(&kinds, inverted, MASK_DX12, true).count(), 0);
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
        vec![RunKind::Rect, RunKind::Shadow, RunKind::AtlasGlyph, RunKind::LcdGlyph, RunKind::OutlineGlyph],
    );

    // Toggle atlas LCD flag (`radii[0]`) with identical `params` (`write_span` path).
    instances[2].radii[0] = 1.0;
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.kinds[2], RunKind::LcdGlyph);

    // Toggle scaled/filtered width (`uv[2]`) on an LCD atlas glyph (`write_span` path).
    instances[3].uv[2] = 12.0;
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.kinds[3], RunKind::AtlasGlyph);
    instances[3].uv[2] = 0.0;
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.kinds[3], RunKind::LcdGlyph);

    // Toggle outline coverage mode (`border[3]`) to `OUTLINE_MODE_RGB` (`write_span` path).
    instances[4].border[3] = shader_consts::OUTLINE_MODE_RGB as f32;
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.kinds[4], RunKind::LcdGlyph);

    // Transition outline glyph back to atlas glyph (`radii[3] = 0.0`) and resize rect across
    // `LARGE_IMAGE_MIN_AREA` (`write_span` path).
    instances[4] = gray_atlas_glyph();
    instances[0].rect = [0.0, 0.0, 128.0, 128.0];
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.kinds[4], RunKind::AtlasGlyph);
    assert_eq!(renderer.kinds[0], RunKind::RectLarge);

    // Patched rotation (`write_patched` path): LCD glyph leaving/returning to 0 rebatches.
    instances[2] = gray_atlas_glyph();
    renderer.next_instances(7, None, &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    let runs_before = renderer.uploads.batch_runs;

    // Rotating an atlas glyph must NOT rebatch.
    instances[2].params[0] = 0.5;
    renderer.next_instances(7, Some(vec![2]), &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.uploads.batch_runs, runs_before);
    assert_eq!(renderer.kinds[2], RunKind::AtlasGlyph);

    // Switching an atlas glyph to an outline glyph (`radii[3] > 0`) via patched upload MUST rebatch.
    instances[2] = outline_glyph(0.0);
    renderer.next_instances(7, Some(vec![2]), &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.uploads.batch_runs, runs_before + 1);
    assert_eq!(renderer.kinds[2], RunKind::OutlineGlyph);

    // Rotating an unscaled LCD atlas glyph switches it to atlas grayscale (`AtlasGlyph`).
    instances[3].params[0] = 0.5;
    renderer.next_instances(7, Some(vec![3]), &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.uploads.batch_runs, runs_before + 2);
    assert_eq!(renderer.kinds[3], RunKind::AtlasGlyph);

    // Returning rotation to 0.0 restores `LcdGlyph`.
    instances[3].params[0] = 0.0;
    renderer.next_instances(7, Some(vec![3]), &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.uploads.batch_runs, runs_before + 3);
    assert_eq!(renderer.kinds[3], RunKind::LcdGlyph);
}

#[test]
fn fast_image_classification_covers_flags_wrap_corners_fade_and_area() {
    let pm = shader_consts::IMAGE_FLAG_PREMULTIPLIED as f32;
    let base = Instance {
        rect: [10.0, 20.0, 128.0, 128.0],
        radii: [12.0; 4],
        fill: [0.0, 0.0, 0.0, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_IMAGE, pm, 1.0],
        uv: [0.0, 0.0, 64.0, 64.0],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    assert!(is_fast_image(&base));
    assert_eq!(RunKind::of(&base), RunKind::FastImageLarge);

    // Small (`< LARGE_IMAGE_MIN_AREA`) fast image (e.g. 24x24 icon / emoji).
    let small = Instance { rect: [0.0, 0.0, 24.0, 24.0], ..base };
    assert!(is_fast_image(&small));
    assert_eq!(RunKind::of(&small), RunKind::FastImage);

    // Circular rounded clip (`fade[3] != 0`, positive radii) stays fast-path eligible.
    let mut clipped = base;
    clipped.clip = [0.0, 0.0, 200.0, 200.0];
    clipped.fade[3] = super::pack_clip_radii(clipped.clip, [16.0; 4]);
    assert!(is_fast_image(&clipped));
    assert_eq!(RunKind::of(&clipped), RunKind::FastImageLarge);

    // Per-corner circular clip radii stay fast-path eligible.
    let mut asym_clip = base;
    asym_clip.clip = [0.0, 0.0, 200.0, 200.0];
    asym_clip.fade[3] = super::pack_clip_radii(asym_clip.clip, [8.0, 12.0, 0.0, 4.0]);
    assert!(is_fast_image(&asym_clip));

    // Rejections that must fall back to general `Kind::Image` (`RunKind::ImageLarge` / `Image`).
    let mut continuous_clip = clipped;
    continuous_clip.fade[3] = super::pack_clip_radii(continuous_clip.clip, [-16.0; 4]);
    let mut soft_fade = base;
    soft_fade.fade = super::pack_fade([16.0, 0.0, 0.0, 0.0], [0.0, 0.0, 200.0, 200.0], [0.0, 0.0, 200.0, 200.0]);
    let cases = [
        ("straight alpha", Instance { params: [0.0, KIND_IMAGE, 0.0, 1.0], ..base }),
        ("tinted", Instance { params: [0.0, KIND_IMAGE, (shader_consts::IMAGE_FLAG_PREMULTIPLIED | shader_consts::IMAGE_FLAG_TINT) as f32, 1.0], ..base }),
        ("nearest", Instance { params: [0.0, KIND_IMAGE, (shader_consts::IMAGE_FLAG_PREMULTIPLIED | shader_consts::IMAGE_FLAG_NEAREST) as f32, 1.0], ..base }),
        ("display p3", Instance { params: [0.0, KIND_IMAGE, (shader_consts::IMAGE_FLAG_PREMULTIPLIED | shader_consts::IMAGE_FLAG_DISPLAY_P3) as f32, 1.0], ..base }),
        ("wrap extend", Instance { params: [0.0, KIND_IMAGE, pm, shader_consts::IMAGE_WRAP_EXTEND as f32], ..base }),
        ("wrap repeat", Instance { params: [0.0, KIND_IMAGE, pm, shader_consts::IMAGE_WRAP_REPEAT as f32], ..base }),
        ("wrap mirror", Instance { params: [0.0, KIND_IMAGE, pm, shader_consts::IMAGE_WRAP_MIRROR as f32], ..base }),
        ("continuous corners", Instance { radii: [-12.0; 4], ..base }),
        ("continuous clip", continuous_clip),
        ("soft scroll fade", soft_fade),
        ("zero width", Instance { rect: [0.0, 0.0, 0.0, 128.0], ..base }),
        ("negative uv", Instance { uv: [-1.0, 0.0, 64.0, 64.0], ..base }),
        ("nan opacity", Instance { fill: [0.0, 0.0, 0.0, f32::NAN], ..base }),
    ];
    for (label, candidate) in cases {
        assert!(!is_fast_image(&candidate), "{label} must not route to image_fast.wgsl");
        let expected = if candidate.rect[2] * candidate.rect[3] >= LARGE_IMAGE_MIN_AREA {
            RunKind::ImageLarge
        } else {
            RunKind::Image
        };
        assert_eq!(RunKind::of(&candidate), expected, "{label}");
    }
}

#[test]
fn pinned_image_and_glyph_routing_and_fallback_chain() {
    for (mask, fast_expected, general_expected) in [
        (MASK_VULKAN, RunPipeline::PinnedImageFast, RunPipeline::PinnedImage),
        ([true, true, true, true, false, true, false, false], RunPipeline::PinnedImage, RunPipeline::PinnedImage),
        ([true, true, true, false, true, true, false, false], RunPipeline::PinnedImageFast, RunPipeline::General),
        (MASK_DX12, RunPipeline::General, RunPipeline::General),
    ] {
        for kind in [RunKind::FastImage, RunKind::FastImageLarge] {
            assert_eq!(kind.pipeline(mask, false), fast_expected);
            assert_eq!(kind.pipeline(mask, true), fast_expected);
        }
        for kind in [RunKind::Image, RunKind::ImageLarge] {
            assert_eq!(kind.pipeline(mask, false), general_expected);
            assert_eq!(kind.pipeline(mask, true), general_expected);
        }
    }
    // AtlasGlyph prefers outline-free PinnedGlyphAtlas, falling back to PinnedGlyph then General;
    // OutlineGlyph never takes PinnedGlyphAtlas.
    for (mask, atlas_expected, outline_expected) in [
        (MASK_VULKAN, RunPipeline::PinnedGlyphAtlas, RunPipeline::PinnedGlyph),
        ([true, true, false, true, true, true, false, false], RunPipeline::PinnedGlyphAtlas, RunPipeline::General),
        (MASK_DX12, RunPipeline::PinnedGlyph, RunPipeline::PinnedGlyph),
        ([true, true, false, false, false, false, false, false], RunPipeline::General, RunPipeline::General),
    ] {
        assert_eq!(RunKind::AtlasGlyph.pipeline(mask, false), atlas_expected);
        assert_eq!(RunKind::AtlasGlyph.pipeline(mask, true), atlas_expected);
        assert_eq!(RunKind::OutlineGlyph.pipeline(mask, false), outline_expected);
        assert_eq!(RunKind::OutlineGlyph.pipeline(mask, true), outline_expected);
    }
}

#[test]
fn waterfall_image_and_overlay_spans_split_while_tiny_emoji_and_over_budget_spans_stay_unsplit() {
    let all_pinned = Some(MASK_VULKAN);
    let no_image_pinned = Some(MASK_DX12);

    // 1. 16-card waterfall without overlays (`[Rect, FastImageLarge]` x 16 = 32 runs, 32 instances).
    let mut no_overlays = Vec::new();
    for _ in 0..16 {
        no_overlays.push(RunKind::Rect);
        no_overlays.push(RunKind::FastImageLarge);
    }
    let (split, draws) = collect_draws(&no_overlays, 0..no_overlays.len() as u32, all_pinned, false, false);
    assert!(split, "image waterfall without overlays must split onto PinnedRect + PinnedImageFast");
    assert_eq!(draws.len(), 32);
    assert!(draws.iter().step_by(2).all(|(_, p)| *p == RunPipeline::PinnedRect));
    assert!(draws.iter().skip(1).step_by(2).all(|(_, p)| *p == RunPipeline::PinnedImageFast));

    // When image & Vulkan atlas-glyph pinned pipelines are absent (Windows DX12), stays unsplit.
    let (split_dx12, _) = collect_draws(&no_overlays, 0..no_overlays.len() as u32, no_image_pinned, false, false);
    assert!(!split_dx12);

    // 2. 16-card waterfall with heavy 3-chip overlays (8 runs/card = 128 runs) splits onto
    // PinnedRect + PinnedImageFast + outline-free PinnedGlyphAtlas.
    let mut with_overlays = Vec::new();
    for _ in 0..16 {
        with_overlays.push(RunKind::RectLarge);
        with_overlays.push(RunKind::FastImageLarge);
        with_overlays.push(RunKind::Rect);
        with_overlays.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 6));
        with_overlays.push(RunKind::Rect);
        with_overlays.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 3));
        with_overlays.push(RunKind::Rect);
        with_overlays.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 2));
    }
    let (split_ov, draws_ov) = collect_draws(&with_overlays, 0..with_overlays.len() as u32, all_pinned, false, false);
    assert!(split_ov, "16-card waterfall with 3-chip overlays must split onto pinned pipelines");
    assert_eq!(draws_ov.len(), 128);
    assert!(draws_ov.iter().any(|(_, p)| *p == RunPipeline::PinnedGlyphAtlas));
    assert!(!draws_ov.iter().any(|(_, p)| *p == RunPipeline::PinnedGlyph || *p == RunPipeline::General));

    // 2b. Overlay-only tiles (`no_images`: large card Rect + overlay chips, zero images) MUST
    // split onto PinnedRect + outline-free PinnedGlyphAtlas instead of monolithic Windfoil (#4988).
    let mut no_images_overlays = Vec::new();
    for _ in 0..18 {
        no_images_overlays.push(RunKind::RectLarge);
        no_images_overlays.push(RunKind::Rect);
        no_images_overlays.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 4));
        no_images_overlays.push(RunKind::Rect);
        no_images_overlays.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 3));
    }
    let (split_no_img, draws_no_img) = collect_draws(
        &no_images_overlays,
        0..no_images_overlays.len() as u32,
        all_pinned,
        false,
        false,
    );
    assert!(split_no_img, "overlay-only tile grid (no_images) must split on Vulkan");
    assert!(draws_no_img.iter().all(|(_, p)| matches!(p, RunPipeline::PinnedRect | RunPipeline::PinnedGlyphAtlas)));

    // 2c. Floating overlay chips without card backgrounds (`[Rect, AtlasGlyph*3]` x 40 = 80 runs,
    // 160 instances) also split on Vulkan while staying unsplit on DX12.
    let mut chips_only = Vec::new();
    for _ in 0..40 {
        chips_only.push(RunKind::Rect);
        chips_only.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 3));
    }
    let (split_chips, _) = collect_draws(&chips_only, 0..chips_only.len() as u32, all_pinned, false, false);
    assert!(split_chips, "floating overlay chips with >= 2 instances/run must split on Vulkan");
    let (split_chips_dx12, _) = collect_draws(&chips_only, 0..chips_only.len() as u32, no_image_pinned, false, false);
    assert!(!split_chips_dx12, "DX12 keeps its MIN_RUN=8 threshold for chip spans");

    // 3. Inline tiny emoji (`FastImage`, < 4096 px^2) alternating 1:1 with glyphs stays unsplit.
    let mut emoji_chat = Vec::new();
    for _ in 0..20 {
        emoji_chat.push(RunKind::AtlasGlyph);
        emoji_chat.push(RunKind::FastImage);
    }
    let (split_emoji, _) = collect_draws(&emoji_chat, 0..emoji_chat.len() as u32, all_pinned, false, false);
    assert!(!split_emoji, "tiny inline emoji alternating with glyphs must not over-split");

    // 4. Single large image + 80 tiny alternating chips exceeds `few_pipeline_runs` and uses
    //    hybrid coalescing: 1 `PinnedImageFast` draw for the tile + 1 `General` draw for all 80 chips.
    let mut over_budget = vec![RunKind::FastImageLarge];
    for i in 0..80 {
        over_budget.push(if i % 2 == 0 { RunKind::Rect } else { RunKind::AtlasGlyph });
    }
    let (split_over, draws_over) = collect_draws(&over_budget, 0..over_budget.len() as u32, all_pinned, false, false);
    assert!(split_over, "hybrid coalescing keeps the large image on PinnedImageFast without chip explosion");
    assert_eq!(draws_over, vec![(0..1, RunPipeline::PinnedImageFast), (1..81, RunPipeline::General)]);

    // 5. Exceeding `MAX_IMAGE_SPAN_RUNS` stays unsplit even with many large images.
    let mut over_cap = Vec::new();
    for _ in 0..=(MAX_IMAGE_SPAN_RUNS / 2) {
        over_cap.push(RunKind::Rect);
        over_cap.push(RunKind::FastImageLarge);
    }
    let (split_cap, _) = collect_draws(&over_cap, 0..over_cap.len() as u32, all_pinned, false, false);
    assert!(!split_cap, "spans exceeding MAX_IMAGE_SPAN_RUNS must stay unsplit");
}

#[test]
fn vulkan_pinned_policy_selects_hardware_vulkan_only() {
    use super::variant::should_build_vulkan_pinned;
    assert!(should_build_vulkan_pinned(wgpu::Backend::Vulkan, wgpu::DeviceType::IntegratedGpu));
    assert!(should_build_vulkan_pinned(wgpu::Backend::Vulkan, wgpu::DeviceType::DiscreteGpu));
    assert!(should_build_vulkan_pinned(wgpu::Backend::Vulkan, wgpu::DeviceType::Other));
    assert!(!should_build_vulkan_pinned(wgpu::Backend::Vulkan, wgpu::DeviceType::Cpu));
    assert!(!should_build_vulkan_pinned(wgpu::Backend::Gl, wgpu::DeviceType::IntegratedGpu));
    assert!(!should_build_vulkan_pinned(wgpu::Backend::Dx12, wgpu::DeviceType::DiscreteGpu));
    assert!(!should_build_vulkan_pinned(wgpu::Backend::Metal, wgpu::DeviceType::IntegratedGpu));
    assert!(!should_build_vulkan_pinned(wgpu::Backend::Noop, wgpu::DeviceType::Other));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn prepare_rebatches_when_image_fast_classification_changes() {
    let Some(gpu) = super::Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = super::Renderer::new(device, super::OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let size = (256, 256);

    let pm = shader_consts::IMAGE_FLAG_PREMULTIPLIED as f32;
    let base = Instance {
        rect: [0.0, 0.0, 128.0, 128.0],
        radii: [12.0; 4],
        fill: [0.0, 0.0, 0.0, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_IMAGE, pm, 1.0],
        uv: [0.0, 0.0, 64.0, 64.0],
        clip: [0.0, 0.0, 256.0, 256.0],
        fade: [0; 4],
    };
    let mut instances = vec![base];

    // Shadow baseline path (`prepare_ui` / `write_shadow_span`): toggling fade/radii rebatches.
    renderer.next_instances(11, None, &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.kinds, vec![RunKind::FastImageLarge]);
    let runs_before = renderer.uploads.batch_runs;

    // Moving `rect.xy` while staying `FastImageLarge` does NOT rebatch.
    instances[0].rect[0] = 8.0;
    renderer.next_instances(12, None, &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.uploads.batch_runs, runs_before);

    // Activating soft scroll fade (same `params`!) MUST rebatch to `ImageLarge`.
    instances[0].fade = super::pack_fade([16.0, 0.0, 0.0, 0.0], instances[0].clip, instances[0].clip);
    renderer.next_instances(13, None, &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.uploads.batch_runs, runs_before + 1);
    assert_eq!(renderer.kinds, vec![RunKind::ImageLarge]);

    // Patched path (`write_patched_slots`): clearing fade back to 0 MUST rebatch to `FastImageLarge`.
    instances[0].fade = [0; 4];
    renderer.next_instances(13, Some(vec![0]), &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.uploads.batch_runs, runs_before + 2);
    assert_eq!(renderer.kinds, vec![RunKind::FastImageLarge]);

    // Hash baseline path (`diff_with_hashes`, non-UI prepare): switching to continuous corners rebatches.
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    let runs_hash = renderer.uploads.batch_runs;
    instances[0].radii = [-12.0; 4];
    renderer.prepare(device, queue, &mut text.atlas, &instances, size);
    assert_eq!(renderer.uploads.batch_runs, runs_hash + 1);
    assert_eq!(renderer.kinds, vec![RunKind::ImageLarge]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn pinned_image_fast_and_pinned_image_match_uber_shader_pixels() {
    let Some(gpu) = super::Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let (w, h) = (160u32, 144u32);

    // Build a 16x16 premultiplied gradient image with opaque + translucent rows.
    let mut rgba = Vec::with_capacity(16 * 16 * 4);
    for y in 0..16u8 {
        for x in 0..16u8 {
            let a = if y < 12 { 255u8 } else { 140u8 };
            let r = x.saturating_mul(16).min(255);
            let g = y.saturating_mul(16).min(255);
            let b = 255u8.saturating_sub(x.saturating_mul(12));
            rgba.extend_from_slice(&[r, g, b, a]);
        }
    }
    let cache = crate::ImageCache::new(std::sync::Arc::new(|| {}));
    let decoded = cache.rgba(16, 16, rgba);
    decoded.wait().expect("decodes premultiplied image");
    let guard = crate::pixels::Pixels::from_rgba(16, 16, [255, 0, 255, 255].repeat(256));

    let pm = shader_consts::IMAGE_FLAG_PREMULTIPLIED as f32;
    let round_clip = [84.0, 8.0, 152.0, 76.0];
    let mut round_clip_fade = [0u32; 4];
    round_clip_fade[3] = super::pack_clip_radii(round_clip, [14.0; 4]);

    for format in [super::OFFSCREEN_FORMAT, super::OFFSCREEN_FORMAT_LINEAR] {
        let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
        text.atlas.data.resize((crate::text::ATLAS_SIZE * crate::text::ATLAS_SIZE) as usize, 0);
        for y in 0..16usize {
            for x in 0..16usize {
                text.atlas.data[y * crate::text::ATLAS_SIZE as usize + x] = ((x * 15 + y * 9) & 0xff) as u8;
            }
        }
        text.atlas.dirty = Some((0, 16));
        // Fresh atlas per format with bright magenta neighbours to verify clamped UVs don't bleed.
        let mut atlas_images = crate::pixels::ImageAtlas::default();
        assert!(atlas_images.place(&guard, [16.0, 16.0]).is_some());
        let placed = atlas_images.place(decoded.pixels(), [64.0, 64.0]).expect("place image");
        assert!(atlas_images.place(&guard, [16.0, 16.0]).is_some());
        assert!(placed.premultiplied, "ImageCache mip must set premultiplied");
        let uv = placed.rect.map(|v| v as f32);

        let instances = vec![
            // 1. Rounded scaled premultiplied image (`El::pixels().radius(12)`), fractional rect.
            Instance {
                rect: [8.25, 8.5, 67.5, 64.5],
                radii: [12.0; 4],
                fill: [0.0, 0.0, 0.0, 1.0],
                border: [0.0; 4],
                params: [placed.page as f32, KIND_IMAGE, pm, 1.0],
                uv,
                clip: NO_CLIP,
                fade: [0; 4],
            },
            // 2. Square image clipped by a circular rounded ancestor clip (`fade[3] != 0`) + opacity 0.85.
            Instance {
                rect: [84.0, 8.0, 68.0, 68.0],
                radii: [0.0; 4],
                fill: [0.0, 0.0, 0.0, 0.85],
                border: [0.0; 4],
                params: [placed.page as f32, KIND_IMAGE, pm, 1.0],
                uv,
                clip: round_clip,
                fade: round_clip_fade,
            },
            // 3. Asymmetric circular corners + hard rectangular clip.
            Instance {
                rect: [8.0, 80.0, 68.0, 56.0],
                radii: [0.0, 10.0, 18.0, 6.0],
                fill: [0.0, 0.0, 0.0, 1.0],
                border: [0.0; 4],
                params: [placed.page as f32, KIND_IMAGE, pm, 1.0],
                uv,
                clip: [12.0, 82.0, 72.0, 130.0],
                fade: [0; 4],
            },
            // 4. Continuous-corner image (routes to PinnedImage, NOT PinnedImageFast).
            Instance {
                rect: [88.0, 84.0, 64.0, 52.0],
                radii: [-10.0; 4],
                fill: [0.0, 0.0, 0.0, 1.0],
                border: [0.0; 4],
                params: [placed.page as f32, KIND_IMAGE, pm, 1.0],
                uv,
                clip: NO_CLIP,
                fade: [0; 4],
            },
            // 5. Overlay chip fill + atlas glyph (routes to PinnedRect + outline-free PinnedGlyphAtlas).
            Instance {
                rect: [14.0, 14.0, 32.0, 20.0],
                radii: [10.0; 4],
                fill: [0.05, 0.06, 0.08, 0.72],
                border: [0.0; 4],
                params: [0.0, KIND_RECT, 0.0, 1.0],
                uv: [0.0; 4],
                clip: NO_CLIP,
                fade: [0; 4],
            },
            Instance {
                rect: [22.0, 16.0, 16.0, 16.0],
                radii: [0.0; 4],
                fill: [0.96, 0.96, 0.98, 1.0],
                border: [0.0; 4],
                params: [0.0, KIND_GLYPH, 0.0, 1.35],
                uv: [0.0, 0.0, 0.0, 0.0],
                clip: NO_CLIP,
                fade: [0; 4],
            },
        ];

        let mut renderer = super::Renderer::try_create(device, format, false).expect("windfoil renderer");
        renderer.upload_images(device, queue, &mut atlas_images);
        let target = super::Offscreen::with_format(device, w, h, format);

        let compile_pipe = |wgsl: &str, label: &str| {
            let shader = super::dxbc::Shaders::one(device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(wgsl.into()),
            }));
            super::Renderer::pipeline_with(
                device,
                &renderer.layout,
                &shader,
                format,
                renderer.vertex_entry,
                label,
                super::blend_state(super::Blend::SourceOver),
            )
        };
        let pinned_rect = compile_pipe(
            &super::variant::pinned_classic_wgsl(super::Kind::Rect.as_u32()).expect("pinned classic rect wgsl"),
            "test pinned rect",
        );
        let pinned_img = compile_pipe(
            &super::variant::pinned_classic_wgsl(super::Kind::Image.as_u32()).expect("pinned classic image wgsl"),
            "test pinned image",
        );
        let pinned_fast = compile_pipe(super::variant::image_fast_wgsl(), "test pinned image fast");
        let pinned_glyph_atlas = compile_pipe(
            &super::variant::pinned_classic_wgsl(super::Kind::Glyph.as_u32()).expect("pinned classic glyph wgsl"),
            "test pinned glyph atlas",
        );

        // Reference draw: monolithic uber pipeline only (`pinned = empty`).
        renderer.pinned_building.cancel_and_join();
        renderer.pinned = Some(Vec::new());
        renderer.prepare(device, queue, &mut text.atlas, &instances, (w, h));
        assert_eq!(
            renderer.kinds,
            vec![
                RunKind::FastImageLarge,
                RunKind::FastImageLarge,
                RunKind::FastImage,
                RunKind::Image,
                RunKind::Rect,
                RunKind::AtlasGlyph,
            ],
        );
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.12, 0.16, 0.22, 1.0]);
        target.copy(&mut enc);
        renderer.submit(queue, enc);
        let reference = target.read(device);

        // Specialized draw: PinnedRect (0) + PinnedImage (3) + PinnedImageFast (4) + PinnedGlyphAtlas (5).
        renderer.pinned = Some(vec![Some(pinned_rect), None, None, Some(pinned_img), Some(pinned_fast), Some(pinned_glyph_atlas)]);
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.12, 0.16, 0.22, 1.0]);
        target.copy(&mut enc);
        renderer.submit(queue, enc);
        let specialized = target.read(device);

        let mut max_diff = 0u8;
        for (&a, &b) in reference.iter().zip(&specialized) {
            max_diff = max_diff.max(a.abs_diff(b));
        }
        assert!(
            max_diff <= 1,
            "{format:?}: pinned image pipelines drifted from uber shader by {max_diff} LSB (expected <= 1)",
        );
    }
}

#[test]
fn dense_settings_sheet_over_image_grid_preserves_pinned_and_image_fast_via_hybrid_coalescing() {
    let all_pinned = Some(MASK_VULKAN);
    let mut kinds = Vec::new();
    // 16 photo grid cards (~96 runs): card background (`RectLarge`), photo (`FastImageLarge`), pills + labels.
    for _ in 0..16 {
        kinds.push(RunKind::RectLarge);
        kinds.push(RunKind::FastImageLarge);
        kinds.push(RunKind::Rect);
        kinds.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 4));
        kinds.push(RunKind::Rect);
        kinds.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 3));
    }
    // Full-screen scrim (`RectLarge`) + solid 912 px settings card (`RectLarge`).
    let scrim_idx = kinds.len() as u32;
    kinds.push(RunKind::RectLarge);
    kinds.push(RunKind::RectLarge);
    // 40 dense settings rows pushing total runs past `MAX_IMAGE_SPAN_RUNS` (256):
    // alternating long labels (`>= MIN_RUN` glyphs) and tiny toggle/slider/chip controls.
    for _ in 0..40 {
        kinds.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 12));
        kinds.push(RunKind::Rect);
        kinds.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 3));
        kinds.push(RunKind::Rect);
    }

    let len = kinds.len() as u32;
    assert!(pipeline_runs(&kinds, 0..len, all_pinned.unwrap(), false).count() > MAX_IMAGE_SPAN_RUNS);
    let (split, draws) = collect_draws(&kinds, 0..len, all_pinned, false, false);
    assert!(split, "grid + settings sheet span must not fall back to monolithic uber shader");
    assert!(draws.len() <= MAX_IMAGE_SPAN_RUNS, "hybrid draws must stay bounded: {}", draws.len());
    assert_eq!(
        draws.iter().filter(|(_, p)| *p == RunPipeline::PinnedImageFast).count(),
        16,
        "all 16 grid photos must stay on PinnedImageFast",
    );
    assert!(
        draws.iter().any(|(r, p)| *p == RunPipeline::PinnedRect && r.contains(&scrim_idx)),
        "full-screen scrim and settings card must stay on PinnedRect",
    );
    assert_eq!(
        draws.iter().filter(|(_, p)| *p == RunPipeline::PinnedGlyphAtlas).count(),
        40,
        "all 40 >= MIN_RUN settings labels must stay on PinnedGlyphAtlas",
    );

    // Standalone text-heavy settings sheet (161 runs <= MAX_IMAGE_SPAN_RUNS, zero large images):
    // Vulkan `MIN_VULKAN_RUN` budget keeps ALL 80 glyph runs (long + 3-glyph) and every control rect
    // on pinned pipelines with zero monolithic Windfoil uber draws (#4999).
    let (sheet_split, sheet_draws) = collect_draws(&kinds, scrim_idx..len, all_pinned, false, false);
    assert!(sheet_split, "standalone settings sheet must keep PinnedRect + PinnedGlyphAtlas");
    assert!(!sheet_draws.iter().any(|(_, p)| *p == RunPipeline::General), "zero General draws: {sheet_draws:?}");
    assert_eq!(sheet_draws.iter().filter(|(_, p)| *p == RunPipeline::PinnedGlyphAtlas).count(), 80);

    // Adding a `RectLarge` panel card behind short-label controls (`[Rect, AtlasGlyph*3] x 40`)
    // must stay monotonically pinned on Vulkan rather than dropping to a stricter `MIN_RUN` budget.
    let mut panel_controls = vec![RunKind::RectLarge];
    for _ in 0..40 {
        panel_controls.push(RunKind::Rect);
        panel_controls.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 3));
    }
    let (pc_split, pc_draws) = collect_draws(&panel_controls, 0..panel_controls.len() as u32, all_pinned, false, false);
    assert!(pc_split, "panel + 40 short-label controls must split fully on Vulkan");
    assert!(!pc_draws.iter().any(|(_, p)| *p == RunPipeline::General), "zero uber draws on short-label panel");

    // Hybrid `Full` on Vulkan promotes `>= MIN_VULKAN_RUN` (2) short labels and keeps unmerged
    // solo `Rect` runs on `PinnedRect` (zero extra draws vs `General`).
    let mut hybrid_short = vec![RunKind::RectLarge];
    for _ in 0..30 {
        hybrid_short.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 3));
        hybrid_short.push(RunKind::Rect);
    }
    for _ in 0..200 { hybrid_short.push(RunKind::Rect); hybrid_short.push(RunKind::AtlasGlyph); }
    let (hs_split, hs_draws) = collect_draws(&hybrid_short, 0..hybrid_short.len() as u32, all_pinned, false, false);
    assert!(hs_split && hs_draws.len() <= MAX_IMAGE_SPAN_RUNS);
    assert_eq!(hs_draws.iter().filter(|(_, p)| *p == RunPipeline::PinnedGlyphAtlas).count(), 30);
    assert!(hs_draws.iter().filter(|(_, p)| *p == RunPipeline::PinnedRect).count() >= 30, "solo Rects stay PinnedRect");

    // Layer-only pinned slot does not trigger span splitting in `draw_instances`.
    let layer_only = Some([false, false, false, false, false, false, true, false]);
    assert_eq!(collect_draws(&panel_controls, 0..4, layer_only, false, false), (false, vec![(0..4, RunPipeline::General)]));

    // Extreme tail (120 alternating RectLarge input boxes + labels after 16 grid photos): even when
    // Full, LongGlyphs and FillHeavy exceed `MAX_IMAGE_SPAN_RUNS`, ImagesOnly still keeps all 16
    // grid photos on `PinnedImageFast` (and solo grid card rects on `PinnedRect`).
    let mut extreme = Vec::new();
    for _ in 0..16 {
        extreme.push(RunKind::RectLarge);
        extreme.push(RunKind::FastImageLarge);
    }
    for _ in 0..120 {
        extreme.push(RunKind::RectLarge);
        extreme.extend(std::iter::repeat_n(RunKind::AtlasGlyph, 10));
    }
    let ext_len = extreme.len() as u32;
    let (ext_split, ext_draws) = collect_draws(&extreme, 0..ext_len, all_pinned, false, false);
    assert!(ext_split, "ImagesOnly tier must preserve grid PinnedImageFast under huge RectLarge sheet tails");
    assert!(ext_draws.len() <= MAX_IMAGE_SPAN_RUNS);
    assert_eq!(ext_draws.iter().filter(|(_, p)| *p == RunPipeline::PinnedImageFast).count(), 16);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn rect_large_classification_and_rebatch_on_area_threshold() {
    let small = Instance { rect: [0.0, 0.0, 32.0, 32.0], ..inst(KIND_RECT) };
    let large = Instance { rect: [0.0, 0.0, 128.0, 128.0], ..inst(KIND_RECT) };
    assert_eq!(RunKind::of(&small), RunKind::Rect);
    assert_eq!(RunKind::of(&large), RunKind::RectLarge);

    let Some(gpu) = super::Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = super::Renderer::new(device, super::OFFSCREEN_FORMAT);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let mut instances = vec![small];
    renderer.next_instances(21, None, &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, (256, 256));
    assert_eq!(renderer.kinds, vec![RunKind::Rect]);
    let runs_before = renderer.uploads.batch_runs;

    // Translating a small rect does not rebatch.
    instances[0].rect[0] = 10.0;
    renderer.next_instances(22, None, &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, (256, 256));
    assert_eq!(renderer.uploads.batch_runs, runs_before);

    // Growing across `LARGE_IMAGE_MIN_AREA` rebatches to `RectLarge`.
    instances[0].rect[2] = 128.0;
    instances[0].rect[3] = 128.0;
    renderer.next_instances(23, None, &instances);
    renderer.prepare(device, queue, &mut text.atlas, &instances, (256, 256));
    assert_eq!(renderer.uploads.batch_runs, runs_before + 1);
    assert_eq!(renderer.kinds, vec![RunKind::RectLarge]);
}

#[test]
fn pinned_triangle_routing_fallback_lcd_and_mixed_run_safety() {
    assert_eq!((RunKind::of(&inst(KIND_TRIANGLE)), RunKind::of(&inst(KIND_SEGMENT)), RunKind::of(&inst(6.1))),
        (RunKind::Triangle, RunKind::Other, RunKind::Unknown));

    // Slot 7 (`PINNED_SLOT_TRIANGLE`) routes `Triangle` to `PinnedTriangle`; slot 6 (`Layer`) alone does not.
    let (mut tri_only, mut layer_only) = (MASK_NONE, MASK_NONE);
    tri_only[super::variant::PINNED_SLOT_TRIANGLE] = true;
    layer_only[super::variant::PINNED_SLOT_LAYER] = true;
    for lcd in [false, true] { assert_eq!(RunKind::Triangle.pipeline(MASK_DX12_TRI, lcd), RunPipeline::PinnedTriangle); }
    for off in [MASK_DX12, MASK_VULKAN, layer_only] { assert_eq!(RunKind::Triangle.pipeline(off, false), RunPipeline::General); }
    let tri_other = [RunKind::Triangle, RunKind::Triangle, RunKind::Other, RunKind::Triangle];
    assert_eq!(collect_draws(&tri_other, 0..4, Some(MASK_DX12), false, false), (true, vec![(0..4, RunPipeline::General)]));
    assert_eq!(collect_draws(&tri_other, 0..4, Some(layer_only), false, false), (false, vec![(0..4, RunPipeline::General)]));
    assert_eq!(collect_draws(&tri_other, 0..4, Some(layer_only), true, false), (false, vec![(0..4, RunPipeline::Lcd)]));
    assert_eq!(collect_draws(&[RunKind::Triangle; 12], 0..12, Some(tri_only), false, false), (true, vec![(0..12, RunPipeline::PinnedTriangle)]));

    // Interleaved atlas, outline, RGB LCD glyphs and unknown kinds stay in exact painter order.
    let mixed: Vec<RunKind> = [
        (RunKind::Rect, 10), (RunKind::Triangle, 16), (RunKind::AtlasGlyph, 10), (RunKind::LcdGlyph, 10),
        (RunKind::OutlineGlyph, 10), (RunKind::Triangle, 16), (RunKind::Unknown, 10),
    ].into_iter().flat_map(|(k, n)| std::iter::repeat_n(k, n)).collect();
    let len = mixed.len() as u32;
    assert_eq!(collect_draws(&mixed, 0..len, Some(MASK_DX12_TRI), true, false), (true, vec![
        (0..10, RunPipeline::PinnedRect), (10..26, RunPipeline::PinnedTriangle), (26..36, RunPipeline::PinnedGlyph),
        (36..46, RunPipeline::Lcd), (46..56, RunPipeline::PinnedGlyph), (56..72, RunPipeline::PinnedTriangle),
        (72..82, RunPipeline::Lcd),
    ]));
    assert_eq!(collect_draws(&mixed, 0..len, Some(MASK_DX12_TRI), false, false), (true, vec![
        (0..10, RunPipeline::PinnedRect), (10..26, RunPipeline::PinnedTriangle), (26..56, RunPipeline::PinnedGlyph),
        (56..72, RunPipeline::PinnedTriangle), (72..82, RunPipeline::General),
    ]));

    // Short mixed runs, chip spans, and > MAX_RUNS triangle runs never trigger 256-run Vulkan splits on DX12.
    let tiny: Vec<RunKind> = (0..32).map(|i| if i % 2 == 0 { RunKind::Triangle } else { RunKind::Rect }).collect();
    assert_eq!(collect_draws(&tiny, 0..32, Some(MASK_DX12_TRI), false, false), (false, vec![(0..32, RunPipeline::General)]));
    assert_eq!(collect_draws(&tiny, 0..32, Some(MASK_DX12_TRI), true, false), (false, vec![(0..32, RunPipeline::Lcd)]));
    let chips: Vec<RunKind> = (0..40).flat_map(|_| [RunKind::Rect, RunKind::AtlasGlyph, RunKind::AtlasGlyph, RunKind::AtlasGlyph]).collect();
    assert!(!collect_draws(&chips, 0..chips.len() as u32, Some(MASK_DX12_TRI), false, false).0);
    let over_cap: Vec<RunKind> = (0..=MAX_RUNS)
        .flat_map(|r| std::iter::repeat_n(if r % 2 == 0 { RunKind::Triangle } else { RunKind::Rect }, MIN_RUN + 2))
        .collect();
    let over_len = over_cap.len() as u32;
    assert_eq!(collect_draws(&over_cap, 0..over_len, Some(MASK_DX12_TRI), false, false), (false, vec![(0..over_len, RunPipeline::General)]));
}
