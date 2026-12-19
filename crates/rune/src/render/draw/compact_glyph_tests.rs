//! Unit and 0-LSB GPU pixel-parity tests for Phase 2's `24 B` compact gray-glyph stream
//! (`128 B -> 24 B` per glyph, `-81.25%`).

use bytemuck::Zeroable as _;

use super::classify::{
    COMPACT_GLYPH_BYTES, COMPACT_MAX_STYLES, COMPACT_STYLE_ENTRY_BYTES, GlyphInstanceClass,
    classify_glyph_instance,
};
use super::compact_glyph::{
    COMPACT_GLYPH_VERTEX_ATTRS, COMPACT_STYLE_BLOCK_BYTES, CompactGlyphInstance, CompactGlyphPlan,
    CompactGlyphRun, CompactGlyphState, CompactGlyphStyle, CompactGpuSync, CompactSyncEffect,
    CompactSyncEvent, DrawSegment, MIN_COMPACT_GLYPH_RUN, compact_glyph_vertex_layout,
    for_each_draw_segment, for_each_excluding, for_each_repair_range, has_compact_glyph_candidate,
};
use crate::render::{
    ClipCurve, Instance, KIND_GLYPH, KIND_IMAGE, KIND_RECT, LayerSpec, NO_CLIP, pack_fade,
    shader_consts,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::render::{
    Gpu, GpuResourceKind, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer,
    ResourceOwner,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::text::ATLAS_SIZE;

fn gray_glyph(x: f32, y: f32, w: f32, h: f32, uv_x: f32, uv_y: f32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill,
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [uv_x, uv_y, 0.0, 0.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn rect_inst(x: f32, y: f32, w: f32, h: f32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn lcd_atlas_glyph(x: f32, y: f32) -> Instance {
    Instance {
        radii: [1.0, 0.0, 0.0, 0.0],
        ..gray_glyph(x, y, 8.0, 12.0, 0.0, 0.0, [1.0; 4])
    }
}

#[test]
fn compact_glyph_abi_size_alignment_and_vertex_layout() {
    assert_eq!(std::mem::size_of::<CompactGlyphInstance>(), 24);
    assert_eq!(std::mem::size_of::<CompactGlyphInstance>() as u64, COMPACT_GLYPH_BYTES);
    assert_eq!(std::mem::align_of::<CompactGlyphInstance>(), 4);
    assert_eq!(std::mem::offset_of!(CompactGlyphInstance, rect), 0);
    assert_eq!(std::mem::offset_of!(CompactGlyphInstance, uv_origin), 16);
    assert_eq!(std::mem::offset_of!(CompactGlyphInstance, style_index), 20);

    assert_eq!(std::mem::size_of::<CompactGlyphStyle>(), 64);
    assert_eq!(std::mem::size_of::<CompactGlyphStyle>() as u64, COMPACT_STYLE_ENTRY_BYTES);
    assert_eq!(std::mem::align_of::<CompactGlyphStyle>(), 4);
    assert_eq!(std::mem::offset_of!(CompactGlyphStyle, fill), 0);
    assert_eq!(std::mem::offset_of!(CompactGlyphStyle, clip), 16);
    assert_eq!(std::mem::offset_of!(CompactGlyphStyle, fade), 32);
    assert_eq!(std::mem::offset_of!(CompactGlyphStyle, gamma_and_pad), 48);

    // WebGL2 / GLES 3.0 `MAX_UNIFORM_BLOCK_SIZE` minimum is 16 KiB; 64 * 64 B = 4 KiB fits 4x under.
    assert_eq!(COMPACT_STYLE_BLOCK_BYTES, 4096);
    assert!(COMPACT_STYLE_BLOCK_BYTES <= 16_384);

    let layout = compact_glyph_vertex_layout();
    assert_eq!(layout.array_stride, 24);
    assert_eq!(layout.step_mode, rune_gpu::VertexStepMode::Instance);
    assert_eq!(layout.attributes.len(), COMPACT_GLYPH_VERTEX_ATTRS.len());
    assert_eq!(
        (layout.attributes[0].shader_location, layout.attributes[0].offset, layout.attributes[0].format),
        (0, 0, rune_gpu::VertexFormat::Float32x4),
    );
    assert_eq!(
        (layout.attributes[1].shader_location, layout.attributes[1].offset, layout.attributes[1].format),
        (1, 16, rune_gpu::VertexFormat::Uint16x2),
    );
    assert_eq!(
        (layout.attributes[2].shader_location, layout.attributes[2].offset, layout.attributes[2].format),
        (2, 20, rune_gpu::VertexFormat::Uint32),
    );

    let g = Instance {
        clip: [1.5, 2.25, 100.5, 80.75],
        params: [0.0, KIND_GLYPH, 0.0, 1.35],
        ..gray_glyph(4.0, 6.0, 10.0, 14.0, 12.0, 20.0, [0.25, 0.5, 0.75, 0.9])
    };
    let GlyphInstanceClass::EligibleGrayGlyph(key) = classify_glyph_instance(&g, Some(0)) else {
        panic!("expected EligibleGrayGlyph");
    };
    let style = CompactGlyphStyle::from_key(key);
    assert_eq!(style.fill.map(f32::to_bits), g.fill.map(f32::to_bits));
    assert_eq!(style.clip.map(f32::to_bits), g.clip.map(f32::to_bits));
    assert_eq!(style.fade, [0; 4]);
    assert_eq!(style.gamma_and_pad[0].to_bits(), g.params[3].to_bits());
}

#[test]
fn compact_gpu_sync_state_machine_transitions_are_explicit() {
    let mut sync = CompactGpuSync::default();
    assert_eq!(sync, CompactGpuSync::Unsynced);
    assert!(!sync.is_synced());

    assert_eq!(sync.step(CompactSyncEvent::UploadedWithShadow), CompactSyncEffect::None);
    assert_eq!(sync, CompactGpuSync::SyncedWithShadow);
    assert!(sync.is_synced());

    assert_eq!(sync.step(CompactSyncEvent::ShadowReleased), CompactSyncEffect::ClearShadow);
    assert_eq!(sync, CompactGpuSync::SyncedIdle);
    assert!(sync.is_synced());

    assert_eq!(sync.step(CompactSyncEvent::ShadowReleased), CompactSyncEffect::ClearShadow);
    assert_eq!(sync, CompactGpuSync::SyncedIdle);

    assert_eq!(sync.step(CompactSyncEvent::BuffersRecreated), CompactSyncEffect::None);
    assert_eq!(sync, CompactGpuSync::Unsynced);
    assert!(!sync.is_synced());

    assert_eq!(sync.step(CompactSyncEvent::UploadedWithShadow), CompactSyncEffect::None);
    assert_eq!(sync.step(CompactSyncEvent::Forgotten), CompactSyncEffect::ClearPlanAndShadow);
    assert_eq!(sync, CompactGpuSync::Unsynced);

    // Unsupported state stays sticky across reset_to_inactive.
    let mut state = CompactGlyphState::Unsupported;
    assert!(!state.reset_to_inactive());
    assert!(state.is_unsupported());
}

#[test]
fn compact_glyph_planner_enforces_threshold_page_layer_and_style_block_splitting() {
    let mut plan = CompactGlyphPlan::default();

    // 1. Below threshold (`MIN_COMPACT_GLYPH_RUN - 1`): stays completely on wide 128 B path.
    let below: Vec<Instance> = (0..MIN_COMPACT_GLYPH_RUN - 1)
        .map(|i| gray_glyph(i as f32 * 8.0, 0.0, 8.0, 12.0, 0.0, 0.0, [1.0; 4]))
        .collect();
    assert!(!has_compact_glyph_candidate(&below));
    plan.pack(&below);
    assert!(plan.is_empty());
    assert_eq!(plan.glyphs.len(), 0);
    assert_eq!(plan.style_blocks, 0);

    // 2. Exact threshold (`MIN_COMPACT_GLYPH_RUN`): packs into 1 run + 1 style entry.
    let at_min: Vec<Instance> = (0..MIN_COMPACT_GLYPH_RUN)
        .map(|i| gray_glyph(i as f32 * 8.0, 0.0, 8.0, 12.0, (i * 8) as f32, 4.0, [1.0; 4]))
        .collect();
    assert!(has_compact_glyph_candidate(&at_min));
    plan.pack(&at_min);
    assert_eq!(plan.runs.len(), 1);
    assert_eq!(
        plan.runs[0],
        CompactGlyphRun {
            wide_start: 0,
            wide_end: MIN_COMPACT_GLYPH_RUN as u32,
            compact_start: 0,
            style_block: 0,
            page: 0,
            is_lcd: false,
            unfaded: true,
        }
    );
    assert_eq!(plan.glyphs.len(), MIN_COMPACT_GLYPH_RUN);
    assert_eq!(plan.styles.len(), 1);
    assert_eq!(plan.style_blocks, 1);

    // 3. Overflowing `COMPACT_MAX_STYLES` (80 distinct colors): block 0 (64) + block 1 (16).
    let over_styles: Vec<Instance> = (0..80)
        .map(|i| {
            gray_glyph(
                i as f32 * 8.0,
                0.0,
                8.0,
                12.0,
                0.0,
                0.0,
                [i as f32 / 80.0, 0.4, 0.8, 1.0],
            )
        })
        .collect();
    plan.pack(&over_styles);
    assert_eq!(plan.runs.len(), 2);
    assert_eq!((plan.runs[0].wide_range(), plan.runs[0].style_block), (0..64, 0));
    assert_eq!((plan.runs[1].wide_range(), plan.runs[1].style_block), (64..80, 1));
    assert_eq!(plan.style_blocks, 2);
    assert_eq!(plan.glyphs.len(), 80);
    assert!(plan.glyphs.iter().all(|g| (g.style_index as usize) < COMPACT_MAX_STYLES));

    // 4. Tail shorter than `MIN_COMPACT_GLYPH_RUN` after a 64-style split stays wide (68 -> 0..64).
    plan.pack(&over_styles[..68]);
    assert_eq!(plan.runs.len(), 1);
    assert_eq!(plan.runs[0].wide_range(), 0..64);
    assert_eq!(plan.style_blocks, 1);

    // 5. Multi-page split + isolated layer exclusion + mixed disqualifiers.
    let mut mixed = Vec::new();
    for i in 0..10 {
        mixed.push(gray_glyph(i as f32 * 8.0, 0.0, 8.0, 12.0, 0.0, 0.0, [1.0; 4]));
    }
    for i in 0..10 {
        mixed.push(Instance {
            params: [0.0, KIND_GLYPH, 1.0, 1.0],
            ..gray_glyph(i as f32 * 8.0, 16.0, 8.0, 12.0, 0.0, 0.0, [1.0; 4])
        });
    }
    mixed.push(lcd_atlas_glyph(0.0, 32.0));
    mixed.push(Instance {
        params: [0.25, KIND_GLYPH, 0.0, 1.0],
        ..gray_glyph(8.0, 32.0, 8.0, 12.0, 0.0, 0.0, [1.0; 4])
    });
    mixed.push(Instance {
        uv: [0.0, 0.0, 8.0, 12.0],
        ..gray_glyph(16.0, 32.0, 8.0, 12.0, 0.0, 0.0, [1.0; 4])
    });
    let clip = [0.0, 0.0, 120.0, 80.0];
    mixed.push(Instance {
        clip,
        fade: pack_fade([8.0, 0.0, 8.0, 0.0], clip, clip),
        ..gray_glyph(24.0, 32.0, 8.0, 12.0, 0.0, 0.0, [1.0; 4])
    });
    let mut rounded = gray_glyph(32.0, 32.0, 8.0, 12.0, 0.0, 0.0, [1.0; 4]);
    rounded.clip = clip;
    rounded.round_clip(4.0, ClipCurve::Circular);
    mixed.push(rounded);
    mixed.push(Instance {
        params: [0.0, KIND_IMAGE, shader_consts::IMAGE_FLAG_PREMULTIPLIED as f32, 1.0],
        uv: [0.0, 0.0, 16.0, 16.0],
        ..rect_inst(40.0, 32.0, 16.0, 16.0, [0.0, 0.0, 0.0, 1.0])
    });
    mixed.push(Instance::begin_layer([0.0, 0.0, 128.0, 64.0], NO_CLIP, LayerSpec::default()));
    for i in 0..12 {
        mixed.push(gray_glyph(i as f32 * 8.0, 48.0, 8.0, 12.0, 0.0, 0.0, [1.0; 4]));
    }
    mixed.push(Instance::end_layer());
    let tail_start = mixed.len() as u32;
    for i in 0..9 {
        mixed.push(gray_glyph(i as f32 * 8.0, 64.0, 8.0, 12.0, 0.0, 0.0, [0.7, 0.8, 1.0, 1.0]));
    }

    plan.pack(&mixed);
    assert_eq!(plan.runs.len(), 3);
    assert_eq!((plan.runs[0].wide_range(), plan.runs[0].page, plan.runs[0].style_block), (0..10, 0, 0));
    assert_eq!((plan.runs[1].wide_range(), plan.runs[1].page, plan.runs[1].style_block), (10..20, 1, 0));
    assert_eq!(
        (plan.runs[2].wide_range(), plan.runs[2].page, plan.runs[2].style_block),
        (tail_start..tail_start + 9, 0, 0),
    );
    assert_eq!(plan.style_blocks, 1);
    assert_eq!(plan.styles.len(), 2);
}

#[test]
fn draw_segment_partitioning_and_wide_repair_ranges_are_exact() {
    let runs = [
        CompactGlyphRun { wide_start: 10, wide_end: 30, compact_start: 0, style_block: 0, page: 0, is_lcd: false, unfaded: true },
        CompactGlyphRun { wide_start: 40, wide_end: 55, compact_start: 20, style_block: 1, page: 0, is_lcd: true, unfaded: false },
    ];

    let mut segs = Vec::new();
    for_each_draw_segment(0..60, &runs, |s| segs.push(s));
    assert_eq!(
        segs,
        vec![
            DrawSegment::Wide(0..10),
            DrawSegment::Compact { wide: 10..30, compact: 0..20, style_block: 0, is_lcd: false, unfaded: true },
            DrawSegment::Wide(30..40),
            DrawSegment::Compact { wide: 40..55, compact: 20..35, style_block: 1, is_lcd: true, unfaded: false },
            DrawSegment::Wide(55..60),
        ],
    );

    segs.clear();
    for_each_draw_segment(15..45, &runs, |s| segs.push(s));
    assert_eq!(
        segs,
        vec![
            DrawSegment::Compact { wide: 15..30, compact: 5..20, style_block: 0, is_lcd: false, unfaded: true },
            DrawSegment::Wide(30..40),
            DrawSegment::Compact { wide: 40..45, compact: 20..25, style_block: 1, is_lcd: true, unfaded: false },
        ],
    );

    let excluded = [10u32..30, 40..55];
    let mut wide_parts = Vec::new();
    for_each_excluding(5..50, &excluded, |r| wide_parts.push(r));
    assert_eq!(wide_parts, vec![5..10, 30..40]);

    let prev_skipped = [0u32..25, 40..60];
    let new_skipped = [6u32..25];
    let already_flushed = [5usize..6];
    let mut repairs = Vec::new();
    for_each_repair_range(&prev_skipped, &new_skipped, &already_flushed, 50, |r| repairs.push(r));
    assert_eq!(repairs, vec![0..5, 40..50]);
}

#[cfg(not(target_arch = "wasm32"))]
const ICON_A: crate::Icon = crate::Icon {
    name: "compact_a",
    view: 16.0,
    body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"#,
};
#[cfg(not(target_arch = "wasm32"))]
const BIG_A: crate::Icon = crate::Icon {
    name: "compact_big_a",
    view: 16.0,
    body: r#"<rect x="1" y="1" width="14" height="14" fill="currentColor"/>"#,
};
#[cfg(not(target_arch = "wasm32"))]
const BIG_B: crate::Icon = crate::Icon {
    name: "compact_big_b",
    view: 16.0,
    body: r#"<path d="M0 0 L16 0 L8 16 Z" fill="currentColor"/>"#,
};
#[cfg(not(target_arch = "wasm32"))]
const Q0_ICON: crate::Icon = crate::Icon {
    name: "compact_p0_glyph",
    view: 16.0,
    body: r#"<path d="M2 14 L8 2 L14 14 Z" fill="currentColor"/>"#,
};

/// Seeds deterministic grayscale mask patterns onto atlas page 0 (and optional overflow page 1)
/// so pixel-parity tests exercise real `textureLoad(atlas, ...)` texels across multiple pages.
#[cfg(not(target_arch = "wasm32"))]
fn seed_atlas_patterns(text: &mut crate::text::TextSystem, with_page1: bool) -> (u32, u32) {
    text.begin_frame();
    let q0 = text.icon_quad(&ICON_A, 16, [0.0, 0.0]).expect("page 0 icon");
    assert_eq!(q0.atlas_page(), 0);
    let [u0, v0] = q0.atlas_uv();
    if !with_page1 {
        return (u0 as u32, v0 as u32);
    }
    assert!(text.icon_quad(&BIG_A, 1000, [0.0, 0.0]).is_some());
    let q1 = text.icon_quad(&BIG_B, 1042, [0.0, 0.0]).expect("page 1 icon");
    assert_eq!(q1.atlas_page(), 1, "expected overflow glyph on atlas page 1");
    let [u1, v1] = q1.atlas_uv();
    (u1 as u32, v1 as u32)
}

#[cfg(not(target_arch = "wasm32"))]
fn render_pixels(
    gpu: &Gpu,
    renderer: &mut Renderer,
    atlas: &mut crate::text::Atlas,
    target: &Offscreen,
    instances: &[Instance],
    use_ui_prepare: bool,
) -> Vec<u8> {
    let size = (target.width, target.height);
    if use_ui_prepare {
        renderer.prepare_ui(&gpu.device, &gpu.queue, atlas, instances, size);
    } else {
        renderer.prepare(&gpu.device, &gpu.queue, atlas, instances, size);
    }
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.08, 0.10, 0.14, 1.0]);
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    target.read(&gpu.device)
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn compact_gray_glyph_stream_matches_wide_path_0_lsb_across_dpi_clip_opacity_and_pages() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    rune_render_fx::layers::register_layer_effects();
    let (w, h) = (256u32, 160u32);

    // 1. Multi-format (sRGB-blend + byte-source `prepare_ui`, and linear-blend `prepare`),
    //    multi-page (page 0 + page 1), clipped, translucent, multi-gamma, mixed + run-break repair,
    //    compared against an independent wide-only reference renderer.
    for (format, use_ui_prepare) in [
        (OFFSCREEN_FORMAT, true),
        (OFFSCREEN_FORMAT_LINEAR, false),
    ] {
        let mut text_wide = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
        let mut text_compact = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
        let (u1, v1) = seed_atlas_patterns(&mut text_wide, true);
        let (u1_c, v1_c) = seed_atlas_patterns(&mut text_compact, true);
        assert_eq!((u1, v1), (u1_c, v1_c));
        let q0 = text_wide.icon_quad(&Q0_ICON, 16, [0.0, 0.0]).expect("p0 glyph");
        let q0_c = text_compact.icon_quad(&Q0_ICON, 16, [0.0, 0.0]).expect("p0 glyph compact");
        assert_eq!((q0.atlas_uv(), q0.atlas_page()), (q0_c.atlas_uv(), q0_c.atlas_page()));
        let [u0, v0] = q0.atlas_uv();
        let p0_page = q0.atlas_page() as f32;

        let mut instances = Vec::new();
        // Index 0: background card rect.
        instances.push(rect_inst(4.0, 4.0, 248.0, 152.0, [0.14, 0.16, 0.22, 1.0]));

        // Indices 1..15: Compact run A (14 glyphs on p0_page).
        for i in 0..14 {
            let x = 10.0 + i as f32 * 16.0;
            let (fill, gamma, clip) = match i % 4 {
                0 => ([0.95, 0.96, 0.98, 1.0], 1.0, NO_CLIP),
                1 => ([0.20, 0.55, 0.90, 0.72], 1.35, [14.0, 12.0, 236.0, 30.0]),
                2 => ([0.35, 0.15, 0.20, 0.45], 0.85, [10.0, 10.0, 240.0, 32.0]),
                _ => ([0.10, 0.40, 0.25, 0.60], 1.15, [250.0, 0.0, 252.0, 10.0]),
            };
            instances.push(Instance {
                params: [0.0, KIND_GLYPH, p0_page, gamma],
                clip,
                ..gray_glyph(x, 12.0, 16.0, 16.0, u0, v0, fill)
            });
        }

        // Index 15: explicit non-glyph separator isolating Compact run A from the 3-glyph island.
        instances.push(rect_inst(6.0, 40.0, 244.0, 2.0, [0.22, 0.25, 0.32, 1.0]));

        // Mixed non-compact island: 3 gray glyphs (< MIN_COMPACT_GLYPH_RUN), rotated, scaled, rounded clip.
        for i in 0..3 {
            instances.push(Instance {
                params: [0.0, KIND_GLYPH, p0_page, 1.0],
                ..gray_glyph(12.0 + i as f32 * 18.0, 44.0, 16.0, 16.0, u0, v0, [0.9, 0.7, 0.3, 1.0])
            });
        }
        instances.push(Instance {
            params: [0.4, KIND_GLYPH, p0_page, 1.0],
            ..gray_glyph(80.0, 44.0, 16.0, 16.0, u0, v0, [0.8, 0.4, 0.9, 1.0])
        });
        instances.push(Instance {
            params: [0.0, KIND_GLYPH, p0_page, 1.0],
            uv: [u0, v0, 16.0, 16.0],
            ..gray_glyph(110.0, 44.0, 24.0, 24.0, u0, v0, [0.4, 0.9, 0.6, 0.85])
        });
        let mut rclip = Instance {
            params: [0.0, KIND_GLYPH, p0_page, 1.0],
            clip: [148.0, 44.0, 170.0, 62.0],
            ..gray_glyph(146.0, 44.0, 16.0, 16.0, u0, v0, [1.0, 0.5, 0.5, 1.0])
        };
        rclip.round_clip(6.0, ClipCurve::Circular);
        instances.push(rclip);

        // Compact run B (12 glyphs on overflow atlas page 1): clipped + translucent.
        for i in 0..12 {
            instances.push(Instance {
                params: [0.0, KIND_GLYPH, 1.0, 1.2],
                clip: [12.0, 76.0, 232.0, 96.0],
                ..gray_glyph(
                    10.0 + i as f32 * 18.0,
                    78.0,
                    18.0,
                    18.0,
                    u1 as f32,
                    v1 as f32,
                    [0.75, 0.85, 0.95, 0.85],
                )
            });
        }

        // Isolated layer with 10 gray glyphs (must stay wide and match 0-LSB).
        instances.push(Instance::begin_layer(
            [12.0, 108.0, 220.0, 36.0],
            NO_CLIP,
            LayerSpec {
                opacity: 0.65,
                ..LayerSpec::default()
            },
        ));
        for i in 0..10 {
            instances.push(Instance {
                params: [0.0, KIND_GLYPH, p0_page, 1.0],
                ..gray_glyph(16.0 + i as f32 * 18.0, 114.0, 16.0, 16.0, u0, v0, [0.9, 0.95, 1.0, 1.0])
            });
        }
        instances.push(Instance::end_layer());

        let target_wide = Offscreen::with_format(&gpu.device, w, h, format);
        let target_compact = Offscreen::with_format(&gpu.device, w, h, format);
        let mut wide_r = Renderer::new(&gpu.device, format);
        wide_r.set_compact_glyphs_enabled(false);
        wide_r.set_glyph_pack_telemetry(true);
        let mut compact_r = Renderer::new(&gpu.device, format);
        compact_r.set_glyph_pack_telemetry(true);

        let wide_pixels = render_pixels(&gpu, &mut wide_r, &mut text_wide.atlas, &target_wide, &instances, use_ui_prepare);
        let wide_stats = wide_r.take_glyph_pack_stats();
        assert_eq!(wide_stats.compact_drawn_runs, 0, "wide reference must not draw compact");

        let mut compact_pixels = render_pixels(&gpu, &mut compact_r, &mut text_compact.atlas, &target_compact, &instances, use_ui_prepare);
        if !compact_r.compact_glyphs.is_active() {
            let fallback_stats = compact_r.take_glyph_pack_stats();
            assert_eq!(fallback_stats.compact_drawn_runs, 0, "{format:?}: wide fallback draws 0 compact runs before active");
            assert_eq!(compact_pixels, wide_pixels, "{format:?}: wide fallback on Frame 1 must match 0-LSB");
            // Frame 2 (after Frame 1 submitted) triggers background build if not yet building.
            if !compact_r.compact_glyphs.is_building() {
                compact_pixels = render_pixels(&gpu, &mut compact_r, &mut text_compact.atlas, &target_compact, &instances, use_ui_prepare);
                let _ = compact_r.take_glyph_pack_stats();
            }
            if compact_r.compact_glyphs.is_building() {
                compact_r.wait_compact_glyphs();
                compact_pixels = render_pixels(&gpu, &mut compact_r, &mut text_compact.atlas, &target_compact, &instances, use_ui_prepare);
            }
        }
        let compact_stats = compact_r.take_glyph_pack_stats();
        assert_eq!(compact_stats.compact_drawn_runs, 2, "{format:?}: expected 2 compact runs (page 0 + page 1)");
        assert_eq!(compact_stats.compact_drawn_glyphs, 27, "{format:?}: expected 14 + 13 compact glyphs (including rounded-clip)");
        assert_eq!(
            compact_pixels, wide_pixels,
            "{format:?} (ui={use_ui_prepare}): 24 B compact gray-glyph stream must match independent 128 B wide renderer 0-LSB",
        );

        // Mutate mid-stream: break compact run A at index 5 (4 wide glyphs + 1 rect + 9 compact glyphs).
        let mut broken = instances.clone();
        broken[5] = rect_inst(74.0, 14.0, 14.0, 14.0, [0.85, 0.25, 0.30, 1.0]);
        let repaired_compact = render_pixels(&gpu, &mut compact_r, &mut text_compact.atlas, &target_compact, &broken, use_ui_prepare);
        let repair_stats = compact_r.take_glyph_pack_stats();
        assert_eq!(repair_stats.compact_drawn_runs, 2);
        assert_eq!(repair_stats.compact_drawn_glyphs, 22);

        let repaired_wide = render_pixels(&gpu, &mut wide_r, &mut text_wide.atlas, &target_wide, &broken, use_ui_prepare);
        assert_eq!(
            repaired_compact, repaired_wide,
            "{format:?}: wide repair after breaking a compact run must match 0-LSB",
        );
    }

    // 2. Real shaped & rasterized `Runtime` text at 1.0x, fractional 1.5x, and 2.0x HiDPI scales.
    for scale in [1.0f32, 1.5f32, 2.0f32] {
        use crate::{Color, Cx, El, Env, Runtime, TextStyle, col, el, text};
        fn text_view(_: &(), _: &mut Cx<()>) -> El {
            el().size(220.0, 90.0)
                .fill(Color { r: 0.10, g: 0.12, b: 0.16, a: 1.0 })
                .child(
                    col()
                        .size(200.0, 72.0)
                        .clip_soft(0.0)
                        .child(
                            text("Compact 24B gray glyph parity 1234567890")
                                .font(TextStyle::new(14.0, 400.0))
                                .color(Color { r: 0.92, g: 0.95, b: 1.0, a: 0.90 }),
                        ),
                )
        }
        let pw = (220.0 * scale) as u32;
        let ph = (90.0 * scale) as u32;
        let target_w = Offscreen::with_format(&gpu.device, pw, ph, OFFSCREEN_FORMAT);
        let target_c = Offscreen::with_format(&gpu.device, pw, ph, OFFSCREEN_FORMAT);
        let mut wide_r = Renderer::new_classic(&gpu.device, OFFSCREEN_FORMAT);
        wide_r.mark_windfoil_unavailable();
        wide_r.set_compact_glyphs_enabled(false);
        let mut compact_r = Renderer::new_classic(&gpu.device, OFFSCREEN_FORMAT);
        compact_r.mark_windfoil_unavailable();
        compact_r.set_glyph_pack_telemetry(true);

        let mut rt_w = Runtime::new((), text_view, (220.0, 90.0), Env::new(true, scale));
        rt_w.text.set_font_smoothing(crate::text::FontSmoothing::Off);
        wide_r.attach_text(&mut rt_w.text.atlas);
        rt_w.frame(0.0);

        let mut rt_c = Runtime::new((), text_view, (220.0, 90.0), Env::new(true, scale));
        rt_c.text.set_font_smoothing(crate::text::FontSmoothing::Off);
        compact_r.attach_text(&mut rt_c.text.atlas);
        rt_c.frame(0.0);

        let wide_px = render_pixels(&gpu, &mut wide_r, &mut rt_w.text.atlas, &target_w, &rt_w.instances, true);
        let mut compact_px = render_pixels(&gpu, &mut compact_r, &mut rt_c.text.atlas, &target_c, &rt_c.instances, true);
        if !compact_r.compact_glyphs.is_active() {
            assert_eq!(compact_px, wide_px, "scale={scale}: wide fallback on Frame 1 must match 0-LSB");
            if !compact_r.compact_glyphs.is_building() {
                let _ = render_pixels(&gpu, &mut compact_r, &mut rt_c.text.atlas, &target_c, &rt_c.instances, true);
            }
            if compact_r.compact_glyphs.is_building() {
                compact_r.wait_compact_glyphs();
            }
            let _ = compact_r.take_glyph_pack_stats();
            compact_px = render_pixels(&gpu, &mut compact_r, &mut rt_c.text.atlas, &target_c, &rt_c.instances, true);
        }
        let stats = compact_r.take_glyph_pack_stats();
        assert!(
            stats.compact_drawn_glyphs >= MIN_COMPACT_GLYPH_RUN as u64,
            "scale={scale}: real Runtime text must draw through 24 B compact stream (got {})",
            stats.compact_drawn_glyphs,
        );
        assert_eq!(
            compact_px, wide_px,
            "scale={scale}: real HiDPI text on 24 B compact stream must match 128 B wide path 0-LSB",
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn compact_nonzero_style_block_patched_layer_and_pose_roundtrip_match_0_lsb() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    rune_render_fx::layers::register_layer_effects();
    let (device, queue) = (&gpu.device, &gpu.queue);
    let (w, h) = (256u32, 128u32);
    let mut text_w = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let mut text_c = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let (u0, v0) = seed_atlas_patterns(&mut text_w, false);
    let _ = seed_atlas_patterns(&mut text_c, false);

    // 1. > 64 unique styles (76 glyphs = 64 in style_block 0 + 12 in style_block 1 at nonzero
    //    dynamic uniform offset 4096) must render 0-LSB identical to wide 128 B path.
    let multi_block: Vec<Instance> = (0..76)
        .map(|i| {
            let x = (i % 16) as f32 * 16.0;
            let y = (i / 16) as f32 * 18.0;
            let r = ((i * 7) % 100) as f32 / 100.0;
            let g = ((i * 13) % 100) as f32 / 100.0;
            let b = ((i * 29) % 100) as f32 / 100.0;
            gray_glyph(x, y, 14.0, 14.0, u0 as f32, v0 as f32, [r, g, b, 0.92])
        })
        .collect();
    let target_w = Offscreen::with_format(device, w, h, OFFSCREEN_FORMAT);
    let target_c = Offscreen::with_format(device, w, h, OFFSCREEN_FORMAT);
    let mut wide_r = Renderer::new(device, OFFSCREEN_FORMAT);
    wide_r.set_compact_glyphs_enabled(false);
    let mut compact_r = Renderer::new(device, OFFSCREEN_FORMAT);
    compact_r.set_glyph_pack_telemetry(true);

    let wide_mb = render_pixels(&gpu, &mut wide_r, &mut text_w.atlas, &target_w, &multi_block, true);
    let mut compact_mb = render_pixels(&gpu, &mut compact_r, &mut text_c.atlas, &target_c, &multi_block, true);
    if !compact_r.compact_glyphs.is_active() {
        assert_eq!(compact_mb, wide_mb, "wide fallback on multi-block Frame 1 must match 0-LSB");
        if !compact_r.compact_glyphs.is_building() {
            let _ = render_pixels(&gpu, &mut compact_r, &mut text_c.atlas, &target_c, &multi_block, true);
        }
        if compact_r.compact_glyphs.is_building() {
            compact_r.wait_compact_glyphs();
        }
        let _ = compact_r.take_glyph_pack_stats();
        compact_mb = render_pixels(&gpu, &mut compact_r, &mut text_c.atlas, &target_c, &multi_block, true);
    }
    let mb_stats = compact_r.take_glyph_pack_stats();
    assert_eq!(mb_stats.compact_drawn_runs, 2, "76 unique styles must split across 2 style blocks");
    assert_eq!(mb_stats.compact_drawn_glyphs, 76);
    assert_eq!(compact_mb, wide_mb, "nonzero dynamic style_block offset must match wide 0-LSB");

    // 2. Patched layer-marker invalidation: patch sentinel rects at 0 and 17 into `Kind::Layer` /
    //    `Kind::LayerEnd` around 16 compacted gray glyphs and verify 0-LSB parity.
    let mut base = Vec::with_capacity(18);
    base.push(rect_inst(0.0, 0.0, 2.0, 2.0, [0.0; 4]));
    for i in 0..16 {
        base.push(gray_glyph(8.0 + i as f32 * 14.0, 20.0, 14.0, 14.0, u0 as f32, v0 as f32, [0.9, 0.95, 1.0, 1.0]));
    }
    base.push(rect_inst(0.0, 0.0, 2.0, 2.0, [0.0; 4]));
    compact_r.next_instances(77, None, &base);
    let _ = render_pixels(&gpu, &mut compact_r, &mut text_c.atlas, &target_c, &base, true);
    let _ = compact_r.take_glyph_pack_stats();

    let mut layered = base.clone();
    layered[0] = Instance::begin_layer(
        [4.0, 16.0, 240.0, 32.0],
        NO_CLIP,
        LayerSpec { opacity: 0.5, ..LayerSpec::default() },
    );
    layered[17] = Instance::end_layer();
    compact_r.next_instances(77, Some(vec![0, 17]), &layered);
    let patched_c = render_pixels(&gpu, &mut compact_r, &mut text_c.atlas, &target_c, &layered, true);
    let patched_stats = compact_r.take_glyph_pack_stats();
    assert_eq!(patched_stats.compact_drawn_runs, 0, "patched Layer/LayerEnd must drop inner compact run");
    let patched_w = render_pixels(&gpu, &mut wide_r, &mut text_w.atlas, &target_w, &layered, true);
    assert_eq!(patched_c, patched_w, "patched layer markers around compact run must repair wide slots 0-LSB");

    // 3. `arm_pose_ui` / `disarm_pose` roundtrip: arming pose on compact gray glyphs repairs wide
    //    `self.instances` cleanly, and disarming resumes compact draws identically.
    let prefix = [rect_inst(0.0, 0.0, w as f32, 12.0, [0.1, 0.12, 0.16, 1.0])];
    let retained: Vec<Instance> = (0..12)
        .map(|i| gray_glyph(8.0 + i as f32 * 16.0, 20.0, 14.0, 14.0, u0 as f32, v0 as f32, [0.95, 0.9, 0.8, 1.0]))
        .collect();
    let suffix = [rect_inst(0.0, 100.0, w as f32, 12.0, [0.15, 0.2, 0.25, 1.0])];
    let mut all = Vec::new();
    all.extend_from_slice(&prefix);
    all.extend_from_slice(&retained);
    all.extend_from_slice(&suffix);
    let _ = render_pixels(&gpu, &mut compact_r, &mut text_c.atlas, &target_c, &all, true);
    let _ = compact_r.take_glyph_pack_stats();

    let plan = rune_present::PosePlan {
        encoded_frame_id: rune_present::FrameId(1),
        layer_id: rune_present::RetainedLayerId(1),
        content_key: rune_present::LayerContentKey(1),
        prefix_end: prefix.len() as u32,
        retained_start: prefix.len() as u32,
        retained_end: (prefix.len() + retained.len()) as u32,
        total_instances: all.len() as u32,
        projection: [0.0, -4.0, 0.0, 0.0],
        scissor_px: [0, 12, w, 88],
        chrome_count: 0,
        chrome: [rune_present::PoseChromeQuad::default(); rune_present::POSE_MAX_CHROME_QUADS],
        stationary_span_count: 0,
        stationary_spans: Default::default(),
        fade_count: 0,
        fade_quads: rune_present::PosePlan::ZERO_FADE_QUADS,
        rows_scissor_top_px: 0,
    };
    assert!(compact_r.arm_pose_ui(device, queue, &mut text_c.atlas, &prefix, &retained, &suffix, (w, h), plan));
    assert!(wide_r.arm_pose_ui(device, queue, &mut text_w.atlas, &prefix, &retained, &suffix, (w, h), plan));
    let mut enc_c = device.create_command_encoder(&Default::default());
    assert!(compact_r.draw_pose_only(device, queue, &mut enc_c, &target_c.view, [0.08, 0.10, 0.14, 1.0], plan));
    target_c.copy(&mut enc_c);
    compact_r.submit(queue, enc_c);
    let mut enc_w = device.create_command_encoder(&Default::default());
    assert!(wide_r.draw_pose_only(device, queue, &mut enc_w, &target_w.view, [0.08, 0.10, 0.14, 1.0], plan));
    target_w.copy(&mut enc_w);
    wide_r.submit(queue, enc_w);
    assert_eq!(target_c.read(device), target_w.read(device), "armed pose draw after compact frame must match 0-LSB");

    compact_r.disarm_pose();
    let after_c = render_pixels(&gpu, &mut compact_r, &mut text_c.atlas, &target_c, &all, true);
    let after_stats = compact_r.take_glyph_pack_stats();
    assert_eq!(after_stats.compact_drawn_glyphs, 12, "compact stream must resume cleanly after disarm_pose");
    let after_w = render_pixels(&gpu, &mut wide_r, &mut text_w.atlas, &target_w, &all, true);
    assert_eq!(after_c, after_w);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn compact_gray_glyph_stream_cuts_upload_bytes_and_tracks_residency_and_trim() {
    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let (u0, v0) = seed_atlas_patterns(&mut text, false);
    let size = (256, 128);
    let n = 200usize;
    let make_scroll = |dy: f32| -> Vec<Instance> {
        (0..n)
            .map(|i| {
                let fill = if i % 2 == 0 {
                    [0.95, 0.95, 0.98, 1.0]
                } else {
                    [0.65, 0.78, 0.95, 1.0]
                };
                gray_glyph(
                    (i % 25) as f32 * 10.0,
                    (i / 25) as f32 * 14.0 + dy,
                    10.0,
                    12.0,
                    u0 as f32,
                    v0 as f32,
                    fill,
                )
            })
            .collect()
    };

    let mut wide_r = Renderer::new(device, OFFSCREEN_FORMAT);
    wide_r.set_compact_glyphs_enabled(false);
    let frame0 = make_scroll(0.0);
    let frame1 = make_scroll(3.0);
    wide_r.prepare_ui(device, queue, &mut text.atlas, &frame0, size);
    let wide_before = wide_r.uploads.stats().bytes;
    wide_r.prepare_ui(device, queue, &mut text.atlas, &frame1, size);
    let wide_delta = wide_r.uploads.stats().bytes - wide_before;
    assert_eq!(wide_delta, (n * std::mem::size_of::<Instance>()) as u64);

    let target0 = Offscreen::with_format(device, size.0, size.1, OFFSCREEN_FORMAT);
    let mut compact_r = Renderer::new(device, OFFSCREEN_FORMAT);
    compact_r.set_glyph_pack_telemetry(true);
    let _ = render_pixels(&gpu, &mut compact_r, &mut text.atlas, &target0, &frame0, true);
    if !compact_r.compact_glyphs.is_active() {
        compact_r.prepare_ui(device, queue, &mut text.atlas, &frame0, size);
        if compact_r.compact_glyphs.is_building() {
            compact_r.wait_compact_glyphs();
            compact_r.prepare_ui(device, queue, &mut text.atlas, &frame0, size);
        }
    }
    assert!(compact_r.compact_glyphs.is_active());
    let _ = compact_r.take_glyph_pack_stats();

    let unchanged_before = compact_r.uploads.stats().bytes;
    compact_r.prepare_ui(device, queue, &mut text.atlas, &frame0, size);
    assert_eq!(compact_r.uploads.stats().bytes - unchanged_before, 0);
    let unchanged_stats = compact_r.take_glyph_pack_stats();
    assert_eq!(unchanged_stats.compact_upload_glyphs, 0);
    assert_eq!(unchanged_stats.compact_style_upload_bytes, 0);

    let scroll_before = compact_r.uploads.stats().bytes;
    compact_r.prepare_ui(device, queue, &mut text.atlas, &frame1, size);
    let compact_delta = compact_r.uploads.stats().bytes - scroll_before;
    assert_eq!(compact_delta, (n as u64) * COMPACT_GLYPH_BYTES);
    assert_eq!(wide_delta - compact_delta, (n as u64) * 104);
    let scroll_stats = compact_r.take_glyph_pack_stats();
    assert_eq!(scroll_stats.actual_upload_spans, 0);
    assert_eq!(scroll_stats.actual_upload_bytes, 0);
    assert_eq!(scroll_stats.compact_upload_glyphs, n as u64);
    assert_eq!(scroll_stats.compact_upload_bytes, (n as u64) * 24);
    assert_eq!(scroll_stats.compact_style_upload_bytes, 0);

    let snap = compact_r.residency_snapshot(1, Some(&text.atlas), None);
    assert!(snap.check_invariants());
    let ib_owner = snap.owner(ResourceOwner::InstanceBuffers);
    assert!(
        ib_owner.allocated_bytes
            >= compact_r.instances.buffer().size() + COMPACT_STYLE_BLOCK_BYTES + 256 * 24,
    );
    let usage = compact_r.gpu_resource_usage();
    assert!(usage.count(GpuResourceKind::InstanceBuffers) >= 2);
    assert!(usage.count(GpuResourceKind::UniformBuffers) >= 2);

    // Empty non-UI frame after a compact frame must clear stale compact plan & wide_skipped.
    compact_r.prepare(device, queue, &mut text.atlas, &[], size);
    if let Some(cg) = compact_r.compact_glyphs.active() {
        assert!(cg.plan.is_empty() && cg.wide_skipped.is_empty());
    }

    // Hidden rest (`give_back(true)`) releases compact GPU buffers cleanly; next frame hits
    // `DevicePipelineCache` synchronously in O(1) without re-spawning background compilation.
    let images = crate::pixels::ImageAtlas::default();
    compact_r.give_back(true, &mut text.atlas.resident_caches, &images);
    assert!(!compact_r.compact_glyphs.is_active());
    compact_r.prepare_ui(device, queue, &mut text.atlas, &frame0, size);
    assert!(compact_r.compact_glyphs.is_active());
    assert!(ATLAS_SIZE <= u16::MAX as u32);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn compact_glyph_async_build_wakes_caches_promotes_and_coalesces_large_spans() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let (u0, v0) = seed_atlas_patterns(&mut text, false);
    let size = (256u32, 128u32);

    let small: Vec<Instance> = (0..16)
        .map(|i| gray_glyph(i as f32 * 10.0, 8.0, 10.0, 12.0, u0 as f32, v0 as f32, [0.9, 0.95, 1.0, 1.0]))
        .collect();

    // 1. Cold device cache: Frame 1 compiles asynchronously off the UI thread and notifies wake;
    //    even an unchanged Frame 2 promotes cleanly from Building -> Active.
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let wake = crate::live::Wake::new(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::AcqRel);
    }));
    let target_r1 = Offscreen::with_format(device, size.0, size.1, OFFSCREEN_FORMAT);
    let mut r1 = Renderer::new(device, OFFSCREEN_FORMAT);
    r1.set_frame_wake(&wake);
    // Frame 1 defers cold background PSO spawn until after submission.
    r1.prepare_ui(device, queue, &mut text.atlas, &small, size);
    assert!(
        !r1.compact_glyphs.is_building(),
        "cold compact glyph pipeline must defer background spawn until Frame 1 submits",
    );
    {
        let mut enc = device.create_command_encoder(&Default::default());
        r1.draw(&mut enc, &target_r1.view, [0.08, 0.10, 0.14, 1.0]);
        r1.submit(queue, enc);
    }
    r1.prepare_ui(device, queue, &mut text.atlas, &small, size);
    assert!(r1.compact_glyphs.is_building(), "cold compact glyph pipeline must build off the UI thread");
    r1.wait_compact_glyphs();
    assert!(wakes.load(Ordering::Acquire) >= 1, "completed compact glyph build must notify frame_wake");
    r1.prepare_ui(device, queue, &mut text.atlas, &small, size);
    assert!(r1.compact_glyphs.is_active(), "unchanged frame after build completion must promote to Active");

    // 2. Warm device cache: a second renderer activates synchronously on Frame 1 (0 ms stall)
    //    with its own freshly seeded CPU glyph atlas so texel uploads match `wide_r`.
    let mut text_r2 = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let _ = seed_atlas_patterns(&mut text_r2, false);
    let target_c = Offscreen::with_format(device, size.0, size.1, OFFSCREEN_FORMAT);
    let mut r2 = Renderer::new(device, OFFSCREEN_FORMAT);
    let _ = render_pixels(&gpu, &mut r2, &mut text_r2.atlas, &target_c, &small, true);
    assert!(r2.compact_glyphs.is_active(), "warm DevicePipelineCache hit must activate synchronously");

    // 3a. `prepare -> set_format(uncached Bgra8Unorm) -> draw(Bgra8Unorm)` with non-empty
    //     `wide_skipped` promotes synchronously (never dropping unwritten wide slots) and draws
    //     0-LSB identical to wide without an intervening `prepare`.
    let bgra_fmt = rune_gpu::TextureFormat::Bgra8Unorm;
    let target_bgra = Offscreen::with_format(device, size.0, size.1, bgra_fmt);
    r1.set_format(device, bgra_fmt);
    assert!(r1.compact_glyphs.is_active(), "set_format with wide_skipped must keep Active(cg) ready for immediate draw");
    {
        let mut enc = device.create_command_encoder(&Default::default());
        r1.draw(&mut enc, &target_bgra.view, [0.08, 0.10, 0.14, 1.0]);
        target_bgra.copy(&mut enc);
        r1.submit(queue, enc);
    }
    let px_bgra_c = target_bgra.read(device);
    let mut wide_bgra = Renderer::new(device, bgra_fmt);
    wide_bgra.set_compact_glyphs_enabled(false);
    let mut text_bgra_w = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let _ = seed_atlas_patterns(&mut text_bgra_w, false);
    let target_bgra_w = Offscreen::with_format(device, size.0, size.1, bgra_fmt);
    let px_bgra_w = render_pixels(&gpu, &mut wide_bgra, &mut text_bgra_w.atlas, &target_bgra_w, &small, true);
    assert_eq!(px_bgra_c, px_bgra_w, "prepare -> set_format -> draw must match wide 0-LSB");

    // 3b. Empty `wide_skipped` -> `set_format(uncached Rgba16Float)` builds off-thread in
    //     `Building`, then promotes cleanly back to `Active` once background compile finishes.
    r1.prepare_ui(device, queue, &mut text.atlas, &[], size);
    r1.set_format(device, rune_gpu::TextureFormat::Rgba16Float);
    assert!(r1.compact_glyphs.is_building(), "uncached set_format with empty wide_skipped must build off the UI thread");
    r1.wait_compact_glyphs();
    r1.prepare_ui(device, queue, &mut text.atlas, &small, size);
    assert!(r1.compact_glyphs.is_active(), "promoted format must return to Active after background build");

    // 4. `prepare -> add_format(uncached_fmt) -> draw_range(uncached_fmt)` with non-empty
    //    `wide_skipped` keeps `Active(cg)` valid (never dropping unwritten wide slots) and draws
    //    0-LSB identical to wide without an intervening `prepare`.
    let mut r3 = Renderer::new(device, OFFSCREEN_FORMAT);
    r3.set_srgb_blend(false);
    let mut text_r3 = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let _ = seed_atlas_patterns(&mut text_r3, false);
    let target_lin = Offscreen::with_format(device, size.0, size.1, OFFSCREEN_FORMAT_LINEAR);
    r3.prepare(device, queue, &mut text_r3.atlas, &small, size);
    r3.add_format(device, OFFSCREEN_FORMAT_LINEAR);
    assert!(r3.compact_glyphs.active().is_some(), "add_format with wide_skipped must keep Active(cg)");
    {
        let mut enc = device.create_command_encoder(&Default::default());
        r3.encode_layers(&mut enc);
        {
            let mut pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &target_lin.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color { r: 0.08, g: 0.10, b: 0.14, a: 1.0 }),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            r3.draw_range(&mut pass, OFFSCREEN_FORMAT_LINEAR, 0..small.len() as u32);
        }
        target_lin.copy(&mut enc);
        r3.submit(queue, enc);
    }
    let px_lin_c = target_lin.read(device);
    let mut wide_lin = Renderer::new(device, OFFSCREEN_FORMAT_LINEAR);
    wide_lin.set_compact_glyphs_enabled(false);
    let mut text_lin_w = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let _ = seed_atlas_patterns(&mut text_lin_w, false);
    let target_lin_w = Offscreen::with_format(device, size.0, size.1, OFFSCREEN_FORMAT_LINEAR);
    let px_lin_w = render_pixels(&gpu, &mut wide_lin, &mut text_lin_w.atlas, &target_lin_w, &small, false);
    assert_eq!(px_lin_c, px_lin_w, "prepare -> add_format -> draw_range must match wide 0-LSB");

    // 5. Large full-view / tab-switch dirty span (>= 512 instances, 16 interleaved 10-glyph runs
    //    totaling 160 skipped slots <= 256 and <= 25% of 880): coalesces into one wide
    //    Staging::write_buffer instead of 17 fragmented wide writes, matching wide 0-LSB.
    let mut tab_view = Vec::with_capacity(880);
    for row in 0..16 {
        let y = (row % 8) as f32 * 14.0;
        for b in 0..45 {
            tab_view.push(rect_inst((b % 16) as f32 * 16.0, y, 14.0, 12.0, [0.12, 0.14, 0.18, 1.0]));
        }
        for col in 0..10 {
            tab_view.push(gray_glyph(
                4.0 + col as f32 * 12.0,
                y,
                10.0,
                12.0,
                u0 as f32,
                v0 as f32,
                [0.92, 0.94, 0.98, 1.0],
            ));
        }
    }
    assert!(tab_view.len() >= super::compact_glyph::WIDE_COALESCE_MIN_SPAN);
    let before_writes = r2.uploads.stats().writes;
    let target_w = Offscreen::with_format(device, size.0, size.1, OFFSCREEN_FORMAT);
    let mut wide_r = Renderer::new(device, OFFSCREEN_FORMAT);
    wide_r.set_compact_glyphs_enabled(false);
    let mut text_w = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
    let _ = seed_atlas_patterns(&mut text_w, false);

    let px_c = render_pixels(&gpu, &mut r2, &mut text_r2.atlas, &target_c, &tab_view, true);
    let writes = r2.uploads.stats().writes - before_writes;
    assert!(
        writes <= 4,
        "large fragmented dirty span must coalesce wide writes instead of 17 fragments (writes={writes})"
    );
    let px_w = render_pixels(&gpu, &mut wide_r, &mut text_w.atlas, &target_w, &tab_view, true);
    assert_eq!(px_c, px_w, "coalesced wide upload + compact glyph draw must match wide 0-LSB");
}
