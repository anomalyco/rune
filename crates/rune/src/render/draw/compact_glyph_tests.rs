//! Unit and 0-LSB GPU pixel-parity tests for Phase 2's `24 B` compact gray-glyph stream
//! (`128 B -> 24 B` per glyph, `-81.25%`).

use bytemuck::Zeroable as _;

use super::classify::{
    COMPACT_GLYPH_BYTES, COMPACT_MAX_STYLES, COMPACT_STYLE_ENTRY_BYTES, GlyphInstanceClass,
    classify_glyph_instance,
};
use super::compact_glyph::{
    COMPACT_GLYPH_VERTEX_ATTRS, COMPACT_STYLE_BLOCK_BYTES, CompactGlyphInstance, CompactGlyphPlan,
    CompactGlyphRun, CompactGlyphStyle, DrawSegment, MIN_COMPACT_GLYPH_RUN,
    compact_glyph_vertex_layout, for_each_draw_segment, for_each_excluding, for_each_repair_range,
    has_compact_glyph_candidate,
};
use crate::render::{
    ClipCurve, Gpu, GpuResourceKind, Instance, KIND_GLYPH, KIND_IMAGE, KIND_RECT, LayerSpec,
    NO_CLIP, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer, ResourceOwner,
    pack_fade, shader_consts,
};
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
    assert_eq!(layout.step_mode, wgpu::VertexStepMode::Instance);
    assert_eq!(layout.attributes.len(), COMPACT_GLYPH_VERTEX_ATTRS.len());
    assert_eq!(
        (layout.attributes[0].shader_location, layout.attributes[0].offset, layout.attributes[0].format),
        (0, 0, wgpu::VertexFormat::Float32x4),
    );
    assert_eq!(
        (layout.attributes[1].shader_location, layout.attributes[1].offset, layout.attributes[1].format),
        (1, 16, wgpu::VertexFormat::Uint16x2),
    );
    assert_eq!(
        (layout.attributes[2].shader_location, layout.attributes[2].offset, layout.attributes[2].format),
        (2, 20, wgpu::VertexFormat::Uint32),
    );

    // Style key round-trip preserves exact IEEE-754 bits.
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
        }
    );
    assert_eq!(plan.glyphs.len(), MIN_COMPACT_GLYPH_RUN);
    assert_eq!(plan.styles.len(), 1);
    assert_eq!(plan.style_blocks, 1);

    // 3. Overflowing `COMPACT_MAX_STYLES` (80 distinct colors across 80 glyphs):
    //    splits cleanly into block 0 (64 glyphs) + block 1 (16 glyphs).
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
    assert_eq!(plan.runs[0].wide_range(), 0..64);
    assert_eq!(plan.runs[0].style_block, 0);
    assert_eq!(plan.runs[1].wide_range(), 64..80);
    assert_eq!(plan.runs[1].style_block, 1);
    assert_eq!(plan.style_blocks, 2);
    assert_eq!(plan.glyphs.len(), 80);
    assert!(plan.glyphs.iter().all(|g| (g.style_index as usize) < COMPACT_MAX_STYLES));

    // 4. Tail shorter than `MIN_COMPACT_GLYPH_RUN` after a 64-style split stays wide (68 -> 0..64).
    plan.pack(&over_styles[..68]);
    assert_eq!(plan.runs.len(), 1);
    assert_eq!(plan.runs[0].wide_range(), 0..64);
    assert_eq!(plan.style_blocks, 1);

    // 5. Multi-page split + isolated layer exclusion + mixed disqualifiers (LCD, rotated, scaled,
    //    rounded clip, soft fade, color emoji) all keep exact bounds and fallback cleanly.
    let mut mixed = Vec::new();
    // Root page 0 run (10 glyphs) -> compact run 0 (0..10)
    for i in 0..10 {
        mixed.push(gray_glyph(i as f32 * 8.0, 0.0, 8.0, 12.0, 0.0, 0.0, [1.0; 4]));
    }
    // Root page 1 run (10 glyphs) -> compact run 1 (10..20, page 1, shares style block 0!)
    for i in 0..10 {
        mixed.push(Instance {
            params: [0.0, KIND_GLYPH, 1.0, 1.0],
            ..gray_glyph(i as f32 * 8.0, 16.0, 8.0, 12.0, 0.0, 0.0, [1.0; 4])
        });
    }
    // Disqualifiers: LCD, rotated, scaled, clip-fade, rounded-clip, color emoji.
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
    // Isolated layer containing 12 gray glyphs -> MUST stay excluded (wide)!
    mixed.push(Instance::begin_layer([0.0, 0.0, 128.0, 64.0], NO_CLIP, LayerSpec::default()));
    for i in 0..12 {
        mixed.push(gray_glyph(i as f32 * 8.0, 48.0, 8.0, 12.0, 0.0, 0.0, [1.0; 4]));
    }
    mixed.push(Instance::end_layer());
    // Trailing root run (9 glyphs) -> compact run 2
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
    assert_eq!(plan.style_blocks, 1, "all 3 runs share one 4 KiB style block");
    assert_eq!(plan.styles.len(), 2, "only 2 unique styles across all 29 compact glyphs");
}

