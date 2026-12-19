//! Pure CPU tests for viewport-resize render-prep short-circuits:
//! 1. Viewport-agnostic `UploadPrefixProof` admission with exact shadow-diff parity.
//! 2. Clip/style-only `CompactGlyphPlan` in-place reclip (including diverging shared `style_index`
//!    fail-closed behavior) and zero-vertex `diff_and_sync_glyph_shadow` uploads.
//! 3. Per-consumer `ConsumerFirstDirty` indices (`first_batch_changed`, `first_occ_changed`,
//!    `first_occ_changed_after_zero`, `first_compact_changed`) and bounded slot-0 occlusion
//!    re-evaluation (including a fullscreen opaque modal covering slot `0`).

#![forbid(unsafe_code)]

use bytemuck::Zeroable as _;
use rune_core::BlendMode;

use crate::draw::compact_glyph::gpu::diff_and_sync_glyph_shadow;
use crate::draw::compact_glyph::{CompactGlyphPlan, alters_compact_plan};
use crate::{
    DeviceKey, Instance, KIND_GLYPH, KIND_IMAGE, KIND_RECT, LayerSpec, NO_CLIP,
};

use super::super::block_hash::{
    BLOCK, ConsumerFirstDirty, diff_shadow_with, diff_with_shadow_from_occ_spans, same,
    write_patched_slots_tracked,
};
use super::super::occlude::Occlusion;
use super::super::prefix::{
    MAX_UPLOAD_CLEAN_SPANS, PrefixDecision, PrefixEnv, RejectReason, ShadowPrefixStamp,
    UploadCleanSpan, UploadPrefixProof, validate_prefix_proof_with_mode,
};
use super::super::surfaces::{batch_tables, batch_tables_from};

fn rect(x: f32, y: f32, w: f32, h: f32, alpha: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.2, 0.4, 0.6, alpha],
        params: [0.0, KIND_RECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn glyph(x: f32, y: f32, fill: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, 8.0, 12.0],
        fill,
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [16.0, 24.0, 0.0, 0.0],
        clip,
        ..Instance::zeroed()
    }
}

fn inline_layer(clip: [f32; 4]) -> Instance {
    Instance::begin_layer(
        [clip[0], clip[1], clip[2] - clip[0], clip[3] - clip[1]],
        clip,
        LayerSpec::default(),
    )
}

fn assert_plan_bit_identical(actual: &CompactGlyphPlan, expected: &CompactGlyphPlan, ctx: &str) {
    assert_eq!(actual.runs, expected.runs, "{ctx}: runs");
    assert_eq!(actual.style_blocks, expected.style_blocks, "{ctx}: style_blocks");
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&actual.glyphs),
        bytemuck::cast_slice::<_, u8>(&expected.glyphs),
        "{ctx}: glyphs"
    );
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&actual.styles),
        bytemuck::cast_slice::<_, u8>(&expected.styles),
        "{ctx}: styles"
    );
}

fn assert_occ_parity(occ: &Occlusion, instances: &[Instance], ctx: &str) {
    let mut full = Occlusion::default();
    full.rebuild_with_fences(instances, &[]);
    assert_eq!(occ.culled_count(), full.culled_count(), "{ctx}: culled_count");
    assert_eq!(occ.is_empty(), full.is_empty(), "{ctx}: is_empty");
    for i in 0..instances.len() {
        assert_eq!(occ.occluded_by(i), full.occluded_by(i), "{ctx}: slot {i}");
    }
}

