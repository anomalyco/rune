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
    assert_eq!(retained_edit, 10);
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
    assert_eq!(retained, 20, "first two runs stay retained");
    let mut fresh = CompactGlyphPlan::default();
    fresh.pack_with_lcd(&edited, true);
    assert_eq!(plan.runs, fresh.runs);
    assert!(plan.runs[2].unfaded, "cleared fade must flip run back to unfaded");

    // Standalone unfaded WGSL shaders must omit clip_alpha_stops and fade varying, and validate via Naga.
    let gray_src = crate::uber_wgsl::glyph_compact_unfaded();
    assert!(!gray_src.contains("fn clip_alpha_stops"), "unfaded gray shader must omit clip.wgsl");
    let gray_mod = naga::front::wgsl::parse_str(gray_src).expect("parse glyph_compact_unfaded");
    assert!(!gray_mod.functions.iter().any(|(_, f)| f.name.as_deref() == Some("clip_alpha_stops")));
    naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::default(),
    )
    .validate(&gray_mod)
    .expect("validate glyph_compact_unfaded");

    let lcd_src = crate::uber_wgsl::glyph_compact_lcd_unfaded();
    assert!(!lcd_src.contains("fn clip_alpha_stops"), "unfaded LCD shader must omit clip.wgsl");
    let lcd_mod = naga::front::wgsl::parse_str(lcd_src).expect("parse glyph_compact_lcd_unfaded");
    assert!(!lcd_mod.functions.iter().any(|(_, f)| f.name.as_deref() == Some("clip_alpha_stops")));
    naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::DUAL_SOURCE_BLENDING,
    )
    .validate(&lcd_mod)
    .expect("validate glyph_compact_lcd_unfaded");
}
