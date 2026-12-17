//! Pure CPU unit tests for incremental `batch_tables_from` parity and `Occlusion` streaming-tail
//! fast-path parity against full `batch_tables` and `Occlusion::rebuild`.

#![forbid(unsafe_code)]

use bytemuck::Zeroable;

use crate::draw::RunKind;
use crate::{
    BatchBind, Instance, KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_GLYPH, KIND_IMAGE, KIND_LAYER_END,
    KIND_RECT, LayerSpec, NO_CLIP,
};

use super::block_hash::{BLOCK, diff_shadow_with_occ};
use super::occlude::{MIN_OCCLUDER_AREA, Occlusion, tail_breaks_empty_occlusion};
use super::surfaces::{batch_tables, batch_tables_from};

fn rect_inst(x: f32, y: f32, w: f32, h: f32, alpha: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.3, 0.5, 0.7, alpha],
        params: [0.0, KIND_RECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn glyph_inst(x: f32, y: f32, page: usize) -> Instance {
    Instance {
        rect: [x, y, 8.0, 12.0],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [0.0, KIND_GLYPH, page as f32, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn image_inst(x: f32, y: f32, page: usize) -> Instance {
    Instance {
        rect: [x, y, 24.0, 24.0],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [page as f32, KIND_IMAGE, 0.0, 0.0],
        uv: [0.0, 0.0, 24.0, 24.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn effect_inst(x: f32) -> Instance {
    Instance {
        rect: [x, 10.0, 32.0, 32.0],
        params: [1.0, KIND_EFFECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn blur_inst(x: f32) -> Instance {
    Instance {
        rect: [x, 20.0, 48.0, 32.0],
        params: [6.0, KIND_BACKDROP_BLUR, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn layer_begin(x: f32) -> Instance {
    Instance::begin_layer([x, 0.0, 64.0, 64.0], NO_CLIP, LayerSpec::default())
}

fn layer_end() -> Instance {
    Instance {
        params: [0.0, KIND_LAYER_END, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn assert_batch_parity(
    prev: &[Instance],
    next: &[Instance],
    first_changed: usize,
    expect_incremental: bool,
    label: &str,
) {
    let mut kinds_inc = Vec::new();
    let mut batches_inc = Vec::new();
    let mut effects_inc = Vec::new();
    let mut first_layer_inc = None;
    batch_tables(
        &mut kinds_inc,
        &mut batches_inc,
        &mut effects_inc,
        &mut first_layer_inc,
        prev,
    );

    let used_inc = batch_tables_from(
        &mut kinds_inc,
        &mut batches_inc,
        &mut effects_inc,
        &mut first_layer_inc,
        first_changed,
        prev.len(),
        next,
    );
    assert_eq!(used_inc, expect_incremental, "{label}: incremental flag mismatch");

    let mut kinds_ref = Vec::new();
    let mut batches_ref = Vec::new();
    let mut effects_ref = Vec::new();
    let mut first_layer_ref = None;
    batch_tables(
        &mut kinds_ref,
        &mut batches_ref,
        &mut effects_ref,
        &mut first_layer_ref,
        next,
    );

    assert_eq!(kinds_inc, kinds_ref, "{label}: RunKind vec mismatch");
    assert_eq!(batches_inc, batches_ref, "{label}: image_batches mismatch");
    assert_eq!(
        first_layer_inc, first_layer_ref,
        "{label}: first_layer mismatch"
    );
    assert_eq!(
        effects_inc.len(),
        effects_ref.len(),
        "{label}: effects len mismatch"
    );
    for (idx, ((at_i, inst_i), (at_r, inst_r))) in
        effects_inc.iter().zip(effects_ref.iter()).enumerate()
    {
        assert_eq!(at_i, at_r, "{label}: effect[{idx}] index mismatch");
        assert_eq!(
            bytemuck::bytes_of(inst_i),
            bytemuck::bytes_of(inst_r),
            "{label}: effect[{idx}] bytes mismatch"
        );
    }
}

#[test]
fn batch_from_matches_full_batch_across_split_batches_effects_and_layers() {
    // Rich baseline with multiple image/glyph batches, effects, backdrop blurs, and layers:
    //   0..2: Image(0) (Rect, Glyph(0))
    //   2..5: Image(2) (Image(2), Effect, Rect)
    //   5..8: Glyph(0) (Glyph(1), Layer, Rect)
    //   8..11: Image(0) (Glyph(0), BackdropBlur, LayerEnd)
    //   11..14: Glyph(1) (Glyph(2), Rect, Effect)
    let prev = vec![
        rect_inst(0.0, 0.0, 16.0, 16.0, 1.0),
        glyph_inst(10.0, 0.0, 0),
        image_inst(20.0, 0.0, 2),
        effect_inst(30.0),
        rect_inst(40.0, 0.0, 100.0, 100.0, 1.0),
        glyph_inst(50.0, 0.0, 1),
        layer_begin(60.0),
        rect_inst(70.0, 0.0, 12.0, 12.0, 1.0),
        glyph_inst(80.0, 0.0, 0),
        blur_inst(90.0),
        layer_end(),
        glyph_inst(100.0, 0.0, 2),
        rect_inst(110.0, 0.0, 12.0, 12.0, 1.0),
        effect_inst(120.0),
    ];

    // 1. Streaming tail append continuing the active Glyph(1) batch, then switching back to Image(0)
    //    via Glyph(0), then switching to Image(3) with a new Effect.
    let mut appended = prev.clone();
    appended.extend([
        rect_inst(130.0, 0.0, 12.0, 12.0, 1.0),
        glyph_inst(140.0, 0.0, 0),
        image_inst(150.0, 0.0, 3),
        effect_inst(160.0),
    ]);
    assert_batch_parity(&prev, &appended, prev.len(), true, "streaming tail append");

    // 2. Streaming tail append keeping the same bind (no new batch created).
    let mut appended_same = prev.clone();
    appended_same.extend([
        rect_inst(130.0, 0.0, 8.0, 8.0, 1.0),
        glyph_inst(140.0, 0.0, 2),
    ]);
    assert_batch_parity(
        &prev,
        &appended_same,
        prev.len(),
        true,
        "streaming tail append same bind",
    );

    // 3. Sweep every split point `fc` across 1..=prev.len(): shrink right at `fc` (splitting a
    //    batch in half, landing on a batch boundary, dropping effects, and dropping `Kind::Layer`).
    for fc in 1..=prev.len() {
        let shrunk = &prev[..fc];
        assert_batch_parity(&prev, shrunk, fc, true, &format!("shrink at fc={fc}"));
    }

    // 4. Mid-batch replacement at every `fc in 1..prev.len()` replacing tail with each kind:
    //    exercises splitting an open batch across `fc`, replacing a boundary bind with a Rect
    //    (merging adjacent batches), replacing `Glyph(0)` after `Image(2)` vs `Glyph(0)` after
    //    `Glyph(1)`, removing `Kind::Layer`, and adding/removing `Effect`/`BackdropBlur`.
    let replacements = [
        rect_inst(200.0, 0.0, 16.0, 16.0, 1.0),
        rect_inst(200.0, 0.0, 120.0, 120.0, 1.0),
        glyph_inst(200.0, 0.0, 0),
        glyph_inst(200.0, 0.0, 1),
        image_inst(200.0, 0.0, 2),
        image_inst(200.0, 0.0, 5),
        effect_inst(200.0),
        blur_inst(200.0),
        layer_begin(200.0),
    ];
    for fc in 1..prev.len() {
        for (ri, &rep) in replacements.iter().enumerate() {
            let mut next = prev[..fc].to_vec();
            next.push(rep);
            next.push(glyph_inst(220.0, 0.0, 0));
            next.push(image_inst(230.0, 0.0, 1));
            assert_batch_parity(
                &prev,
                &next,
                fc,
                true,
                &format!("split-replace fc={fc} rep={ri}"),
            );
        }
    }

    // 5. Fallback cases: `fc == 0`, empty `next`, or invalid `prev_len`.
    assert_batch_parity(&prev, &appended, 0, false, "fc=0 falls back");
    assert_batch_parity(&prev, &[], 0, false, "empty next falls back");
    let mut kinds = Vec::<RunKind>::new();
    let mut batches = Vec::<(std::ops::Range<u32>, BatchBind)>::new();
    let mut effects = Vec::<(u32, Instance)>::new();
    let mut first_layer = None;
    batch_tables(&mut kinds, &mut batches, &mut effects, &mut first_layer, &prev);
    assert!(
        !batch_tables_from(
            &mut kinds,
            &mut batches,
            &mut effects,
            &mut first_layer,
            4,
            prev.len() + 1,
            &appended,
        ),
        "mismatched prev_len must fall back to full batch"
    );
}

fn assert_occlusion_eq(actual: &Occlusion, expected: &Occlusion, len: usize, label: &str) {
    assert_eq!(
        actual.culled_count(),
        expected.culled_count(),
        "{label}: culled_count mismatch"
    );
    assert_eq!(
        actual.is_empty(),
        expected.is_empty(),
        "{label}: occluded_by emptiness mismatch"
    );
    for i in 0..len {
        assert_eq!(
            actual.occluded_by(i),
            expected.occluded_by(i),
            "{label}: occluded_by[{i}] mismatch"
        );
    }
}

#[test]
fn occlusion_streaming_tail_fast_path_matches_full_rebuild() {
    // Baseline scene with zero occluded items (small glyphs + small rects).
    let base: Vec<Instance> = (0..3 * BLOCK)
        .map(|i| glyph_inst((i % 24) as f32 * 10.0, (i / 24) as f32 * 14.0, 0))
        .collect();

    let mut occ = Occlusion::default();
    occ.rebuild_with_fences(&base, &[]);
    assert_eq!(occ.culled_count(), 0);
    assert!(occ.is_valid_empty_for(base.len()));
    let rebuilds_init = occ.rebuilds;

    // 1. Streaming tail append of glyphs, small opaque rects (< MIN_OCCLUDER_AREA), and large
    //    translucent rects (`fill[3] < 1.0`) keeps empty occlusion in O(|tail|) with 0 rebuilds.
    let mut stream_1 = base.clone();
    let mut soft_big = rect_inst(0.0, 0.0, 200.0, 200.0, 1.0);
    soft_big.params[2] = 1.5; // soft edge disqualifies as occluder
    stream_1.extend([
        glyph_inst(10.0, 200.0, 0),
        rect_inst(0.0, 0.0, 40.0, 40.0, 1.0), // 1600 < MIN_OCCLUDER_AREA (4096)
        rect_inst(0.0, 0.0, 200.0, 200.0, 0.8), // translucent
        soft_big,
    ]);
    assert!(
        stream_1[base.len()..]
            .iter()
            .all(|i| !tail_breaks_empty_occlusion(i))
    );

    let mut held = base.clone();
    let (diff_1, _) = diff_shadow_with_occ(&mut held, &stream_1, true, true, None, base.len());
    assert_eq!(diff_1.first_changed, Some(base.len()));
    assert!(
        !diff_1.invalidate_occlusion,
        "non-occluder streaming append must preserve empty occlusion"
    );
    assert!(occ.try_keep_empty_tail(&base, &stream_1, base.len()));
    assert_eq!(occ.rebuilds, rebuilds_init);
    assert!(occ.is_valid_empty_for(stream_1.len()));

    let mut ref_occ = Occlusion::default();
    ref_occ.rebuild_with_fences(&stream_1, &[]);
    assert_occlusion_eq(&occ, &ref_occ, stream_1.len(), "streaming append non-occluders");

    // 2. Tail shrink removing only non-occluders also keeps empty occlusion.
    let shrunk = &stream_1[..base.len() + 1];
    let mut held_shr = stream_1.clone();
    let (diff_shr, _) =
        diff_shadow_with_occ(&mut held_shr, shrunk, true, true, None, base.len());
    assert_eq!(diff_shr.first_changed, Some(shrunk.len()));
    assert!(!diff_shr.invalidate_occlusion);
    assert!(occ.try_keep_empty_tail(&stream_1, shrunk, shrunk.len()));
    assert_eq!(occ.rebuilds, rebuilds_init);
    ref_occ.rebuild_with_fences(shrunk, &[]);
    assert_occlusion_eq(&occ, &ref_occ, shrunk.len(), "streaming shrink non-occluders");

    // 3. Appending a genuine opaque occluder (`>= MIN_OCCLUDER_AREA && fill[3] == 1.0`) MUST
    //    invalidate empty occlusion so full rebuild culls covered glyphs.
    let mut with_modal = shrunk.to_vec();
    let modal = rect_inst(0.0, 0.0, 128.0, 128.0, 1.0);
    assert!(modal.rect[2] * modal.rect[3] >= MIN_OCCLUDER_AREA);
    assert!(tail_breaks_empty_occlusion(&modal));
    with_modal.push(modal);

    let mut held_modal = shrunk.to_vec();
    let (diff_modal, _) =
        diff_shadow_with_occ(&mut held_modal, &with_modal, true, true, None, shrunk.len());
    assert_eq!(diff_modal.first_changed, Some(shrunk.len()));
    assert!(
        diff_modal.invalidate_occlusion,
        "appended opaque occluder must invalidate empty occlusion"
    );
    assert!(!occ.try_keep_empty_tail(shrunk, &with_modal, shrunk.len()));
    occ.rebuild_with_fences(&with_modal, &[]);
    ref_occ.rebuild_with_fences(&with_modal, &[]);
    assert!(occ.culled_count() > 0);
    assert_occlusion_eq(&occ, &ref_occ, with_modal.len(), "appended modal occluder");

    // 4. Once `culled_count > 0`, `try_keep_empty_tail` must refuse to run.
    let mut after_modal = with_modal.clone();
    after_modal.push(glyph_inst(500.0, 500.0, 0));
    assert!(!occ.is_valid_empty_for(with_modal.len()));
    assert!(!occ.try_keep_empty_tail(&with_modal, &after_modal, with_modal.len()));

    // 5. Subtle soundness case: an UNCHANGED opaque occluder exists in `prev[fc..]` (covering
    //    nothing in `prev`), and `instances[fc]` moves underneath it. Because `prev[fc..]`
    //    contains that occluder, both `diff_shadow_with_occ` and `try_keep_empty_tail` MUST
    //    invalidate and fall back to full rebuild so `instances[fc]` is culled.
    let mut tricky_prev = vec![
        glyph_inst(500.0, 500.0, 0),
        rect_inst(500.0, 500.0, 10.0, 10.0, 1.0), // fc = 1
        glyph_inst(520.0, 500.0, 0),
        rect_inst(0.0, 0.0, 160.0, 160.0, 1.0), // unchanged occluder at idx 3 > fc
    ];
    let mut tricky_occ = Occlusion::default();
    tricky_occ.rebuild_with_fences(&tricky_prev, &[]);
    assert_eq!(tricky_occ.culled_count(), 0);
    assert!(tricky_occ.is_valid_empty_for(tricky_prev.len()));

    let mut tricky_next = tricky_prev.clone();
    tricky_next[1] = rect_inst(20.0, 20.0, 10.0, 10.0, 1.0); // now covered by idx 3!
    tricky_next.push(glyph_inst(600.0, 600.0, 0));
    let mut held_tricky = tricky_prev.clone();
    let (diff_tricky, _) =
        diff_shadow_with_occ(&mut held_tricky, &tricky_next, true, true, None, 0);
    assert_eq!(diff_tricky.first_changed, Some(1));
    assert!(
        diff_tricky.invalidate_occlusion,
        "unchanged occluder in tail [fc..] must invalidate empty occlusion"
    );
    assert!(!tricky_occ.try_keep_empty_tail(&tricky_prev, &tricky_next, 1));
    tricky_occ.rebuild_with_fences(&tricky_next, &[]);
    assert_eq!(tricky_occ.culled_count(), 1);
    assert_eq!(tricky_occ.occluded_by(1), Some(3));

    // 6. Pure inline `Kind::Layer` / `Kind::LayerEnd` markers without occluders preserve empty
    //    occlusion, while non-inline or occlusion-disabling layers must still fall back.
    tricky_prev.truncate(3);
    tricky_occ.rebuild_with_fences(&tricky_prev, &[]);
    assert!(tricky_occ.is_valid_empty_for(tricky_prev.len()));
    let mut with_inline_layer = tricky_prev.clone();
    with_inline_layer.push(layer_begin(0.0));
    with_inline_layer.push(layer_end());
    assert!(tricky_occ.try_keep_empty_tail(&tricky_prev, &with_inline_layer, tricky_prev.len()));
    ref_occ.rebuild_with_fences(&with_inline_layer, &[]);
    assert_occlusion_eq(&tricky_occ, &ref_occ, with_inline_layer.len(), "pure inline layer tail");

    let mut with_opacity_layer = with_inline_layer.clone();
    with_opacity_layer.push(Instance::begin_layer(
        [0.0, 0.0, 64.0, 64.0],
        NO_CLIP,
        LayerSpec { opacity: 0.5, ..LayerSpec::default() },
    ));
    with_opacity_layer.push(layer_end());
    assert!(!tricky_occ.try_keep_empty_tail(
        &with_inline_layer,
        &with_opacity_layer,
        with_inline_layer.len(),
    ));
}

#[cfg(not(target_arch = "wasm32"))]
fn test_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
        && let Ok(pair) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
    {
        return Some(pair);
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = rune_gpu::Backends::NOOP;
        descriptor.backend_options.noop.enable = true;
        let instance = rune_gpu::Instance::new(descriptor);
        let adapter =
            rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
                .ok()?;
        rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default())).ok()
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

/// Verifies `Renderer::prepare` flushes pending CPU-only `COVERAGE_LCD_BGR` fills strictly before
/// uploading glyph atlas pages so frame 1 after CPU-to-GPU handover uploads the flushed BGR masks
/// immediately instead of leaving page 0 dirty until frame 2.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn prepare_flushes_pending_bgr_masks_before_gpu_atlas_upload() {
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let Ok(mut renderer) =
        crate::Renderer::try_new(&device, rune_gpu::TextureFormat::Bgra8UnormSrgb)
    else {
        return;
    };

    rune_text::note_dual_source(true);
    let style = rune_core::TextStyle::new(15.0, 400.0);
    let sample = "Hemp Quick Brown";

    let mut text = rune_text::TextSystem::default();
    let _c1 = text.set_respect_user_font_smoothing(false);
    text.atlas
        .outlines
        .set_support(rune_text::outline::Support::MasksOnly);
    text.set_font_smoothing(rune_text::FontSmoothing::WindfoilRgb);
    assert!(text.set_subpixel_order(rune_text::SubpixelOrder::Bgr));
    let mut quads = Vec::new();
    text.glyphs(sample, style, 1.0, [10.0, 20.0], &mut quads);
    assert!(!quads.is_empty());
    assert!(text.atlas.has_pending_fills());
    assert!(!text.atlas.page_needs_upload(0));

    let mut sync_ref = rune_text::TextSystem::default();
    let _c2 = sync_ref.set_respect_user_font_smoothing(false);
    sync_ref
        .atlas
        .outlines
        .set_support(rune_text::outline::Support::Drawn);
    sync_ref.set_font_smoothing(rune_text::FontSmoothing::WindfoilRgb);
    assert!(sync_ref.set_subpixel_order(rune_text::SubpixelOrder::Bgr));
    let mut ref_quads = Vec::new();
    sync_ref.glyphs(sample, style, 1.0, [10.0, 20.0], &mut ref_quads);
    assert_eq!(quads.len(), ref_quads.len());

    let gen_before = renderer.layers_fx().atlas_content_gen;
    renderer.prepare(&device, &queue, &mut text.atlas, &[], (320, 200));

    assert!(
        !text.atlas.has_pending_fills(),
        "prepare must drain all pending BGR fills"
    );
    assert!(
        !text.atlas.page_needs_upload(0),
        "flushed BGR masks must be uploaded during frame-1 prepare, not left dirty for frame 2"
    );
    assert!(
        renderer.layers_fx().atlas_content_gen > gen_before,
        "frame-1 upload of flushed BGR masks must advance atlas_content_gen"
    );

    let got_alpha = text.atlas.read_page_alpha(0);
    let ref_alpha = sync_ref.atlas.read_page_alpha(0);
    let stride = rune_text::ATLAS_SIZE as usize;
    for (q, rq) in quads.iter().zip(&ref_quads) {
        let [ux, uy] = q.atlas_uv();
        let [rx, ry] = rq.atlas_uv();
        let w = q.rect[2].round() as u32 * 3;
        let h = q.rect[3].round() as u32;
        for row in 0..h {
            let gs = (uy as u32 + row) as usize * stride + ux as usize;
            let rs = (ry as u32 + row) as usize * stride + rx as usize;
            assert_eq!(
                &got_alpha[gs..gs + w as usize],
                &ref_alpha[rs..rs + w as usize],
                "flushed BGR mask bytes must match synchronous Drawn BGR bit-for-bit"
            );
        }
    }
}