#[test]
fn upload_prefix_admitted_across_viewport_resize_with_exact_shadow_parity() {
    let len = 4 * BLOCK + 12;
    let base: Vec<Instance> = (0..len)
        .map(|i| rect((i % 32) as f32 * 10.0, (i / 32) as f32 * 10.0, 16.0, 16.0, 1.0))
        .collect();
    let mut resized = base.clone();
    resized[3 * BLOCK + 4].rect[3] = 48.0;
    resized[3 * BLOCK + 9].fill[0] = 0.9;

    let dev = DeviceKey::next();
    let old_vp = [800.0f32.to_bits(), 600.0f32.to_bits()];
    let new_vp = [1024.0f32.to_bits(), 768.0f32.to_bits()];
    let srgb_mode = (true, true, [0.0f32.to_bits(), 0.0f32.to_bits()]);
    let stamp = ShadowPrefixStamp {
        device_key: dev,
        buffer_gen: 2,
        buffer_size: (len * std::mem::size_of::<Instance>()) as u64,
        buffer_capacity: len,
        stream_gen: 7,
        atlas_resets: 1,
        atlas_binding_gen: 3,
        atlas_page_count: 1,
        atlas_structural_gen: 4,
        lcd_frame: false,
        text_emit_key: 0x55AA,
        image_epoch: 2,
        scale_bits: 2.0f32.to_bits(),
        paint_vp_bits: old_vp,
        target_viewport: (800, 600),
        srgb_mode,
        nonlayered: true,
        has_effect_or_backdrop: false,
    };
    let env = PrefixEnv {
        device_key: dev,
        buffer_gen: 2,
        buffer_size: stamp.buffer_size,
        buffer_capacity: stamp.buffer_capacity,
        buffer_reallocated: false,
        staging_lost: false,
        unsubmitted_flush: false,
        host_lost: false,
        atlas_reset_or_rebound: false,
        atlas_structural_gen_before: 4,
        atlas_resets: 1,
        atlas_binding_gen: 3,
        atlas_page_count: 1,
        lcd_frame: false,
        image_epoch: 2,
        target_viewport: (1024, 768),
        srgb_mode,
        has_surfaces: false,
        first_custom_layer_draw: usize::MAX,
        last_custom_layer_draw_end: 0,
        baseline_nonlayered: true,
        baseline_has_effect_or_backdrop: false,
    };
    let proof = UploadPrefixProof {
        base_paint: 4,
        base_stream_gen: 7,
        base_len: len,
        next_stream_gen: 8,
        prefix_len: 3 * BLOCK,
        suffix_len: 0,
        clean_spans: [UploadCleanSpan::EMPTY; MAX_UPLOAD_CLEAN_SPANS],
        span_count: 0,
        prefix_has_layers: false,
        scale_bits: 2.0f32.to_bits(),
        paint_vp_bits: new_vp,
        text_emit_key: 0x55AA,
        proof_compared_instances: 0,
        strict_verify: true,
    };

    assert_eq!(
        validate_prefix_proof_with_mode(
            Some(&proof),
            true,
            Some((&base, Some(4))),
            Some(&stamp),
            &env,
            None,
            &resized,
            true,
        ),
        PrefixDecision::Admitted {
            prefix_len: 3 * BLOCK,
            suffix_len: 0,
            clean_spans: [UploadCleanSpan::EMPTY; MAX_UPLOAD_CLEAN_SPANS],
            span_count: 0,
            guard_compared: 0,
        }
    );

    // Scale and sRGB changes still fail closed.
    let mut bad_scale = proof;
    bad_scale.scale_bits = 1.5f32.to_bits();
    assert_eq!(
        validate_prefix_proof_with_mode(
            Some(&bad_scale),
            true,
            Some((&base, Some(4))),
            Some(&stamp),
            &env,
            None,
            &resized,
            true,
        ),
        PrefixDecision::Rejected { reason: RejectReason::SurfaceOrEnvChanged, guard_compared: 0 }
    );
    let mut bad_srgb = env;
    bad_srgb.srgb_mode.0 = false;
    assert_eq!(
        validate_prefix_proof_with_mode(
            Some(&proof),
            true,
            Some((&base, Some(4))),
            Some(&stamp),
            &bad_srgb,
            None,
            &resized,
            true,
        ),
        PrefixDecision::Rejected { reason: RejectReason::SurfaceOrEnvChanged, guard_compared: 0 }
    );

    // Exact shadow-diff parity between admitted prefix skip and full diff.
    let (mut held_ref, mut held_fast) = (base.clone(), base);
    let (mut spans_ref, mut spans_fast) = (Vec::new(), Vec::new());
    let (out_ref, cmp_ref) =
        diff_shadow_with(&mut held_ref, &resized, true, Some(&[]), 0, |s, sl| {
            spans_ref.push((s, sl.to_vec()));
        });
    let (out_fast, cmp_fast) =
        diff_shadow_with(&mut held_fast, &resized, true, Some(&[]), 3 * BLOCK, |s, sl| {
            spans_fast.push((s, sl.to_vec()));
        });
    assert_eq!(out_fast, out_ref);
    assert!(cmp_fast < cmp_ref);
    assert_eq!(spans_fast.len(), spans_ref.len());
    for ((s0, a), (s1, b)) in spans_fast.iter().zip(&spans_ref) {
        assert_eq!(s0, s1);
        assert!(same(a, b));
    }
    assert!(same(&held_fast, &held_ref));
}

