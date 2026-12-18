//! Pure CPU unit tests for Wave 2B: `24 B` compact LCD atlas glyphs, scroll-faded / rounded-clip
//! compact glyphs (`CompactGlyphStyle.fade`), `pack_from_with_lcd` across `allow_lcd` transitions,
//! `RunKind::LcdGlyph` vs `RunKind::LcdOutlineGlyph`, and `DrawSegment::Compact::is_lcd`.

#![forbid(unsafe_code)]

use bytemuck::Zeroable as _;

use super::super::classify::{
    GlyphInstanceClass, classify_glyph_instance, classify_logical_instances,
};
use super::super::runs::{RunKind, RunPipeline};
use super::{
    CompactGlyphPlan, CompactGlyphRun, CompactGlyphStyle, CompactSyncBasis, DrawSegment,
    MIN_COMPACT_GLYPH_RUN, for_each_draw_segment, has_compact_lcd_candidate,
};
use crate::{
    ClipCurve, Instance, KIND_GLYPH, KIND_RECT, LayerSpec, NO_CLIP, STOP_FADE_BIAS, pack_fade,
    shader_consts, variant,
};

fn gray_glyph(x: f32, y: f32, page: u32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, 8.0, 12.0],
        fill,
        params: [0.0, KIND_GLYPH, page as f32, 1.0],
        uv: [16.0, 24.0, 0.0, 0.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn lcd_atlas_glyph(x: f32, y: f32, page: u32, fill: [f32; 4]) -> Instance {
    Instance {
        radii: [1.0, 0.0, 0.0, 0.0],
        ..gray_glyph(x, y, page, fill)
    }
}

fn outline_glyph(x: f32, mode: f32) -> Instance {
    Instance {
        radii: [x, 20.0, 1.0, 1.5],
        border: [0.0, 0.0, 0.5, mode],
        ..gray_glyph(x, 0.0, 0, [1.0; 4])
    }
}

fn rect_inst(x: f32) -> Instance {
    Instance {
        rect: [x, 0.0, 16.0, 16.0],
        fill: [0.2, 0.2, 0.2, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

#[test]
fn classify_admits_scroll_faded_rounded_and_lcd_atlas_glyphs_while_rejecting_disqualifiers() {
    let clip = [0.0, 0.0, 240.0, 120.0];
    let smooth_fade = pack_fade([16.0, 0.0, 16.0, 0.0], clip, clip);
    let linear_stops_fade = pack_fade([-12.0, 0.0, STOP_FADE_BIAS + 20.0, 0.0], clip, clip);

    // 1. Gray glyphs with smoothstep fade, linear/stops fade, and circular/continuous rounded clip.
    for fade in [smooth_fade, linear_stops_fade] {
        let g = Instance { clip, fade, ..gray_glyph(10.0, 12.0, 0, [0.9, 0.9, 1.0, 1.0]) };
        let GlyphInstanceClass::EligibleGrayGlyph(key) = classify_glyph_instance(&g, Some(0))
        else {
            panic!("faded gray glyph must classify as EligibleGrayGlyph");
        };
        assert_eq!(CompactGlyphStyle::from_key(key).fade, fade);
    }
    for curve in [ClipCurve::Circular, ClipCurve::Continuous] {
        let mut g = gray_glyph(10.0, 12.0, 0, [0.9, 0.9, 1.0, 1.0]);
        g.clip = clip;
        g.round_clip(8.0, curve);
        let GlyphInstanceClass::EligibleGrayGlyph(key) = classify_glyph_instance(&g, Some(0))
        else {
            panic!("rounded-clip gray glyph ({curve:?}) must classify as EligibleGrayGlyph");
        };
        assert_eq!(CompactGlyphStyle::from_key(key).fade, g.fade);
        assert_ne!(g.fade[3], 0);
    }

    // 2. LCD atlas glyphs (plain, faded, and rounded-clip) classify as `EligibleLcdGlyph`.
    let mut lcd_rounded = lcd_atlas_glyph(10.0, 12.0, 1, [0.8, 0.85, 0.95, 1.0]);
    lcd_rounded.clip = clip;
    lcd_rounded.fade = linear_stops_fade;
    lcd_rounded.round_clip(6.0, ClipCurve::Continuous);
    let GlyphInstanceClass::EligibleLcdGlyph(lcd_key) =
        classify_glyph_instance(&lcd_rounded, Some(1))
    else {
        panic!("faded + rounded LCD atlas glyph must classify as EligibleLcdGlyph");
    };
    assert_eq!(CompactGlyphStyle::from_key(lcd_key).fade, lcd_rounded.fade);
    assert_eq!(
        classify_glyph_instance(&lcd_rounded, Some(0)),
        GlyphInstanceClass::InvalidOrOtherGlyph,
        "mismatched atlas page must reject LCD atlas glyph",
    );

    // 3. Disqualifiers still route to exact non-compact buckets.
    assert_eq!(
        classify_glyph_instance(&outline_glyph(0.0, shader_consts::OUTLINE_MODE_RGB as f32), None),
        GlyphInstanceClass::SubpixelLcd,
    );
    assert_eq!(
        classify_glyph_instance(&outline_glyph(0.0, shader_consts::OUTLINE_MODE_BGR as f32), None),
        GlyphInstanceClass::SubpixelLcd,
    );
    assert_eq!(
        classify_glyph_instance(&outline_glyph(0.0, 0.0), None),
        GlyphInstanceClass::RotatedOrTransformed,
    );
    let rot_lcd = Instance { params: [0.25, KIND_GLYPH, 0.0, 1.0], ..lcd_atlas_glyph(0.0, 0.0, 0, [1.0; 4]) };
    assert_eq!(classify_glyph_instance(&rot_lcd, None), GlyphInstanceClass::RotatedOrTransformed);
    let scaled_lcd = Instance { uv: [8.0, 8.0, 12.0, 12.0], ..lcd_atlas_glyph(0.0, 0.0, 0, [1.0; 4]) };
    assert_eq!(classify_glyph_instance(&scaled_lcd, None), GlyphInstanceClass::RotatedOrTransformed);
    let sub_thresh = Instance { radii: [0.25, 0.0, 0.0, 0.0], ..gray_glyph(0.0, 0.0, 0, [1.0; 4]) };
    assert_eq!(classify_glyph_instance(&sub_thresh, None), GlyphInstanceClass::SubpixelLcd);
    let neg_gamma_lcd = Instance { params: [0.0, KIND_GLYPH, 0.0, -1.0], ..lcd_atlas_glyph(0.0, 0.0, 0, [1.0; 4]) };
    assert_eq!(classify_glyph_instance(&neg_gamma_lcd, None), GlyphInstanceClass::InvalidOrOtherGlyph);
    let bad_radii_lcd = Instance { radii: [1.0, 0.5, 0.0, 0.0], ..lcd_atlas_glyph(0.0, 0.0, 0, [1.0; 4]) };
    assert_eq!(classify_glyph_instance(&bad_radii_lcd, None), GlyphInstanceClass::InvalidOrOtherGlyph);

    // 4. `LogicalGlyphStats` tracks gray and LCD eligible counts independently.
    let logical = classify_logical_instances(&[
        gray_glyph(0.0, 0.0, 0, [1.0; 4]),
        Instance { clip, fade: smooth_fade, ..gray_glyph(8.0, 0.0, 0, [1.0; 4]) },
        lcd_rounded,
        outline_glyph(24.0, shader_consts::OUTLINE_MODE_RGB as f32),
        rect_inst(32.0),
    ]);
    assert_eq!(logical.instances, 5);
    assert_eq!(logical.glyph_instances, 4);
    assert_eq!(logical.eligible_gray_glyph_instances, 2);
    assert_eq!(logical.eligible_lcd_glyph_instances, 1);
}

#[test]
fn planner_packs_lcd_and_faded_runs_preserving_fade_and_falling_back_without_dual_source() {
    let clip = [0.0, 0.0, 320.0, 180.0];
    let fade_a = pack_fade([20.0, 0.0, 20.0, 0.0], clip, clip);
    let fade_b = pack_fade([0.0, -16.0, 0.0, STOP_FADE_BIAS + 20.0], clip, clip);

    // 1. Pure LCD atlas scene: stays wide when `allow_lcd == false`, compacts when `true`.
    let lcd_only: Vec<Instance> = (0..12)
        .map(|i| Instance {
            clip,
            fade: if i < 6 { fade_a } else { fade_b },
            ..lcd_atlas_glyph(i as f32 * 8.0, 0.0, 0, [0.95, 0.96, 0.98, 1.0])
        })
        .collect();
    assert!(has_compact_lcd_candidate(&lcd_only));

    let mut plan = CompactGlyphPlan::default();
    plan.pack_with_lcd(&lcd_only, false);
    assert!(plan.is_empty(), "LCD runs must stay wide when allow_lcd == false");
    assert!(!plan.has_lcd_runs());

    plan.pack_with_lcd(&lcd_only, true);
    assert_eq!(plan.runs.len(), 1);
    assert!(plan.has_lcd_runs());
    assert_eq!(
        plan.runs[0],
        CompactGlyphRun {
            wide_start: 0,
            wide_end: 12,
            compact_start: 0,
            style_block: 0,
            page: 0,
            is_lcd: true,
            unfaded: false,
        },
    );
    assert_eq!(plan.styles.len(), 2, "distinct fades must occupy distinct style entries");
    assert_eq!(plan.styles[0].fade, fade_a);
    assert_eq!(plan.styles[1].fade, fade_b);
    assert!(plan.glyphs[..6].iter().all(|g| g.style_index == 0));
    assert!(plan.glyphs[6..12].iter().all(|g| g.style_index == 1));

    // 2. Interleaved gray + LCD + page-1 LCD + layer-nested LCD + outline/rotated disqualifiers.
    let mut mixed = Vec::new();
    for i in 0..10 {
        mixed.push(Instance {
            clip,
            fade: fade_a,
            ..gray_glyph(i as f32 * 8.0, 0.0, 0, [1.0; 4])
        });
    }
    for i in 0..10 {
        mixed.push(Instance {
            clip,
            fade: fade_a,
            ..lcd_atlas_glyph(i as f32 * 8.0, 16.0, 0, [1.0; 4])
        });
    }
    for i in 0..9 {
        mixed.push(Instance {
            clip,
            fade: fade_b,
            ..lcd_atlas_glyph(i as f32 * 8.0, 32.0, 1, [1.0; 4])
        });
    }
    mixed.push(outline_glyph(0.0, shader_consts::OUTLINE_MODE_RGB as f32));
    mixed.push(Instance {
        params: [0.3, KIND_GLYPH, 0.0, 1.0],
        ..lcd_atlas_glyph(8.0, 48.0, 0, [1.0; 4])
    });
    // Layer-nested LCD run must never compact.
    mixed.push(Instance::begin_layer([0.0, 64.0, 200.0, 32.0], NO_CLIP, LayerSpec::default()));
    for i in 0..12 {
        mixed.push(lcd_atlas_glyph(i as f32 * 8.0, 68.0, 0, [1.0; 4]));
    }
    mixed.push(Instance::end_layer());

    plan.pack_with_lcd(&mixed, true);
    assert_eq!(plan.runs.len(), 3);
    assert_eq!((plan.runs[0].wide_range(), plan.runs[0].page, plan.runs[0].is_lcd), (0..10, 0, false));
    assert_eq!((plan.runs[1].wide_range(), plan.runs[1].page, plan.runs[1].is_lcd), (10..20, 0, true));
    assert_eq!((plan.runs[2].wide_range(), plan.runs[2].page, plan.runs[2].is_lcd), (20..29, 1, true));
    // Gray run 0 and LCD run 1 share identical `(fill, clip, fade_a, gamma)` -> 1 shared style!
    assert_eq!(plan.styles.len(), 2);
    assert_eq!(plan.styles[0].fade, fade_a);
    assert_eq!(plan.styles[1].fade, fade_b);

    // Layer-only LCD scene has no root compact LCD candidate.
    let mut layered_only = vec![Instance::begin_layer([0.0, 0.0, 100.0, 40.0], NO_CLIP, LayerSpec::default())];
    for i in 0..MIN_COMPACT_GLYPH_RUN + 4 {
        layered_only.push(lcd_atlas_glyph(i as f32 * 8.0, 0.0, 0, [1.0; 4]));
    }
    layered_only.push(Instance::end_layer());
    assert!(!has_compact_lcd_candidate(&layered_only));
    let rotated_lcd: Vec<Instance> = (0..MIN_COMPACT_GLYPH_RUN + 4)
        .map(|i| Instance {
            params: [0.25, KIND_GLYPH, 0.0, 1.0],
            ..lcd_atlas_glyph(i as f32 * 8.0, 0.0, 0, [1.0; 4])
        })
        .collect();
    assert!(!has_compact_lcd_candidate(&rotated_lcd));
}

#[test]
fn pack_from_with_lcd_matches_fresh_across_allow_lcd_flips_and_fade_edits() {
    let clip = [0.0, 0.0, 200.0, 120.0];
    let fade1 = pack_fade([12.0, 0.0, 12.0, 0.0], clip, clip);
    let fade2 = pack_fade([0.0, -8.0, 0.0, -8.0], clip, clip);

    let mut scene = Vec::new();
    for i in 0..10 {
        scene.push(Instance { clip, fade: fade1, ..gray_glyph(i as f32 * 8.0, 0.0, 0, [1.0; 4]) });
    }
    scene.push(rect_inst(0.0));
    for i in 0..12 {
        scene.push(Instance { clip, fade: fade1, ..lcd_atlas_glyph(i as f32 * 8.0, 16.0, 0, [0.9; 4]) });
    }

    let mut plan = CompactGlyphPlan::default();
    plan.pack_with_lcd(&scene, false);
    assert_eq!(plan.runs.len(), 1);
    assert!(!plan.has_lcd_runs());

    // Flip `allow_lcd`: `false -> true` must invalidate prefix retention and pack the LCD run.
    let retained_flip_on = plan.pack_from_with_lcd(&scene, scene.len(), true);
    assert_eq!(retained_flip_on, 0);
    assert_eq!(plan.runs.len(), 2);
    assert!(plan.has_lcd_runs());
    assert!(!plan.runs[0].is_lcd && plan.runs[1].is_lcd);

    // Edit fade inside run 1 while `allow_lcd` stays `true`: retains run 0's 10 gray glyphs!
    let mut edited = scene.clone();
    for g in &mut edited[11..23] {
        g.fade = fade2;
    }
    let retained_edit = plan.pack_from_with_lcd(&edited, 11, true);
    assert_eq!(retained_edit, 22);
    let mut fresh = CompactGlyphPlan::default();
    fresh.pack_with_lcd(&edited, true);
    assert_eq!(plan.runs, fresh.runs);
    assert_eq!(plan.glyphs, fresh.glyphs);
    assert_eq!(plan.styles, fresh.styles);

    // Flip `allow_lcd`: `true -> false` drops the LCD run cleanly.
    let retained_flip_off = plan.pack_from_with_lcd(&edited, edited.len(), false);
    assert_eq!(retained_flip_off, 0);
    assert_eq!(plan.runs.len(), 1);
    assert!(!plan.has_lcd_runs());
    fresh.pack_with_lcd(&edited, false);
    assert_eq!(plan.runs, fresh.runs);
}

#[test]
fn run_kind_and_draw_segment_separate_lcd_atlas_from_outline_and_propagate_is_lcd() {
    let atlas_lcd = lcd_atlas_glyph(0.0, 0.0, 0, [1.0; 4]);
    let outline_rgb = outline_glyph(0.0, shader_consts::OUTLINE_MODE_RGB as f32);
    let outline_bgr = outline_glyph(0.0, shader_consts::OUTLINE_MODE_BGR as f32);
    let neg_gamma_lcd = Instance { params: [0.0, KIND_GLYPH, 0.0, -1.0], ..atlas_lcd };

    assert_eq!(RunKind::of(&atlas_lcd), RunKind::LcdGlyph);
    assert_eq!(RunKind::of(&outline_rgb), RunKind::LcdOutlineGlyph);
    assert_eq!(RunKind::of(&outline_bgr), RunKind::LcdOutlineGlyph);
    assert_eq!(RunKind::of(&neg_gamma_lcd), RunKind::LcdOutlineGlyph);

    let mut mask = [false; variant::PINNED_SLOTS];
    mask[variant::PINNED_SLOT_GLYPH] = true;
    for k in [RunKind::LcdGlyph, RunKind::LcdOutlineGlyph] {
        assert_eq!(k.pipeline(mask, true), RunPipeline::Lcd);
        assert_eq!(k.pipeline(mask, false), RunPipeline::PinnedGlyph);
        assert_eq!(k.pipeline([false; variant::PINNED_SLOTS], false), RunPipeline::General);
    }

    let runs = [
        CompactGlyphRun { wide_start: 0, wide_end: 10, compact_start: 0, style_block: 0, page: 0, is_lcd: false, unfaded: true },
        CompactGlyphRun { wide_start: 10, wide_end: 22, compact_start: 10, style_block: 0, page: 0, is_lcd: true, unfaded: false },
    ];
    let mut segs = Vec::new();
    for_each_draw_segment(4..18, &runs, |s| segs.push(s));
    assert_eq!(
        segs,
        vec![
            DrawSegment::Compact { wide: 4..10, compact: 4..10, style_block: 0, is_lcd: false, unfaded: true },
            DrawSegment::Compact { wide: 10..18, compact: 10..18, style_block: 0, is_lcd: true, unfaded: false },
        ],
    );
}

#[test]
fn compact_sync_basis_prevents_redundant_repacks_and_resyncs_on_lcd_transitions() {
    let mut plan = CompactGlyphPlan::default();
    assert_eq!(plan.sync_basis(), CompactSyncBasis::Unset);
    assert!(!plan.matches_sync_basis(false, false));
    assert!(!plan.matches_sync_basis(true, false));

    // Gray-only or short-LCD frame evaluated under `effective_lcd == true` with `Unbuilt` LCD
    // pipeline records `(true, false)` so unchanged frames bypass repacking.
    plan.note_sync_basis(true, false);
    assert!(plan.matches_sync_basis(true, false));
    // Flipping `effective_lcd` (`true -> false`) or building LCD pipeline (`false -> true`)
    // immediately invalidates the sync basis so the next frame resyncs.
    assert!(!plan.matches_sync_basis(false, false));
    assert!(!plan.matches_sync_basis(true, true));

    // Clearing or forgetting resets back to `Unset`.
    plan.clear();
    assert_eq!(plan.sync_basis(), CompactSyncBasis::Unset);
    assert!(!plan.matches_sync_basis(true, false));
}

#[test]
fn planner_packs_three_page_lcd_runs_and_copy_src_enables_webgpu_only() {
    let mut scene = Vec::new();
    for page in 0..3u32 {
        for i in 0..MIN_COMPACT_GLYPH_RUN {
            scene.push(lcd_atlas_glyph(i as f32 * 8.0, page as f32 * 20.0, page, [0.9, 0.92, 0.95, 1.0]));
        }
    }
    let mut plan = CompactGlyphPlan::default();
    plan.pack_with_lcd(&scene, true);
    assert_eq!(plan.runs.len(), 3, "three LCD atlas pages must pack into three compact runs");
    for (p, run) in plan.runs.iter().enumerate() {
        assert_eq!(run.page, p as u32);
        assert!(run.is_lcd);
        assert_eq!(run.len(), MIN_COMPACT_GLYPH_RUN as u32);
    }
    assert!(
        crate::fill::backend_atlas_copy_src(rune_gpu::Backend::BrowserWebGpu),
        "WebGPU must enable COPY_SRC for GPU-to-GPU glyph atlas page growth",
    );
    #[cfg(target_arch = "wasm32")]
    assert!(
        !crate::fill::backend_atlas_copy_src(rune_gpu::Backend::Gl),
        "WebGL2 must keep COPY_SRC disabled",
    );
    #[cfg(target_vendor = "apple")]
    assert!(
        !crate::fill::backend_atlas_copy_src(rune_gpu::Backend::Metal),
        "Apple Metal must keep COPY_SRC disabled for MTLStorageMode::Shared",
    );
}

#[test]
fn unfaded_run_tracking_and_standalone_wgsl_validation() {
    let clip = [0.0, 0.0, 200.0, 120.0];
    let fade = pack_fade([10.0, 0.0, 10.0, 0.0], clip, clip);

    // Plain unfaded gray + plain unfaded LCD + mixed-fade gray + mixed-fade LCD.
    let mut scene = Vec::new();
    for i in 0..10 {
        scene.push(gray_glyph(i as f32 * 8.0, 0.0, 0, [1.0; 4]));
    }
    scene.push(rect_inst(0.0));
    for i in 0..10 {
        scene.push(lcd_atlas_glyph(i as f32 * 8.0, 16.0, 0, [1.0; 4]));
    }
    scene.push(rect_inst(16.0));
    for i in 0..10 {
        let mut g = gray_glyph(i as f32 * 8.0, 32.0, 0, [1.0; 4]);
        if i == 9 {
            g.clip = clip;
            g.fade = fade;
        }
        scene.push(g);
    }
    scene.push(rect_inst(32.0));
    for i in 0..10 {
        let mut g = lcd_atlas_glyph(i as f32 * 8.0, 48.0, 0, [1.0; 4]);
        if i == 0 {
            g.clip = clip;
            g.fade = fade;
        }
        scene.push(g);
    }

    let mut plan = CompactGlyphPlan::default();
    plan.pack_with_lcd(&scene, true);
    assert_eq!(plan.runs.len(), 4);
    assert!(plan.runs[0].unfaded && !plan.runs[0].is_lcd, "plain gray run must be unfaded");
    assert!(plan.runs[1].unfaded && plan.runs[1].is_lcd, "plain LCD run must be unfaded");
    assert!(!plan.runs[2].unfaded && !plan.runs[2].is_lcd, "any faded glyph must clear unfaded on gray run");
    assert!(!plan.runs[3].unfaded && plan.runs[3].is_lcd, "any faded glyph must clear unfaded on LCD run");

    // Incremental pack_from_with_lcd flipping one glyph to unfaded must match fresh pack bit-for-bit.
    let mut edited = scene.clone();
    edited[22 + 9].fade = [0; 4];
    let retained = plan.pack_from_with_lcd(&edited, 22 + 9, true);
    assert_eq!(retained, 30, "first two runs stay retained and run 2 re-styles in place");
    let mut fresh = CompactGlyphPlan::default();
    fresh.pack_with_lcd(&edited, true);
    assert_eq!(plan.runs, fresh.runs);
    assert!(plan.runs[2].unfaded, "cleared fade must flip run back to unfaded");

    // Standalone unfaded WGSL shaders must omit clip_alpha_stops and fade varying, and validate via rune_wgsl.
    let gray_src = crate::uber_wgsl::glyph_compact_unfaded();
    assert!(!gray_src.contains("fn clip_alpha_stops"), "unfaded gray shader must omit clip.wgsl");
    #[cfg(all(feature = "wgsl-compiler", not(target_arch = "wasm32")))]
    {
        let gray_mod = rune_wgsl::parse_and_validate(gray_src).expect("validate glyph_compact_unfaded");
        assert!(!gray_mod.has_function("clip_alpha_stops"));
    }

    let lcd_src = crate::uber_wgsl::glyph_compact_lcd_unfaded();
    assert!(!lcd_src.contains("fn clip_alpha_stops"), "unfaded LCD shader must omit clip.wgsl");
    #[cfg(all(feature = "wgsl-compiler", not(target_arch = "wasm32")))]
    {
        let lcd_mod = rune_wgsl::parse_and_validate_with_caps(
            lcd_src,
            rune_wgsl::WgslCapabilities::DUAL_SOURCE_BLENDING,
        )
        .expect("validate glyph_compact_lcd_unfaded");
        assert!(!lcd_mod.has_function("clip_alpha_stops"));
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn test_adapter_device_and_queue() -> Option<(rune_gpu::Adapter, rune_gpu::Device, rune_gpu::Queue)> {
    let request = |adapter: rune_gpu::Adapter| {
        let required_features = adapter.features() & rune_gpu::Features::DUAL_SOURCE_BLENDING;
        let desc = rune_gpu::DeviceDescriptor { required_features, ..Default::default() };
        let (device, queue) = rune_core::task::block_on(adapter.request_device(&desc)).ok()?;
        Some((adapter, device, queue))
    };
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(adapter) = rune_core::task::block_on(
        instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
    ) && let Some(triple) = request(adapter)
    {
        return Some(triple);
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = rune_gpu::Backends::NOOP;
        descriptor.backend_options.noop.enable = true;
        let instance = rune_gpu::Instance::new(descriptor);
        let adapter = rune_core::task::block_on(
            instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
        )
        .ok()?;
        request(adapter)
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn activate_compact_gray(
    renderer: &mut crate::Renderer,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    atlas: &mut rune_text::Atlas,
    instances: &[Instance],
) {
    renderer.note_first_frame_submitted();
    renderer.prepare_ui(device, queue, atlas, instances, (128, 64));
    if renderer.compact_glyphs.is_building() {
        renderer.wait_compact_glyphs();
        renderer.prepare_ui(device, queue, atlas, instances, (128, 64));
    }
    renderer.submit_uploads();
    assert!(renderer.compact_glyphs.is_active(), "compact gray stream must be active");
}

#[cfg(not(target_arch = "wasm32"))]
fn seed_active_lcd_skipped(
    renderer: &mut crate::Renderer,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    instances: &[Instance],
) -> Vec<std::ops::Range<u32>> {
    let staging = renderer.uploads.staging(device, queue);
    let cg = renderer.compact_glyphs.active_mut().expect("active compact glyphs");
    cg.plan.pack_with_lcd(instances, true);
    assert!(cg.plan.has_lcd_runs());
    let (uploaded, _) = cg.upload_delta_from(device, &staging, 0);
    assert!(uploaded > 0);
    cg.wide_skipped = cg.plan.runs.iter().map(|r| r.wide_range()).collect();
    assert!(cg.ensure_lcd_gray_fallback(
        device,
        renderer.uber_key,
        &renderer.bind_layout,
        renderer.format,
    ));
    cg.wide_skipped.clone()
}

#[cfg(not(target_arch = "wasm32"))]
fn draw_primary_and_extra(
    renderer: &crate::Renderer,
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
    extra_fmt: rune_gpu::TextureFormat,
    count: u32,
) {
    let target_primary = crate::Offscreen::with_format(device, 128, 64, renderer.format());
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target_primary.view, [0.0, 0.0, 0.0, 1.0]);
    renderer.submit(queue, enc);

    let target_extra = crate::Offscreen::with_format(device, 128, 64, extra_fmt);
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc);
    {
        let mut pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &target_extra.view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(rune_gpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        renderer.draw_range(&mut pass, extra_fmt, 0..count);
    }
    renderer.submit(queue, enc);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn rebind_for_windfoil_with_active_lcd_wide_skipped_builds_lcd_gray_fallbacks_and_draws_cleanly() {
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    use super::{
        CompactGlyphBuilding, CompactLifecycleEvent, pipeline, supports_compact_glyphs,
    };
    use crate::{OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Renderer, pipelines::cache::DevicePipelineGuard};

    let Some((adapter, device, queue)) = test_adapter_device_and_queue() else { return };
    if !supports_compact_glyphs(&device) { return; }
    let _guard = DevicePipelineGuard::register(&adapter, &device);
    let extra_fmt = OFFSCREEN_FORMAT_LINEAR;
    let mut instances = Vec::with_capacity(24);
    for i in 0..12 { instances.push(gray_glyph(i as f32 * 8.0, 0.0, 0, [1.0; 4])); }
    for i in 0..12 { instances.push(lcd_atlas_glyph(i as f32 * 8.0, 16.0, 0, [1.0; 4])); }
    let mut atlas = rune_text::Atlas::new();

    // 1. Cold Windfoil cache: synchronous rebuild populates lcd_gray for primary + extra.
    let mut r_cold = Renderer::new_classic(&device, OFFSCREEN_FORMAT);
    r_cold.add_format(&device, extra_fmt);
    activate_compact_gray(&mut r_cold, &device, &queue, &mut atlas, &instances);
    let skipped = seed_active_lcd_skipped(&mut r_cold, &device, &queue, &instances);
    assert_eq!(skipped, vec![0..12, 12..24]);
    assert!(r_cold.select(&device, variant::Event::OutlinesWanted));
    assert!(r_cold.compact_glyphs.is_active());
    let cg_cold = r_cold.compact_glyphs.active().expect("active after cold rebind");
    assert_eq!(cg_cold.wide_skipped, skipped);
    assert!(cg_cold.plan.has_lcd_runs());
    assert!(cg_cold.lcd_gray_pipeline_for(r_cold.format()).is_some());
    assert!(cg_cold.lcd_gray_pipeline_for(extra_fmt).is_some());
    draw_primary_and_extra(&r_cold, &device, &queue, extra_fmt, instances.len() as u32);

    // 2. Partial cache miss (gray cached, lcd_gray missing on extra) returns false without clobbering.
    let third_fmt = rune_gpu::TextureFormat::Bgra8Unorm;
    let mut r_miss = Renderer::new_classic(&device, OFFSCREEN_FORMAT);
    r_miss.add_format(&device, extra_fmt);
    r_miss.add_format(&device, third_fmt);
    activate_compact_gray(&mut r_miss, &device, &queue, &mut atlas, &instances);
    let _ = seed_active_lcd_skipped(&mut r_miss, &device, &queue, &instances);
    let mut wf_base = pipeline::get_or_build_base(&device, r_cold.uber_key, &r_cold.bind_layout);
    assert!(pipeline::get_or_build_pipeline(&device, r_cold.uber_key, &mut wf_base, third_fmt).is_some());
    let cg_miss = r_miss.compact_glyphs.active_mut().expect("active before miss");
    let before_len = cg_miss.lcd_gray_pipelines.len();
    let before_ptr = std::ptr::from_ref(cg_miss.lcd_gray_pipeline_for(OFFSCREEN_FORMAT).expect("classic fallback")).addr();
    assert!(!cg_miss.try_rebind_cached(&device, r_cold.uber_key, &r_cold.bind_layout, OFFSCREEN_FORMAT, &r_miss.extra, false));
    assert_eq!(cg_miss.lcd_gray_pipelines.len(), before_len);
    assert_eq!(std::ptr::from_ref(cg_miss.lcd_gray_pipeline_for(OFFSCREEN_FORMAT).expect("preserved")).addr(), before_ptr);

    // 3. Warm Windfoil cache (from ActiveBuilding): hits cache, retires stale worker, keeps fallbacks.
    if crate::pipelines::cache::for_device(&device).is_some() {
        assert!(pipeline::try_get_cached_lcd_gray_pipeline(&device, r_cold.uber_key, OFFSCREEN_FORMAT).is_some());
        assert!(pipeline::try_get_cached_lcd_gray_pipeline(&device, r_cold.uber_key, extra_fmt).is_some());
    }
    let mut r_warm = Renderer::new_classic(&device, OFFSCREEN_FORMAT);
    r_warm.add_format(&device, extra_fmt);
    activate_compact_gray(&mut r_warm, &device, &queue, &mut atlas, &instances);
    let _ = seed_active_lcd_skipped(&mut r_warm, &device, &queue, &instances);
    let cancel = Arc::new(AtomicBool::new(false));
    let stub = Box::new(CompactGlyphBuilding::test_stub(CompactGlyphPlan::default(), Arc::clone(&cancel)));
    assert!(r_warm.compact_glyphs.step(CompactLifecycleEvent::FormatBuildStarted(stub)).is_empty());
    assert!(r_warm.select(&device, variant::Event::OutlinesWanted));
    assert!(cancel.load(Ordering::Acquire));
    assert!(r_warm.compact_glyphs.is_active());
    let cg_warm = r_warm.compact_glyphs.active().expect("active after warm rebind");
    assert_eq!(cg_warm.wide_skipped, skipped);
    assert!(cg_warm.lcd_gray_pipeline_for(r_warm.format()).is_some());
    assert!(cg_warm.lcd_gray_pipeline_for(extra_fmt).is_some());
    draw_primary_and_extra(&r_warm, &device, &queue, extra_fmt, instances.len() as u32);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn uncached_windfoil_select_with_gray_wide_skipped_rebuilds_synchronously_preserving_skipped() {
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    use super::{
        CompactGlyphBuilding, CompactGlyphState, CompactLifecycleEvent, supports_compact_glyphs,
    };
    use crate::{OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Renderer};

    let Some((_adapter, device, queue)) = test_adapter_device_and_queue() else { return };
    if !supports_compact_glyphs(&device) { return; }
    let gray: Vec<Instance> = (0..12).map(|i| gray_glyph(i as f32 * 8.0, 0.0, 0, [1.0; 4])).collect();
    let mut atlas = rune_text::Atlas::new();

    // Active with non-empty wide_skipped (no DevicePipelineGuard -> guaranteed cache miss).
    let mut r = Renderer::new_classic(&device, OFFSCREEN_FORMAT);
    r.add_format(&device, OFFSCREEN_FORMAT_LINEAR);
    activate_compact_gray(&mut r, &device, &queue, &mut atlas, &gray);
    let (vb_before, sb_before) = {
        let cg = r.compact_glyphs.active().expect("active");
        assert_eq!(cg.wide_skipped, vec![0..12]);
        (cg.vertex_buffer.buffer().clone(), cg.style_buffer.clone_handle())
    };
    assert!(r.select(&device, variant::Event::OutlinesWanted));
    assert!(r.compact_glyphs.is_active(), "uncached rebind with wide_skipped must stay Active");
    let cg = r.compact_glyphs.active().expect("active after rebuild");
    assert_eq!(cg.wide_skipped, vec![0..12]);
    assert_eq!(*cg.vertex_buffer.buffer(), vb_before);
    assert_eq!(*cg.style_buffer, sb_before);
    draw_primary_and_extra(&r, &device, &queue, OFFSCREEN_FORMAT_LINEAR, gray.len() as u32);

    // ActiveBuilding with non-empty wide_skipped rebuilds synchronously and cancels stale worker.
    let mut r2 = Renderer::new_classic(&device, OFFSCREEN_FORMAT);
    r2.add_format(&device, OFFSCREEN_FORMAT_LINEAR);
    activate_compact_gray(&mut r2, &device, &queue, &mut atlas, &gray);
    let cancel = Arc::new(AtomicBool::new(false));
    let stub = Box::new(CompactGlyphBuilding::test_stub(CompactGlyphPlan::default(), Arc::clone(&cancel)));
    assert!(r2.compact_glyphs.step(CompactLifecycleEvent::FormatBuildStarted(stub)).is_empty());
    assert!(r2.select(&device, variant::Event::OutlinesWanted));
    assert!(cancel.load(Ordering::Acquire));
    assert!(r2.compact_glyphs.is_active());
    assert_eq!(r2.compact_glyphs.active().expect("active").wide_skipped, vec![0..12]);
    draw_primary_and_extra(&r2, &device, &queue, OFFSCREEN_FORMAT_LINEAR, gray.len() as u32);

    // Empty wide_skipped stays off-thread in Building.
    let mut r3 = Renderer::new_classic(&device, OFFSCREEN_FORMAT);
    activate_compact_gray(&mut r3, &device, &queue, &mut atlas, &gray);
    r3.prepare_ui(&device, &queue, &mut atlas, &[], (128, 64));
    assert!(r3.select(&device, variant::Event::OutlinesWanted));
    assert!(matches!(r3.compact_glyphs, CompactGlyphState::Building(_)));
    r3.wait_compact_glyphs();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn native_lcd_background_build_keeps_active_gray_compact_buffers_and_zero_wide_repair() {
    use super::{CompactGlyphState, supports_compact_lcd_glyphs};
    use crate::{OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Renderer};

    let Some((_adapter, device, queue)) = test_adapter_device_and_queue() else { return };
    if !supports_compact_lcd_glyphs(&device) { return; }
    let mut instances = Vec::with_capacity(24);
    for i in 0..12 { instances.push(gray_glyph(i as f32 * 8.0, 0.0, 0, [1.0; 4])); }
    for i in 0..12 { instances.push(lcd_atlas_glyph(i as f32 * 8.0, 16.0, 0, [1.0; 4])); }

    let mut r = Renderer::new(&device, OFFSCREEN_FORMAT);
    let _ = r.select(&device, variant::Event::OutlinesWanted);
    r.set_glyph_pack_telemetry(true);
    let mut atlas = rune_text::Atlas::new();
    atlas.lcd = false;
    atlas.lcd_wanted = true;
    r.note_first_frame_submitted();
    r.prepare_ui(&device, &queue, &mut atlas, &instances, (128, 64));
    r.wait_lcd();
    r.wait_compact_glyphs();
    r.prepare_ui(&device, &queue, &mut atlas, &instances, (128, 64));
    if r.compact_glyphs.is_building() {
        r.wait_compact_glyphs();
        r.prepare_ui(&device, &queue, &mut atlas, &instances, (128, 64));
    }
    r.submit_uploads();
    if r.lcd.uber().is_none() { return; }
    assert!(!r.lcd_frame && r.compact_glyphs.is_active());
    let (vb_before, sb_before) = {
        let cg = r.compact_glyphs.active().expect("active gray");
        assert_eq!(cg.wide_skipped, vec![0..12]);
        assert!(cg.lcd_needs_build(true));
        (cg.vertex_buffer.buffer().clone(), cg.style_buffer.clone_handle())
    };

    // Enabling atlas.lcd starts the native LCD build without dropping gray buffers or repairing wide.
    atlas.lcd = true;
    let _ = r.take_glyph_pack_stats();
    r.prepare_ui(&device, &queue, &mut atlas, &instances, (128, 64));
    let start_stats = r.take_glyph_pack_stats();
    assert!(matches!(r.compact_glyphs, CompactGlyphState::ActiveBuilding { .. }));
    assert_eq!(start_stats.actual_upload_instances, 0);
    assert_eq!(start_stats.compact_upload_glyphs, 0);
    {
        let cg = r.compact_glyphs.active().expect("active while building LCD");
        assert_eq!(cg.wide_skipped, vec![0..12]);
        assert_eq!(*cg.vertex_buffer.buffer(), vb_before);
        assert_eq!(*cg.style_buffer, sb_before);
    }
    r.submit_uploads();

    // Editing one gray glyph keeps buffers alive, uploads tight 24 B delta if still Pending, 0 wide repair.
    instances[5].rect[0] += 1.0;
    let _ = r.take_glyph_pack_stats();
    r.prepare_ui(&device, &queue, &mut atlas, &instances, (128, 64));
    let edit_stats = r.take_glyph_pack_stats();
    assert!(!matches!(r.compact_glyphs, CompactGlyphState::Building(_)));
    assert_eq!(edit_stats.actual_upload_instances, 0);
    {
        let cg = r.compact_glyphs.active().expect("still active");
        assert_eq!(*cg.vertex_buffer.buffer(), vb_before);
        assert_eq!(*cg.style_buffer, sb_before);
        if r.compact_glyphs.is_building() {
            assert_eq!(edit_stats.compact_upload_glyphs, 1);
            assert_eq!(edit_stats.compact_style_upload_bytes, 0);
            assert_eq!(cg.wide_skipped, vec![0..12]);
            assert!(!cg.plan.has_lcd_runs());
        }
    }

    if r.compact_glyphs.is_building() {
        r.wait_compact_glyphs();
        let _ = r.take_glyph_pack_stats();
        r.prepare_ui(&device, &queue, &mut atlas, &instances, (128, 64));
        assert_eq!(r.take_glyph_pack_stats().actual_upload_instances, 0);
    }
    assert!(r.compact_glyphs.is_active());
    let cg = r.compact_glyphs.active().expect("active after LCD build");
    assert_eq!(*cg.vertex_buffer.buffer(), vb_before);
    assert_eq!(*cg.style_buffer, sb_before);
    if cg.can_draw_lcd(OFFSCREEN_FORMAT) {
        assert!(cg.plan.has_lcd_runs());
        assert_eq!(cg.wide_skipped, vec![0..12, 12..24]);
    } else {
        assert_eq!(cg.wide_skipped, vec![0..12]);
    }
    assert!(cg.has_all_gray_formats(OFFSCREEN_FORMAT, &r.extra));
    r.add_layer_target_format(&device, OFFSCREEN_FORMAT_LINEAR);
    assert!(!r.compact_glyphs.active().expect("active").has_all_gray_formats(OFFSCREEN_FORMAT, &r.extra));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn failed_windfoil_rebind_guards_orphaned_wide_skipped_until_next_prepare() {
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    use super::{
        CompactGlyphBuilding, CompactGlyphGpu, CompactLifecycleEvent, supports_compact_glyphs,
    };
    use crate::{OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Renderer};

    let Some((_adapter, device, queue)) = test_adapter_device_and_queue() else { return };
    if !supports_compact_glyphs(&device) { return; }
    let extra_fmt = OFFSCREEN_FORMAT_LINEAR;
    let mut instances: Vec<Instance> = (0..12).map(|i| gray_glyph(i as f32 * 8.0, 0.0, 0, [1.0; 4])).collect();
    instances.push(rect_inst(100.0));
    let mut atlas = rune_text::Atlas::new();

    // Active: refused sync rebuild transitions to Unsupported without exposing unwritten wide slots.
    let mut r = Renderer::new_classic(&device, OFFSCREEN_FORMAT);
    r.add_format(&device, extra_fmt);
    r.set_glyph_pack_telemetry(true);
    activate_compact_gray(&mut r, &device, &queue, &mut atlas, &instances);
    assert_eq!(r.compact_glyphs.active().expect("active").wide_skipped, vec![0..12]);
    let adopted = CompactGlyphGpu::with_rebuild_for_uber_refused(true, || {
        r.select(&device, variant::Event::OutlinesWanted)
    });
    assert!(adopted);
    assert!(r.compact_glyphs.is_unsupported() && r.compact_glyphs.active().is_none());
    assert_eq!(r.uploads.orphaned_wide_skipped, vec![0..12]);
    let _ = r.take_glyph_pack_stats();
    draw_primary_and_extra(&r, &device, &queue, extra_fmt, instances.len() as u32);
    let guarded = r.take_glyph_pack_stats();
    assert_eq!(guarded.emitted_instances, 2, "only the 1 rect per pass may draw while 0..12 is orphaned");
    assert_eq!(guarded.unmeasured_shadow_absent_glyphs, 0);
    assert_eq!(guarded.emitted_glyph_instances, 0);
    assert_eq!(guarded.compact_drawn_glyphs, 0);

    // Next prepare refills wide instances from Baseline::Empty and clears the orphan guard.
    r.prepare_ui(&device, &queue, &mut atlas, &instances, (128, 64));
    assert!(r.uploads.orphaned_wide_skipped.is_empty());
    assert!(r.compact_glyphs.is_unsupported());
    let _ = r.take_glyph_pack_stats();
    draw_primary_and_extra(&r, &device, &queue, extra_fmt, instances.len() as u32);
    let repaired = r.take_glyph_pack_stats();
    assert_eq!(repaired.emitted_instances, 26);
    assert_eq!(repaired.emitted_glyph_instances, 24);
    assert_eq!(repaired.compact_drawn_glyphs, 0);

    // ActiveBuilding: refused sync rebuild also retires the stale worker and guards 0..12.
    let mut r2 = Renderer::new_classic(&device, OFFSCREEN_FORMAT);
    r2.add_format(&device, extra_fmt);
    r2.set_glyph_pack_telemetry(true);
    activate_compact_gray(&mut r2, &device, &queue, &mut atlas, &instances);
    let cancel = Arc::new(AtomicBool::new(false));
    let stub = Box::new(CompactGlyphBuilding::test_stub(CompactGlyphPlan::default(), Arc::clone(&cancel)));
    assert!(r2.compact_glyphs.step(CompactLifecycleEvent::FormatBuildStarted(stub)).is_empty());
    assert!(CompactGlyphGpu::with_rebuild_for_uber_refused(true, || {
        r2.select(&device, variant::Event::OutlinesWanted)
    }));
    assert!(cancel.load(Ordering::Acquire));
    assert!(r2.compact_glyphs.is_unsupported() && r2.compact_glyphs.active().is_none());
    assert_eq!(r2.uploads.orphaned_wide_skipped, vec![0..12]);
    let _ = r2.take_glyph_pack_stats();
    draw_primary_and_extra(&r2, &device, &queue, extra_fmt, instances.len() as u32);
    let guarded2 = r2.take_glyph_pack_stats();
    assert_eq!(guarded2.emitted_instances, 2);
    assert_eq!(guarded2.unmeasured_shadow_absent_glyphs, 0);
}