#[test]
fn draw_segment_partitioning_and_wide_repair_ranges_are_exact() {
    let runs = [
        CompactGlyphRun { wide_start: 10, wide_end: 30, compact_start: 0, style_block: 0, page: 0 },
        CompactGlyphRun { wide_start: 40, wide_end: 55, compact_start: 20, style_block: 1, page: 0 },
    ];

    // Full span partitions cleanly into Wide / Compact / Wide / Compact / Wide.
    let mut segs = Vec::new();
    for_each_draw_segment(0..60, &runs, |s| segs.push(s));
    assert_eq!(
        segs,
        vec![
            DrawSegment::Wide(0..10),
            DrawSegment::Compact { wide: 10..30, compact: 0..20, style_block: 0 },
            DrawSegment::Wide(30..40),
            DrawSegment::Compact { wide: 40..55, compact: 20..35, style_block: 1 },
            DrawSegment::Wide(55..60),
        ],
    );

    // Partial occlusion slice cutting through both runs maps exact compact subranges.
    segs.clear();
    for_each_draw_segment(15..45, &runs, |s| segs.push(s));
    assert_eq!(
        segs,
        vec![
            DrawSegment::Compact { wide: 15..30, compact: 5..20, style_block: 0 },
            DrawSegment::Wide(30..40),
            DrawSegment::Compact { wide: 40..45, compact: 20..25, style_block: 1 },
        ],
    );

    // Range exclusion skips compact runs without dropping surrounding wide slots.
    let excluded = [10u32..30, 40..55];
    let mut wide_parts = Vec::new();
    for_each_excluding(5..50, &excluded, |r| wide_parts.push(r));
    assert_eq!(wide_parts, vec![5..10, 30..40]);

    // Repair emits only `prev_skipped \ new_skipped \ already_flushed` clamped to `max_len`.
    let prev_skipped = [0u32..25, 40..60];
    let new_skipped = [6u32..25];
    let already_flushed = [5usize..6];
    let mut repairs = Vec::new();
    for_each_repair_range(&prev_skipped, &new_skipped, &already_flushed, 50, |r| repairs.push(r));
    assert_eq!(repairs, vec![0..5, 40..50]);
}

const ICON_A: crate::Icon = crate::Icon {
    name: "compact_a",
    view: 16.0,
    body: r#"<rect x="2" y="2" width="12" height="12" fill="currentColor"/>"#,
};
const BIG_A: crate::Icon = crate::Icon {
    name: "compact_big_a",
    view: 16.0,
    body: r#"<rect x="1" y="1" width="14" height="14" fill="currentColor"/>"#,
};
const BIG_B: crate::Icon = crate::Icon {
    name: "compact_big_b",
    view: 16.0,
    body: r#"<path d="M0 0 L16 0 L8 16 Z" fill="currentColor"/>"#,
};
const Q0_ICON: crate::Icon = crate::Icon {
    name: "compact_p0_glyph",
    view: 16.0,
    body: r#"<path d="M2 14 L8 2 L14 14 Z" fill="currentColor"/>"#,
};