#[test]
fn height_resize_reclip_retains_compact_glyph_vertices_and_uploads_styles_only() {
    let old_clip = [0.0, 40.0, 800.0, 600.0];
    let new_clip = [0.0, 40.0, 800.0, 640.0];
    let other_clip = [0.0, 40.0, 800.0, 520.0];
    let white = [1.0, 1.0, 1.0, 1.0];
    let muted = [0.6, 0.6, 0.6, 1.0];

    let mut scene = Vec::new();
    scene.push(rect(0.0, 0.0, 800.0, 600.0, 1.0));
    scene.push(inline_layer(old_clip));
    for i in 0..16 {
        scene.push(glyph(16.0 + i as f32 * 8.0, 60.0, white, old_clip));
    }
    scene.push(rect(16.0, 80.0, 40.0, 2.0, 1.0));
    for i in 0..12 {
        let color = if i < 6 { white } else { muted };
        scene.push(glyph(16.0 + i as f32 * 8.0, 96.0, color, old_clip));
    }
    scene.push(Instance::end_layer());

    let mut plan = CompactGlyphPlan::default();
    plan.pack_with_lcd(&scene, false);
    assert_eq!(plan.runs.len(), 2);
    assert_eq!(plan.glyphs.len(), 28);
    assert_eq!(plan.styles.len(), 2);
    let mut prev_glyphs = plan.glyphs.clone();

    // 1. Uniform height-resize reclip: all 28 vertices stay identical; only style clips update.
    let mut reclipped = scene.clone();
    reclipped[0].rect[3] = 640.0;
    reclipped[1] = inline_layer(new_clip);
    assert!(!alters_compact_plan(&scene[0], &reclipped[0]));
    assert!(!alters_compact_plan(&scene[1], &reclipped[1]));
    for inst in &mut reclipped[2..31] {
        if inst.clip == old_clip {
            inst.clip = new_clip;
        }
    }
    let retained = plan.pack_from_with_lcd(&reclipped, 2, false);
    assert_eq!(retained, 28, "all compact glyph vertices must be retained on uniform reclip");
    assert_eq!(
        diff_and_sync_glyph_shadow(&plan.glyphs, &mut prev_glyphs, true, retained),
        None,
        "reclip must upload zero 24 B glyph vertices"
    );
    assert_eq!(plan.styles[0].clip, new_clip);
    assert_eq!(plan.styles[1].clip, new_clip);
    let mut fresh = CompactGlyphPlan::default();
    fresh.pack_with_lcd(&reclipped, false);
    assert_plan_bit_identical(&plan, &fresh, "uniform height-resize reclip");

    // 2. Diverging shared `style_index`: glyphs 0..8 keep `new_clip`, glyphs 8..16 switch to
    //    `other_clip` — must detect bijection break, fail closed, and match fresh pack.
    let mut diverged = reclipped.clone();
    for inst in &mut diverged[10..18] {
        inst.clip = other_clip;
    }
    let retained_div = plan.pack_from_with_lcd(&diverged, 2, false);
    assert_eq!(retained_div, 0, "diverging shared style_index must fail closed to full repack");
    fresh.pack_with_lcd(&diverged, false);
    assert_plan_bit_identical(&plan, &fresh, "diverging shared style_index");
    assert_eq!(plan.styles.len(), 3);

    // 3. Inline-layer transition to non-normal blend mode IS reported by `alters_compact_plan`.
    let blended = inline_layer(new_clip).with_blend_mode(BlendMode::Multiply);
    assert!(alters_compact_plan(&reclipped[1], &blended));
    let non_inline = Instance::begin_layer(
        [0.0, 40.0, 800.0, 600.0],
        new_clip,
        LayerSpec { opacity: 0.5, ..LayerSpec::default() },
    );
    assert!(alters_compact_plan(&reclipped[1], &non_inline));
}