/// Seeds deterministic grayscale mask patterns onto atlas page 0 (and optional overflow page 1)
/// so pixel-parity tests exercise real `textureLoad(atlas, ...)` texels across multiple pages.
fn seed_atlas_patterns(text: &mut crate::text::TextSystem, with_page1: bool) -> (u32, u32) {
    text.begin_frame();
    let q0 = text.icon_quad(&ICON_A, 16, [0.0, 0.0]).expect("page 0 icon");
    assert_eq!(q0.atlas_page(), 0);
    let [u0, v0] = q0.atlas_uv();
    if !with_page1 {
        return (u0 as u32, v0 as u32);
    }
    // Fill page 0 past halfway so the second tall icon spills cleanly onto overflow page 1.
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
    let (w, h) = (256u32, 160u32);

    // 1. Multi-format (sRGB-blend + byte-source `prepare_ui`, and linear-blend `prepare`),
    //    multi-page (page 0 + page 1), clipped, translucent, multi-gamma, mixed + run-break repair.
    for (format, use_ui_prepare) in [
        (OFFSCREEN_FORMAT, true),
        (OFFSCREEN_FORMAT_LINEAR, false),
    ] {
        let mut text = crate::text::TextSystem::new(&[], ("Inter", "Inter"));
        // Seed page 0 (16x16 gradient mask at (0, 0)) and trigger overflow page 1 via tall icons.
        let (u1, v1) = seed_atlas_patterns(&mut text, true);
        let q0 = text.icon_quad(&Q0_ICON, 16, [0.0, 0.0]).expect("p0 glyph");
        let [u0, v0] = q0.atlas_uv();
        let p0_page = q0.atlas_page() as f32;

        let mut instances = Vec::new();
        // Background card rect.
        instances.push(rect_inst(4.0, 4.0, 248.0, 152.0, [0.14, 0.16, 0.22, 1.0]));

        // Compact run A (14 glyphs on p0_page): varying colors, opacity, gamma, partial & full clips.
        for i in 0..14 {
            let x = 10.0 + i as f32 * 16.0;
            let (fill, gamma, clip) = match i % 4 {
                0 => ([0.95, 0.96, 0.98, 1.0], 1.0, NO_CLIP),
                1 => ([0.20, 0.55, 0.90, 0.72], 1.35, [14.0, 12.0, 236.0, 30.0]),
                2 => ([0.35, 0.15, 0.20, 0.45], 0.85, [10.0, 10.0, 240.0, 32.0]),
                _ => ([0.10, 0.40, 0.25, 0.60], 1.15, [250.0, 0.0, 252.0, 10.0]), // clipped out
            };
            instances.push(Instance {
                params: [0.0, KIND_GLYPH, p0_page, gamma],
                clip,
                ..gray_glyph(x, 12.0, 16.0, 16.0, u0, v0, fill)
            });
        }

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

        // Isolated layer with 10 gray glyphs (must stay on wide path and match 0-LSB).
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

        let target = Offscreen::with_format(&gpu.device, w, h, format);
        let mut renderer = Renderer::new(&gpu.device, format);
        renderer.set_glyph_pack_telemetry(true);

        renderer.set_compact_glyphs_enabled(false);
        let wide_pixels = render_pixels(&gpu, &mut renderer, &mut text.atlas, &target, &instances, use_ui_prepare);
        let wide_stats = renderer.take_glyph_pack_stats();
        assert_eq!(wide_stats.compact_drawn_runs, 0, "wide reference must not draw compact");

        renderer.set_compact_glyphs_enabled(true);
        let compact_pixels = render_pixels(&gpu, &mut renderer, &mut text.atlas, &target, &instances, use_ui_prepare);
        let compact_stats = renderer.take_glyph_pack_stats();
        assert_eq!(compact_stats.compact_drawn_runs, 2, "{format:?}: expected 2 compact runs (page 0 + page 1)");
        assert_eq!(compact_stats.compact_drawn_glyphs, 26, "{format:?}: expected 14 + 12 compact glyphs");
        assert_eq!(
            compact_pixels, wide_pixels,
            "{format:?} (ui={use_ui_prepare}): 24 B compact gray-glyph stream must be 0-LSB pixel-identical to 128 B wide path",
        );

        // Mutate mid-stream: break compact run A at index 5 (leaving 4 wide glyphs + 1 rect + 9 compact glyphs)
        // to verify `prev_wide_skipped \ new_compact_runs` repairs the wide buffer with 0-LSB parity.
        let mut broken = instances.clone();
        broken[5] = rect_inst(74.0, 14.0, 14.0, 14.0, [0.85, 0.25, 0.30, 1.0]);
        let repaired_compact = render_pixels(&gpu, &mut renderer, &mut text.atlas, &target, &broken, use_ui_prepare);
        let repair_stats = renderer.take_glyph_pack_stats();
        assert_eq!(repair_stats.compact_drawn_runs, 2);
        assert_eq!(repair_stats.compact_drawn_glyphs, 21);

        renderer.set_compact_glyphs_enabled(false);
        let repaired_wide = render_pixels(&gpu, &mut renderer, &mut text.atlas, &target, &broken, use_ui_prepare);
        assert_eq!(
            repaired_compact, repaired_wide,
            "{format:?}: wide repair after breaking a compact run must match 0-LSB",
        );
    }

    // 2. Real shaped & rasterized `Runtime` text at both 1.0x and 2.0x HiDPI scales.
    for scale in [1.0f32, 2.0f32] {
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
        let target = Offscreen::with_format(&gpu.device, pw, ph, OFFSCREEN_FORMAT);
        // Classic renderer + FontSmoothing::Off guarantees grayscale R8 atlas masks on every OS.
        let mut renderer = Renderer::new_classic(&gpu.device, OFFSCREEN_FORMAT);
        renderer.mark_windfoil_unavailable();
        renderer.set_glyph_pack_telemetry(true);
        let mut rt = Runtime::new((), text_view, (220.0, 90.0), Env::new(true, scale));
        rt.text.set_font_smoothing(crate::text::FontSmoothing::Off);
        renderer.attach_text(&mut rt.text.atlas);
        rt.frame(0.0);

        renderer.set_compact_glyphs_enabled(false);
        let wide_px = render_pixels(
            &gpu,
            &mut renderer,
            &mut rt.text.atlas,
            &target,
            &rt.instances,
            true,
        );
        let _ = renderer.take_glyph_pack_stats();

        renderer.set_compact_glyphs_enabled(true);
        let compact_px = render_pixels(
            &gpu,
            &mut renderer,
            &mut rt.text.atlas,
            &target,
            &rt.instances,
            true,
        );
        let stats = renderer.take_glyph_pack_stats();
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

    // Measure steady scrolling staging bytes on wide vs compact.
    let mut wide_r = Renderer::new(device, OFFSCREEN_FORMAT);
    wide_r.set_compact_glyphs_enabled(false);
    let frame0 = make_scroll(0.0);
    let frame1 = make_scroll(3.0);
    wide_r.prepare_ui(device, queue, &mut text.atlas, &frame0, size);
    let wide_before = wide_r.uploads.stats().bytes;
    wide_r.prepare_ui(device, queue, &mut text.atlas, &frame1, size);
    let wide_delta = wide_r.uploads.stats().bytes - wide_before;
    assert_eq!(wide_delta, (n * std::mem::size_of::<Instance>()) as u64);

    let mut compact_r = Renderer::new(device, OFFSCREEN_FORMAT);
    compact_r.set_glyph_pack_telemetry(true);
    compact_r.prepare_ui(device, queue, &mut text.atlas, &frame0, size);
    let _ = compact_r.take_glyph_pack_stats();

    // Unchanged frame writes 0 bytes to both wide and compact buffers.
    let unchanged_before = compact_r.uploads.stats().bytes;
    compact_r.prepare_ui(device, queue, &mut text.atlas, &frame0, size);
    assert_eq!(
        compact_r.uploads.stats().bytes - unchanged_before,
        0,
        "unchanged compact glyph frame must write zero staging bytes",
    );
    let unchanged_stats = compact_r.take_glyph_pack_stats();
    assert_eq!(unchanged_stats.compact_upload_glyphs, 0);
    assert_eq!(unchanged_stats.compact_style_upload_bytes, 0);

    // Scrolling frame moves all 200 glyphs with unchanged styles: uploads ONLY 200 * 24 B = 4800 B (-81.25%).
    let scroll_before = compact_r.uploads.stats().bytes;
    compact_r.prepare_ui(device, queue, &mut text.atlas, &frame1, size);
    let compact_delta = compact_r.uploads.stats().bytes - scroll_before;
    assert_eq!(
        compact_delta,
        (n as u64) * COMPACT_GLYPH_BYTES,
        "scrolling 200 gray glyphs must upload 24 B/glyph (0 style bytes, 0 wide bytes)",
    );
    assert_eq!(wide_delta - compact_delta, (n as u64) * 104);
    let scroll_stats = compact_r.take_glyph_pack_stats();
    assert_eq!(scroll_stats.compact_upload_glyphs, n as u64);
    assert_eq!(scroll_stats.compact_upload_bytes, (n as u64) * 24);
    assert_eq!(scroll_stats.compact_style_upload_bytes, 0);

    // Residency accounting includes compact vertex + style buffers and satisfies all invariants.
    let snap = compact_r.residency_snapshot(1, Some(&text.atlas), None);
    assert!(snap.check_invariants());
    let ib_owner = snap.owner(ResourceOwner::InstanceBuffers);
    assert!(
        ib_owner.allocated_bytes
            >= compact_r.instances.buffer().size() + COMPACT_STYLE_BLOCK_BYTES + 256 * 24,
        "InstanceBuffers residency must include compact vertex and style buffers",
    );
    let usage = compact_r.gpu_resource_usage();
    assert!(usage.count(GpuResourceKind::InstanceBuffers) >= 2);
    assert!(usage.count(GpuResourceKind::UniformBuffers) >= 2);

    // Hidden rest (`give_back(true)`) releases compact GPU buffers cleanly; next frame recovers.
    let images = crate::pixels::ImageAtlas::default();
    compact_r.give_back(true, &mut text.atlas.resident_caches, &images);
    assert!(compact_r.compact_glyphs.is_none());
    compact_r.prepare_ui(device, queue, &mut text.atlas, &frame0, size);
    assert!(compact_r.compact_glyphs.is_some());
    assert!(ATLAS_SIZE <= u16::MAX as u32);
}