#[test]
fn root_quad_resize_preserves_batch_from_and_bounded_occlusion() {
    let mut base = Vec::with_capacity(200);
    base.push(rect(0.0, 0.0, 1280.0, 720.0, 1.0)); // 0: root bg
    for i in 1..10 {
        base.push(glyph(400.0 + i as f32 * 8.0, 10.0, [1.0; 4], NO_CLIP));
    }
    base.push(inline_layer([0.0, 40.0, 1280.0, 720.0])); // 10: inline fence
    for i in 11..190 {
        base.push(glyph(400.0 + (i % 32) as f32 * 8.0, 60.0, [1.0; 4], NO_CLIP));
    }
    base.push(Instance::end_layer()); // 190: LayerEnd fence
    for i in 191..200 {
        base.push(glyph(40.0 + (i - 191) as f32 * 24.0, 40.0, [1.0; 4], NO_CLIP));
    }

    let mut next = base.clone();
    next[0].rect[3] = 740.0; // root quad resize (keeps RectOpaqueFlatLarge)
    next[10] = inline_layer([0.0, 40.0, 1280.0, 740.0]); // still inline + normal
    // Batch + compact change at 150 (glyph -> image), skipping slot 0 and inline layer 10.
    next[150].params = [2.0, KIND_IMAGE, 0.0, 0.0];

    let mut held = base.clone();
    let scopes = [(10u32, 190u32)];
    let mut tracked = ConsumerFirstDirty::new(true, base.len(), next.len());
    let (diff, _) = diff_with_shadow_from_occ_spans(
        &mut held,
        &next,
        true,
        false,
        Some(&scopes),
        0,
        0,
        &[],
        &mut tracked,
        |_, _| {},
    );
    assert!(diff.rebatch);
    assert_eq!(diff.first_changed, Some(0));
    assert_eq!(tracked.first_batch_changed, Some(150));
    assert_eq!(tracked.first_occ_changed, Some(0));
    assert_eq!(tracked.first_occ_changed_after_zero, Some(10));
    assert_eq!(tracked.first_compact_changed, Some(150));

    // Separate occlusion-tracking check: root-quad resize + occlusion-preserving glyph tint at 150
    // + opaque card at 192 covering glyph 191 yields `first_occ_changed_after_zero == Some(192)`.
    let mut next_occ = base.clone();
    next_occ[0].rect[3] = 740.0;
    next_occ[150].fill[0] = 0.5;
    next_occ[192] = rect(0.0, 0.0, 200.0, 200.0, 1.0);
    let mut held_occ = base.clone();
    let mut tracked_occ = ConsumerFirstDirty::new(true, base.len(), next_occ.len());
    let _ = diff_with_shadow_from_occ_spans(
        &mut held_occ,
        &next_occ,
        true,
        false,
        Some(&scopes),
        0,
        0,
        &[],
        &mut tracked_occ,
        |_, _| {},
    );
    assert_eq!(tracked_occ.first_occ_changed, Some(0));
    assert_eq!(tracked_occ.first_occ_changed_after_zero, Some(192));

    // Incremental batch_tables_from from `first_batch_changed` matches full batch_tables.
    let (mut k_inc, mut b_inc, mut e_inc, mut fl_inc) = (Vec::new(), Vec::new(), Vec::new(), None);
    batch_tables(&mut k_inc, &mut b_inc, &mut e_inc, &mut fl_inc, &base);
    assert!(batch_tables_from(&mut k_inc, &mut b_inc, &mut e_inc, &mut fl_inc, 150, base.len(), &next));
    let (mut k_ref, mut b_ref, mut e_ref, mut fl_ref) = (Vec::new(), Vec::new(), Vec::new(), None);
    batch_tables(&mut k_ref, &mut b_ref, &mut e_ref, &mut fl_ref, &next);
    assert_eq!(k_inc, k_ref);
    assert_eq!(b_inc, b_ref);
    assert_eq!(e_inc.len(), e_ref.len());
    assert_eq!(fl_inc, fl_ref);

    // Bounded occlusion with slot-0 dirty + tail edit at 192 stops at LayerEnd fence 190.
    let mut occ = Occlusion::default();
    occ.rebuild_with_fences(&base, &[]);
    occ.invalidate_slot0_and_from(192);
    occ.ensure_for_test(&next_occ);
    assert_eq!(occ.bounded_rebuilds, 1);
    assert!(occ.last_scanned < next_occ.len());
    assert_eq!(occ.occluded_by(191), Some(192));
    assert_occ_parity(&occ, &next_occ, "root resize + tail occluder");

    // Fullscreen opaque modal at k = 5 (before Layer fence 10) covering slot 0.
    let mut modal_scene = base.clone();
    modal_scene[0] = rect(20.0, 20.0, 800.0, 600.0, 1.0);
    modal_scene[5] = rect(0.0, 0.0, 1280.0, 900.0, 1.0);
    let mut occ_m = Occlusion::default();
    occ_m.rebuild_with_fences(&modal_scene, &[]);
    assert_eq!(occ_m.occluded_by(0), Some(5));

    // Resize slot 0 while staying covered by modal 5.
    modal_scene[0].rect[3] = 640.0;
    occ_m.invalidate_slot0_and_from(modal_scene.len());
    occ_m.ensure_for_test(&modal_scene);
    assert_eq!(occ_m.bounded_rebuilds, 1);
    assert!(occ_m.last_scanned < modal_scene.len());
    assert_eq!(occ_m.occluded_by(0), Some(5));
    assert_occ_parity(&occ_m, &modal_scene, "modal still covers resized slot 0");

    // Grow slot 0 past modal 5 -> becomes visible, then shrink back -> occluded again.
    modal_scene[0] = rect(0.0, 0.0, 1400.0, 1000.0, 1.0);
    occ_m.invalidate_slot0_and_from(modal_scene.len());
    occ_m.ensure_for_test(&modal_scene);
    assert_eq!(occ_m.occluded_by(0), None);
    assert_occ_parity(&occ_m, &modal_scene, "slot 0 outgrows modal 5");

    modal_scene[0] = rect(20.0, 20.0, 800.0, 600.0, 1.0);
    occ_m.invalidate_slot0_and_from(modal_scene.len());
    occ_m.ensure_for_test(&modal_scene);
    assert_eq!(occ_m.occluded_by(0), Some(5));
    assert_occ_parity(&occ_m, &modal_scene, "slot 0 shrinks back under modal 5");

    // Patched span: glyph gamma-only change (`params[3]`) after a root-quad resize must set
    // `rebatch` and record `first_batch_changed` at the glyph slot (bitwise 4-word `params` check).
    let mut patched_next = base.clone();
    patched_next[0].rect[3] = 740.0;
    patched_next[4].params[3] = 1.8;
    let mut patched_held = base.clone();
    let mut scratch = Vec::new();
    let mut p_tracked = ConsumerFirstDirty::new(true, patched_held.len(), patched_next.len());
    let p_diff = write_patched_slots_tracked(
        &mut patched_held,
        &mut scratch,
        &patched_next,
        &[0, 4],
        true,
        Some(&scopes),
        &mut p_tracked,
        |_, _| {},
    );
    assert!(p_diff.rebatch, "glyph gamma-only change in patched span must trigger rebatch");
    assert_eq!(p_tracked.first_batch_changed, Some(4));

    // Modal placed after Layer fence 10 (k = 50) must NOT occlude slot 0.
    let mut fenced_scene = base;
    fenced_scene[0] = rect(20.0, 20.0, 800.0, 600.0, 1.0);
    fenced_scene[50] = rect(0.0, 0.0, 1280.0, 900.0, 1.0);
    let mut occ_f = Occlusion::default();
    occ_f.rebuild_with_fences(&fenced_scene, &[]);
    fenced_scene[0].rect[3] = 620.0;
    occ_f.invalidate_slot0_and_from(fenced_scene.len());
    occ_f.ensure_for_test(&fenced_scene);
    assert_eq!(occ_f.bounded_rebuilds, 1);
    assert_eq!(occ_f.occluded_by(0), None);
    assert_occ_parity(&occ_f, &fenced_scene, "modal after fence must not cover slot 0");
}
