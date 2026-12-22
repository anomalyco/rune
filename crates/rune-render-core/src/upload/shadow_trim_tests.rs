//! Unit tests for active/idle `Baseline::Shadow` and `Baseline::Hashes` slack trimming.

#![forbid(unsafe_code)]

use std::time::Duration;

use bytemuck::Zeroable;

use super::super::block_hash::{
    BLOCK, Baseline, BlockDigest, SHADOW_QUIET_AFTER, SHADOW_SHRINK_FRAMES, SHADOW_SHRINK_MIN_CAP,
    same,
};
use super::super::image_fast::SpanImageScan;
use super::super::prefix::ShadowPrefixStamp;
use super::{HashesWake, Uploads};
use crate::{DeviceKey, Instance, KIND_RECT, NO_CLIP};

fn rect_inst(x: f32, y: f32) -> Instance {
    Instance {
        rect: [x, y, 8.0, 8.0],
        fill: [1.0, 0.0, 0.0, 1.0],
        params: [0.0, KIND_RECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

#[test]
fn active_shadow_trim_reclaims_slack_above_15_percent_to_6_25_percent_without_thrash() {
    let mut vec = Vec::with_capacity(16_384);
    for i in 0..9_000 {
        vec.push(rect_inst((i % 64) as f32, (i / 64) as f32));
    }
    let mut baseline = Baseline::shadow(vec, Some(7));
    assert!(
        baseline.shrink_if_oversized(),
        "16,384 cap for 9,000 live exceeds 15% slack threshold"
    );
    let cap = match &baseline {
        Baseline::Shadow {
            instances,
            held_paint,
            ..
        } => {
            assert_eq!(*held_paint, Some(7));
            assert_eq!(instances.len(), 9_000);
            instances.capacity()
        }
        _ => panic!("active trim must preserve Baseline::Shadow"),
    };
    assert!(
        (9_000..=10_000).contains(&cap),
        "shrunk cap should land near 6.25% headroom (9,562), got {cap}"
    );
    assert!(
        !baseline.shrink_if_oversized(),
        "repeat trim at 6.25% headroom must not thrash"
    );

    // Exact 1.15x boundary stays untouched; 1.20x shrinks down to 1.0625x.
    let mut at_boundary = Vec::with_capacity(11_500);
    for i in 0..10_000 {
        at_boundary.push(rect_inst((i % 64) as f32, (i / 64) as f32));
    }
    let mut boundary_base = Baseline::shadow(at_boundary, None);
    assert!(
        !boundary_base.shrink_if_oversized(),
        "exact 1.15x capacity must not trigger shrink",
    );

    let mut mild_slack = Vec::with_capacity(12_000);
    for i in 0..10_000 {
        mild_slack.push(rect_inst((i % 64) as f32, (i / 64) as f32));
    }
    let mut mild_base = Baseline::shadow(mild_slack, None);
    assert!(
        mild_base.shrink_if_oversized(),
        "1.20x capacity (> 1.15x) must shrink to 1.0625x",
    );
    let mild_cap = match &mild_base {
        Baseline::Shadow { instances, .. } => {
            assert_eq!(instances.len(), 10_000);
            instances.capacity()
        }
        _ => panic!("mild-slack active shadow must stay Shadow"),
    };
    assert!(
        (10_000..=10_800).contains(&mild_cap),
        "1.20x shadow should shrink near 10,625 (1.0625x), got {mild_cap}",
    );
    assert!(
        !mild_base.shrink_if_oversized(),
        "repeat trim after 1.0625x shrink must not thrash",
    );

    // Small active scene (200 live after 1,024 peak) trims to the 256-slot floor + 6.25% headroom.
    let mut small = Vec::with_capacity(1_024);
    for i in 0..200 {
        small.push(rect_inst(i as f32, 0.0));
    }
    let mut small_base = Baseline::shadow(small, None);
    assert!(small_base.shrink_if_oversized());
    let small_cap = match &small_base {
        Baseline::Shadow { instances, .. } => {
            assert_eq!(instances.len(), 200);
            instances.capacity()
        }
        _ => panic!("small active shadow must stay Shadow"),
    };
    assert!(
        (256..=294).contains(&small_cap),
        "small shadow cap must shrink near 272 (256 * 1.0625), got {small_cap}"
    );
    assert!(
        !small_base.shrink_if_oversized(),
        "repeat trim on small shadow must not thrash"
    );
}

#[test]
fn empty_shadow_and_empty_digests_free_capacity_to_zero() {
    let mut shadow = Baseline::shadow(Vec::with_capacity(2_048), Some(1));
    assert!(shadow.heap_bytes() > 0);
    assert!(shadow.shrink_if_oversized());
    assert_eq!(shadow.heap_bytes(), 0);
    assert!(
        !shadow.shrink_if_oversized(),
        "repeat trim on 0-cap shadow is a no-op"
    );

    let mut hashes = Baseline::Hashes {
        digests: Vec::with_capacity(128),
        gpu_len: 0,
        wake: HashesWake::Fresh,
    };
    assert!(hashes.heap_bytes() > 0);
    assert!(hashes.shrink_digests());
    assert_eq!(hashes.heap_bytes(), 0);
    assert!(
        !hashes.shrink_digests(),
        "repeat trim on 0-cap hashes is a no-op"
    );
}

#[test]
fn shrink_digests_reclaims_slack_above_1_5x_floor() {
    let mut digests = Vec::with_capacity(64);
    digests.resize(32, BlockDigest::ZERO);
    let mut hashes = Baseline::Hashes {
        digests,
        gpu_len: 32 * BLOCK,
        wake: HashesWake::Fresh,
    };
    assert!(
        hashes.shrink_digests(),
        "64 cap > 32 * 1.5 (48) must shrink"
    );
    let cap = match &hashes {
        Baseline::Hashes {
            digests, gpu_len, ..
        } => {
            assert_eq!(*gpu_len, 32 * BLOCK);
            assert_eq!(digests.len(), 32);
            digests.capacity()
        }
        _ => panic!("must stay Baseline::Hashes"),
    };
    assert!(
        (32..=48).contains(&cap),
        "shrunk digest cap must be <= 48, got {cap}"
    );
    assert!(
        !hashes.shrink_digests(),
        "repeat digest shrink must not thrash"
    );
}

#[test]
fn trim_unused_shadow_shrinks_active_clears_scratch_and_demotes_when_quiet() {
    assert_eq!(SHADOW_QUIET_AFTER, Duration::from_secs(1));

    let mut uploads = Uploads::default();
    let mut vec = Vec::with_capacity(4_096);
    for i in 0..1_000 {
        vec.push(rect_inst((i % 32) as f32, (i / 32) as f32));
    }
    let before_install = rune_core::time::now();
    uploads.baseline = Baseline::shadow(vec, Some(3));
    let after_install = rune_core::time::now();
    uploads.promoted = Vec::with_capacity(512);
    uploads.dirty_spans = Vec::with_capacity(64);
    uploads.dirty_spans.push((0..16, SpanImageScan::Unknown));

    assert!(
        !uploads.trim_unused_shadow(before_install),
        "recent shadow must trim slack without demoting before SHADOW_QUIET_AFTER",
    );
    assert_eq!(uploads.shadow_len(), 1_000);
    assert!(
        uploads.shadow_capacity() <= 1_150,
        "oversized active shadow must trim slack to 1.0625x headroom, got cap {}",
        uploads.shadow_capacity(),
    );
    assert_eq!(uploads.promoted_capacity(), 0);
    assert_eq!(uploads.dirty_spans.capacity(), 0);

    assert!(
        uploads.trim_unused_shadow(after_install + SHADOW_QUIET_AFTER),
        "quiet shadow past SHADOW_QUIET_AFTER must demote to Baseline::Hashes",
    );
    assert_eq!(uploads.shadow_capacity(), 0);
    assert!(uploads.shadow_stamp.is_none());
    assert_eq!(uploads.hash_block_count(), 1_000usize.div_ceil(BLOCK));
    assert!(
        !uploads.trim_unused_shadow(after_install + SHADOW_QUIET_AFTER * 2),
        "already-demoted Hashes must not demote twice",
    );
}

#[test]
fn clear_transient_scratch_shrinks_non_empty_lists_with_deadband_and_syncs_gauge() {
    let mut uploads = Uploads::default();
    let now = rune_core::time::now();

    // Exact 1.5x capacity stays inside the deadband (no shrink).
    uploads.lists = Vec::with_capacity(1_500);
    for i in 0..1_000 {
        uploads
            .lists
            .push(rect_inst((i % 32) as f32, (i / 32) as f32));
    }
    uploads.trim_unused_shadow(now);
    assert_eq!(
        uploads.lists.capacity(),
        1_500,
        "1.5x lists capacity must stay untouched inside the >1.5x -> 1.25x deadband",
    );

    // Oversized capacity (> 1.5x) shrinks to 1.25x headroom and syncs the gauge.
    uploads.lists.reserve_exact(4_096 - uploads.lists.len());
    assert!(uploads.lists.capacity() >= 4_096);
    uploads.sync_gauge();
    let gauge_before = uploads.gauge.bytes();

    uploads.trim_unused_shadow(now);
    assert_eq!(uploads.lists.len(), 1_000);
    let cap = uploads.lists.capacity();
    assert!(
        (1_000..=1_250).contains(&cap),
        "non-empty oversized lists must shrink to 1.25x headroom (1,250), got {cap}",
    );
    if procwatch::gauges_enabled() {
        let expected = cap * size_of::<Instance>() + uploads.occlusion.heap_bytes();
        assert_eq!(uploads.gauge.bytes(), expected);
        assert!(uploads.gauge.bytes() < gauge_before);
    }

    // Repeat trim and a 1-element shrink stay inside the deadband (zero oscillation).
    uploads.trim_unused_shadow(now);
    assert_eq!(uploads.lists.capacity(), cap);
    uploads.lists.pop();
    uploads.trim_unused_shadow(now);
    assert_eq!(uploads.lists.capacity(), cap);

    // Emptied lists still release all capacity and sync the gauge.
    uploads.lists.clear();
    uploads.trim_unused_shadow(now);
    assert_eq!(uploads.lists.capacity(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(uploads.gauge.bytes(), uploads.occlusion.heap_bytes());
    }
}

#[test]
fn hashes_wake_skips_one_noop_expose_and_restores_shadow_on_second_or_mutation() {
    let mut wake = HashesWake::Fresh;
    assert!(
        !wake.on_ui_frame(false),
        "first identical no-op UI wake redraw stays in Baseline::Hashes",
    );
    assert_eq!(wake, HashesWake::SeenNoop);
    assert!(
        wake.on_ui_frame(false),
        "second consecutive UI redraw restores Baseline::Shadow for partial Damage",
    );

    let mut fresh_mutated = HashesWake::Fresh;
    assert!(
        fresh_mutated.on_ui_frame(true),
        "any mutated or resized UI frame restores Baseline::Shadow immediately",
    );
}

#[test]
fn give_back_rect_and_instances_release_all_upload_scratch_and_baseline() {
    let mut uploads = Uploads::default();
    uploads.atlas_rect = vec![7u8; 4_096];
    uploads.lists = vec![rect_inst(0.0, 0.0); 128];
    uploads.promoted = Vec::with_capacity(64);
    uploads.dirty_spans = vec![(0..8, SpanImageScan::Unknown)];
    uploads.baseline = Baseline::shadow(vec![rect_inst(1.0, 2.0); 32], Some(9));
    let gen_before = uploads.buffer_gen;

    uploads.give_back_rect();
    assert_eq!(uploads.atlas_rect.capacity(), 0);
    assert_eq!(uploads.lists.capacity(), 0);
    assert_eq!(uploads.promoted_capacity(), 0);
    assert_eq!(uploads.dirty_spans.capacity(), 0);

    uploads.give_back_instances();
    assert!(matches!(uploads.baseline, Baseline::Empty));
    assert_eq!(uploads.shadow_capacity(), 0);
    assert_ne!(uploads.buffer_gen, gen_before);
    uploads.trim();
    uploads.trim_oversized();
    assert!(!uploads.has_oversized_in_flight());
}

#[test]
fn reclamation_entry_points_exist_across_native_and_wasm32() {
    type GiveBackFn = fn(
        &mut crate::Renderer,
        bool,
        &mut rune_core::HashMap<u64, u64>,
        &crate::ImageAtlas,
    ) -> bool;
    type TrimUnusedFn =
        fn(&mut crate::Renderer, &mut rune_core::HashMap<u64, u64>, &crate::ImageAtlas);
    let _give_back: GiveBackFn = crate::Renderer::give_back;
    let _trim_unused: TrimUnusedFn = crate::Renderer::trim_unused;
    let _trim_uploads: fn(&crate::Renderer) = crate::Renderer::trim_uploads;
    let _drop_shaders: fn(&mut crate::Renderer) = crate::Renderer::drop_shader_modules;
    let _clear_images: fn(&mut crate::Renderer) -> bool = crate::Renderer::clear_images;
    let _prune_images: fn(&mut crate::Renderer, &crate::ImageAtlas) -> bool =
        crate::Renderer::prune_images;
    let _sync_outlines: fn(&mut crate::Renderer, u32) = crate::Renderer::sync_outline_used_rows;
    let _sync_atlas: fn(&mut crate::Renderer, &dyn crate::GlyphAtlas) = crate::Renderer::sync_atlas_used_rows;
}

fn sample_shadow_stamp() -> ShadowPrefixStamp {
    ShadowPrefixStamp {
        device_key: DeviceKey::next(),
        buffer_gen: 3,
        buffer_size: (32_768 * size_of::<Instance>()) as u64,
        buffer_capacity: 32_768,
        stream_gen: 11,
        atlas_resets: 2,
        atlas_binding_gen: 5,
        atlas_page_count: 1,
        atlas_structural_gen: 9,
        lcd_frame: false,
        text_emit_key: 0xABCD_1234,
        image_epoch: 4,
        scale_bits: 2.0f32.to_bits(),
        paint_vp_bits: [800.0f32.to_bits(), 600.0f32.to_bits()],
        target_viewport: (800, 600),
        srgb_mode: (true, true, [0.0f32.to_bits(), 0.0f32.to_bits()]),
        nonlayered: true,
        has_effect_or_backdrop: false,
    }
}

fn set_shadow_len(uploads: &mut Uploads, len: usize) {
    let Baseline::Shadow { instances, .. } = &mut uploads.baseline else {
        panic!("expected active Baseline::Shadow");
    };
    if len <= instances.len() {
        instances.truncate(len);
    } else {
        let start = instances.len();
        instances.reserve_exact(len - start);
        for i in start..len {
            instances.push(rect_inst((i % 64) as f32, (i / 64) as f32));
        }
    }
}

#[test]
fn active_shadow_hysteresis_shrinks_on_64th_small_frame_preserving_baseline_and_gauge() {
    assert_eq!(SHADOW_SHRINK_FRAMES, 64);
    assert_eq!(SHADOW_SHRINK_MIN_CAP, 2_048);

    let mut uploads = Uploads::default();
    let mut vec = Vec::with_capacity(32_768);
    for i in 0..32_768 {
        vec.push(rect_inst((i % 128) as f32, (i / 128) as f32));
    }
    vec.truncate(640);
    let expected = vec.clone();
    let stamp = sample_shadow_stamp();
    uploads.baseline = Baseline::shadow(vec, Some(42));
    uploads.shadow_stamp = Some(stamp);
    let gen_before = uploads.buffer_gen;
    let seq_before = uploads.prepare_seq;
    let peak_cap = uploads.shadow_capacity();
    assert!(peak_cap >= 32_768);
    uploads.sync_gauge();
    let gauge_before = uploads.gauge.bytes();

    // 63 consecutive small active frames after a 32,768-instance peak must not shrink yet.
    for frame in 1..SHADOW_SHRINK_FRAMES {
        assert!(
            !uploads.record_shadow_usage(expected.len()),
            "frame {frame} must not shrink before {SHADOW_SHRINK_FRAMES} consecutive small frames",
        );
        assert_eq!(uploads.shadow_capacity(), peak_cap);
        assert_eq!(uploads.shadow_stamp, Some(stamp));
        if procwatch::gauges_enabled() {
            assert_eq!(uploads.gauge.bytes(), gauge_before);
        }
    }

    // The 64th consecutive small frame shrinks in place toward (640 * 2).max(1_024) = 1_280,
    // preserving held contents, held_paint, shadow_stamp, and updating the heap gauge.
    assert!(uploads.record_shadow_usage(expected.len()));
    let shrunk_cap = uploads.shadow_capacity();
    assert!(
        (1_280..=2_048).contains(&shrunk_cap),
        "shrunk shadow cap should land near 1,280 (<= 2,048), got {shrunk_cap}",
    );
    match &uploads.baseline {
        Baseline::Shadow {
            instances,
            held_paint,
            ..
        } => {
            assert_eq!(*held_paint, Some(42));
            assert_eq!(instances.len(), expected.len());
            assert!(same(instances, &expected));
        }
        _ => panic!("hysteresis shrink must preserve Baseline::Shadow"),
    }
    assert_eq!(uploads.shadow_stamp, Some(stamp));
    assert_eq!(uploads.buffer_gen, gen_before);
    assert_eq!(uploads.prepare_seq, seq_before);
    assert_eq!((uploads.shadow_small_frames, uploads.shadow_small_peak), (0, 0));
    if procwatch::gauges_enabled() {
        let expected_bytes = shrunk_cap * size_of::<Instance>() + uploads.occlusion.heap_bytes();
        assert_eq!(uploads.gauge.bytes(), expected_bytes);
        assert!(uploads.gauge.bytes() < gauge_before);
    }

    // Steady-state small frames must not oscillate or re-shrink.
    for _ in 0..(SHADOW_SHRINK_FRAMES as usize * 2) {
        assert!(!uploads.record_shadow_usage(expected.len()));
        assert_eq!(uploads.shadow_capacity(), shrunk_cap);
    }
}

#[test]
fn active_shadow_hysteresis_tracks_window_peak_resets_on_boundary_and_respects_floor() {
    let mut uploads = Uploads::default();
    let mut vec = Vec::with_capacity(32_768);
    for i in 0..1_000 {
        vec.push(rect_inst((i % 64) as f32, (i / 64) as f32));
    }
    uploads.baseline = Baseline::shadow(vec, Some(7));
    let peak_cap = uploads.shadow_capacity();

    // 63 small frames followed by an exact 1/4-capacity frame reset the streak without shrinking.
    for _ in 1..SHADOW_SHRINK_FRAMES {
        assert!(!uploads.record_shadow_usage(1_000));
    }
    let quarter = peak_cap.div_ceil(4);
    set_shadow_len(&mut uploads, quarter);
    assert!(!uploads.record_shadow_usage(quarter));
    assert_eq!(uploads.shadow_capacity(), peak_cap);
    assert_eq!((uploads.shadow_small_frames, uploads.shadow_small_peak), (0, 0));

    // A full 64-frame streak with a 2,000-instance peak targets (2,000 * 2).max(1,024) = 4,000
    // and stays idle afterward without oscillating at 2,000.
    set_shadow_len(&mut uploads, 2_000);
    assert!(!uploads.record_shadow_usage(2_000));
    set_shadow_len(&mut uploads, 1_000);
    for _ in 2..SHADOW_SHRINK_FRAMES {
        assert!(!uploads.record_shadow_usage(1_000));
        assert_eq!(uploads.shadow_capacity(), peak_cap);
    }
    assert!(uploads.record_shadow_usage(1_000));
    let mid_cap = uploads.shadow_capacity();
    assert!(
        (4_000..8_000).contains(&mid_cap),
        "expected cap in [4_000, 8_000) for window peak 2,000, got {mid_cap}",
    );
    set_shadow_len(&mut uploads, 2_000);
    for _ in 0..SHADOW_SHRINK_FRAMES {
        assert!(!uploads.record_shadow_usage(2_000));
    }
    assert_eq!(uploads.shadow_capacity(), mid_cap);

    // A tiny active scene after a peak respects the 1,024-slot floor, and capacity <= 2,048 stays
    // untouched.
    let mut tiny = Vec::with_capacity(32_768);
    tiny.resize(64, rect_inst(1.0, 2.0));
    uploads.baseline = Baseline::shadow(tiny, None);
    uploads.reset_shadow_hysteresis();
    for _ in 1..SHADOW_SHRINK_FRAMES {
        assert!(!uploads.record_shadow_usage(64));
    }
    assert!(uploads.record_shadow_usage(64));
    let floor_cap = uploads.shadow_capacity();
    assert!(
        (1_024..=SHADOW_SHRINK_MIN_CAP).contains(&floor_cap),
        "tiny scene must shrink to [1_024, {SHADOW_SHRINK_MIN_CAP}], got {floor_cap}",
    );
    for _ in 0..SHADOW_SHRINK_FRAMES {
        assert!(!uploads.record_shadow_usage(64));
    }
    assert_eq!(uploads.shadow_capacity(), floor_cap);

    // Non-oversized cap at the exact SHADOW_SHRINK_MIN_CAP threshold never shrinks, and
    // forget_instances clears any in-progress streak.
    let mut at_min = Vec::with_capacity(SHADOW_SHRINK_MIN_CAP);
    at_min.resize(64, rect_inst(1.0, 2.0));
    if at_min.capacity() == SHADOW_SHRINK_MIN_CAP {
        uploads.baseline = Baseline::shadow(at_min, None);
        for _ in 0..=SHADOW_SHRINK_FRAMES {
            assert!(!uploads.record_shadow_usage(64));
        }
        assert_eq!(uploads.shadow_capacity(), SHADOW_SHRINK_MIN_CAP);
    }

    let mut pending = Vec::with_capacity(32_768);
    pending.resize(64, rect_inst(0.0, 0.0));
    uploads.baseline = Baseline::shadow(pending, Some(1));
    assert!(!uploads.record_shadow_usage(64));
    assert_eq!((uploads.shadow_small_frames, uploads.shadow_small_peak), (1, 64));
    uploads.forget_instances();
    assert_eq!((uploads.shadow_small_frames, uploads.shadow_small_peak), (0, 0));
}

#[cfg(not(target_arch = "wasm32"))]
#[path = "."]
mod flat_shadows_tests {
    use bytemuck::Zeroable;
    use rune_staging::Staging;

    use crate::draw::glyph_pack::GlyphPackStats;
    use crate::draw::runs::RunKind;
    use crate::{Instance, KIND_SHADOW, NO_CLIP};

    #[allow(dead_code)]
    fn set_pipeline_preserving_style_block(
        _state: &mut crate::pass::PassRenderState,
        _renderer_id: u64,
        _pipeline_addr: usize,
    ) -> bool {
        false
    }

    #[allow(dead_code, clippy::duplicate_mod)]
    #[path = "../draw/flat_shadows.rs"]
    mod flat_shadows;

    pub(super) fn test_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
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

    fn shadow_inst(x: f32) -> Instance {
        Instance {
            rect: [x, 0.0, 8.0, 8.0],
            fill: [0.0, 0.0, 0.0, 0.5],
            params: [0.0, KIND_SHADOW, 4.0, 1.0],
            clip: NO_CLIP,
            ..Zeroable::zeroed()
        }
    }

    #[test]
    fn shrink_vec_2x_enforces_floor_and_hysteresis_without_thrash() {
        assert_eq!(flat_shadows::MIN_SLOTS, 16);
        assert_eq!(flat_shadows::MIN_BUFFER_BYTES, 16 * std::mem::size_of::<Instance>() as u64);

        let mut small: Vec<u32> = Vec::with_capacity(32);
        let small_cap = small.capacity();
        flat_shadows::shrink_vec_2x(&mut small, 16);
        assert_eq!(small.capacity(), small_cap, "capacity at exact 2x floor must stay warm");

        let mut over: Vec<u32> = Vec::with_capacity(64);
        flat_shadows::shrink_vec_2x(&mut over, 16);
        assert!((16..64).contains(&over.capacity()), "capacity above 2x floor must shrink: {}", over.capacity());
        let settled = over.capacity();
        flat_shadows::shrink_vec_2x(&mut over, 16);
        assert_eq!(over.capacity(), settled, "repeat shrink at floor must not thrash");

        let mut active: Vec<u32> = Vec::with_capacity(128);
        active.resize(64, 1);
        let active_cap = active.capacity();
        flat_shadows::shrink_vec_2x(&mut active, 16);
        assert_eq!(active.capacity(), active_cap, "capacity at exact 2x live len must stay warm");
        active.truncate(32);
        flat_shadows::shrink_vec_2x(&mut active, 16);
        assert!((32..active_cap).contains(&active.capacity()), "capacity above 2x live len must shrink");
    }

    #[test]
    fn flat_shadows_shrink_reclaims_burst_and_forces_reupload() {
        let Some((device, queue)) = test_device_and_queue() else {
            return;
        };
        let staging = Staging::new(&device, &queue);
        let inst_bytes = std::mem::size_of::<Instance>();
        let mut slot = None;

        flat_shadows::sync_slot(&mut slot, &device, &staging, &[]);
        assert!(slot.is_none(), "empty frame must not allocate FlatShadows");

        // Burst to 256 shadows (32 KiB GPU buffer).
        let burst: Vec<Instance> = (0..256).map(|i| shadow_inst(i as f32 * 4.0)).collect();
        flat_shadows::sync_slot(&mut slot, &device, &staging, &burst);
        assert_eq!(slot.as_ref().and_then(|fs| fs.allocated_gpu_bytes()), Some(256 * inst_bytes as u64));
        assert!(!slot.as_mut().unwrap().shrink_if_oversized(&device));

        // 129 shadows sit inside both GPU 4x and CPU 2x hysteresis: nothing shrinks or dirties.
        flat_shadows::sync_slot(&mut slot, &device, &staging, &burst[..129]);
        let (slots_mid, lowered_mid, prev_mid) = {
            let fs = slot.as_ref().unwrap();
            (fs.slots.capacity(), fs.lowered.capacity(), fs.prev.capacity())
        };
        assert!(!slot.as_mut().unwrap().shrink_if_oversized(&device));
        {
            let fs = slot.as_ref().unwrap();
            assert_eq!(fs.allocated_gpu_bytes(), Some(256 * inst_bytes as u64));
            assert_eq!((fs.slots.capacity(), fs.lowered.capacity(), fs.prev.capacity()), (slots_mid, lowered_mid, prev_mid));
            assert!(!fs.dirty);
        }

        // 65 shadows stay below GPU immediate 4x shrink (65 * 4 = 260 > 256).
        flat_shadows::sync_slot(&mut slot, &device, &staging, &burst[..65]);
        assert!(!slot.as_mut().unwrap().shrink_if_oversized(&device));
        assert_eq!(slot.as_ref().and_then(|fs| fs.allocated_gpu_bytes()), Some(256 * inst_bytes as u64));
        assert!(!slot.as_ref().unwrap().dirty);

        // 8 shadows trigger immediate 4x GPU shrink to the 16-shadow (2 KiB) floor, trim CPU vecs,
        // and invalidate `prev` + `dirty` so the next identical frame re-uploads cleanly.
        flat_shadows::sync_slot(&mut slot, &device, &staging, &burst[..8]);
        let prev_buf = slot.as_ref().unwrap().buffer.as_ref().unwrap().buffer().clone();
        assert!(slot.as_mut().unwrap().shrink_if_oversized(&device));
        {
            let fs = slot.as_ref().unwrap();
            assert_eq!(fs.allocated_gpu_bytes(), Some(flat_shadows::MIN_BUFFER_BYTES));
            assert!(fs.buffer.as_ref().unwrap().buffer() != &prev_buf);
            assert!(fs.dirty);
            assert!(fs.prev.is_empty());
            assert!((16..=32).contains(&fs.slots.capacity()));
            assert!((16..=32).contains(&fs.lowered.capacity()));
            assert!((16 * inst_bytes..=32 * inst_bytes).contains(&fs.prev.capacity()));
        }
        assert!(!slot.as_mut().unwrap().shrink_if_oversized(&device), "already at 2 KiB floor");

        let writes_before = staging.stats().writes;
        flat_shadows::sync_slot(&mut slot, &device, &staging, &burst[..8]);
        assert_eq!(staging.stats().writes, writes_before + 1, "shrink must force re-upload into new buffer");
        assert!(!slot.as_ref().unwrap().dirty);
        assert_eq!(slot.as_ref().unwrap().prev.len(), 8 * inst_bytes);

        let writes_steady = staging.stats().writes;
        flat_shadows::sync_slot(&mut slot, &device, &staging, &burst[..8]);
        assert_eq!(staging.stats().writes, writes_steady, "steady frame after re-upload skips writes");

        // Re-burst then drop to 0 shadows: shrink reclaims back to the 2 KiB floor.
        flat_shadows::sync_slot(&mut slot, &device, &staging, &burst);
        assert_eq!(slot.as_ref().and_then(|fs| fs.allocated_gpu_bytes()), Some(256 * inst_bytes as u64));
        flat_shadows::sync_slot(&mut slot, &device, &staging, &[]);
        assert!(slot.as_mut().unwrap().shrink_if_oversized(&device));
        assert_eq!(slot.as_ref().and_then(|fs| fs.allocated_gpu_bytes()), Some(flat_shadows::MIN_BUFFER_BYTES));
        assert!(slot.as_ref().unwrap().dirty);

        staging.submit();
        device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod idle_gpu_buffer_shrink_tests {
    use std::sync::atomic::Ordering;

    use bytemuck::Zeroable;
    use rune_staging::GrowBuffer;

    use super::super::super::block_hash::Baseline;
    use super::super::super::chunks::{ChunkArena, DrawChunkRef, INITIAL_CHUNK_CAP};
    use super::flat_shadows_tests::test_device_and_queue;
    use super::rect_inst;
    use crate::{
        COMPACT_GLYPH_BYTES, ImageAtlas, Instance, KIND_GLYPH, NO_CLIP, OFFSCREEN_FORMAT,
        Offscreen, Renderer, SpatialNode, variant,
    };

    fn chunk_buf(device: &rune_gpu::Device, cap: usize) -> GrowBuffer {
        GrowBuffer::new(device, "chunk_test", rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST, size_of::<Instance>(), cap, 0)
    }

    fn gray_glyph(x: f32) -> Instance {
        Instance { rect: [x, 0.0, 8.0, 12.0], fill: [1.0; 4], params: [0.0, KIND_GLYPH, 0.0, 1.0], uv: [16.0, 24.0, 0.0, 0.0], clip: NO_CLIP, ..Zeroable::zeroed() }
    }

    fn draw_and_submit(r: &Renderer, device: &rune_gpu::Device, queue: &rune_gpu::Queue, target: &Offscreen) {
        let mut enc = device.create_command_encoder(&Default::default());
        r.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
        r.submit(queue, enc);
    }

    #[test]
    fn chunk_arena_evict_unused_for_idle_drops_buffer_when_no_wide_slots_survive() {
        let Some((device, _queue)) = test_device_and_queue() else { return };
        let mut arena = ChunkArena::new(0);
        arena.advance_frame();
        arena.buffer = Some(chunk_buf(&device, INITIAL_CHUNK_CAP * 4));
        assert!(arena.place_chunk(1, 32, 1).is_some());
        arena.advance_frame();
        let (off, _) = arena.place_chunk(2, 16, 1).expect("slot 2");
        arena.free_range(off, 16);
        arena.slots.get_mut(&2).expect("slot 2").cap = 0;

        // Evicts chunk 1; surviving chunk 2 needs 0 wide capacity, so the wide GPU buffer drops
        // while keeping slot 2 intact.
        arena.evict_unused_for_idle();
        assert!(arena.buffer.is_none());
        assert!(arena.buffer_residency().is_none());
        assert_eq!((arena.total_cap(), arena.free_instances()), (0, 0));
        assert!(arena.free_list().is_empty());
        assert!(arena.slot(1).is_none());
        assert!(arena.slot(2).is_some());

        // Evicting the final slot drops the wide GPU buffer and resets arena state completely.
        arena.buffer = Some(chunk_buf(&device, INITIAL_CHUNK_CAP));
        arena.held_paint = Some((5, 16));
        arena.advance_frame();
        arena.evict_unused_for_idle();
        assert!(arena.buffer.is_none());
        assert_eq!(arena.slot_count(), 0);
        assert!(!arena.is_active());
        assert!(arena.held_paint.is_none());
        assert_eq!((arena.total_cap(), arena.free_instances()), (0, 0));
    }

    #[test]
    fn chunk_arena_shrink_oversized_gpu_buffer_enforces_4x_floor_and_resets_slots() {
        let Some((device, _queue)) = test_device_and_queue() else { return };
        let mut arena = ChunkArena::new(0);
        assert!(!arena.shrink_oversized_gpu_buffer());

        // Empty arena (`packed_wide == 0`) drops even a floor-sized buffer.
        arena.buffer = Some(chunk_buf(&device, INITIAL_CHUNK_CAP));
        assert!(arena.shrink_oversized_gpu_buffer());
        assert!(arena.buffer.is_none());
        assert!(!arena.shrink_oversized_gpu_buffer());

        // Below 4x of the 32 KiB floor (64 KiB < 128 KiB) stays warm.
        arena.advance_frame();
        arena.buffer = Some(chunk_buf(&device, INITIAL_CHUNK_CAP * 2));
        assert!(arena.place_chunk(1, 16, 1).is_some());
        assert!(!arena.shrink_oversized_gpu_buffer());
        assert!(arena.buffer.is_some());

        // Below 4x of packed live capacity (128 KiB vs bucket_capacity(300)=512 => 64 KiB) stays warm.
        arena.buffer = Some(chunk_buf(&device, INITIAL_CHUNK_CAP * 4));
        assert!(arena.place_chunk(1, 300, 2).is_some());
        assert!(!arena.shrink_oversized_gpu_buffer());

        // Fragmented high-water tail (1_024 freed ahead of 16-slot tail) shrinks using packed sum.
        arena.reset_slots();
        let (front, _) = arena.place_chunk(10, 1_024, 1).expect("front");
        assert!(arena.place_chunk(11, 16, 1).is_some());
        let removed = arena.slots.remove(&10).expect("remove front");
        arena.free_range(front, removed.cap);
        assert!(arena.total_cap() > INITIAL_CHUNK_CAP as u32 * 4);
        arena.held_paint = Some((9, 16));
        let epoch_before = arena.epoch();
        assert!(arena.shrink_oversized_gpu_buffer());
        assert!(arena.buffer.is_none());
        assert_eq!(arena.slot_count(), 0);
        assert_eq!((arena.total_cap(), arena.free_instances()), (0, 0));
        assert!(arena.free_list().is_empty());
        assert!(arena.active_chunks.is_empty());
        assert!(arena.held_paint.is_none());
        assert!(!arena.is_active());
        assert!(arena.epoch() > epoch_before);
    }

    #[test]
    fn shrink_idle_text_textures_shrinks_4x_buffers_respects_guards_and_recovers() {
        let Some((device, queue)) = test_device_and_queue() else { return };
        let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
        let mut atlas = rune_text::Atlas::new();
        let size = (64u32, 64u32);
        let target = Offscreen::new(&device, size.0, size.1);
        let (stride, mut resident, images) = (size_of::<Instance>() as u64, rune_core::HashMap::default(), ImageAtlas::default());

        // 1. Flat `Renderer::instances`: below 4x stays warm; 4x+ honors unsubmitted/outstanding
        //    encoder guards, invalidates `Baseline::Hashes`, shrinks, and recovers on next draw.
        let peak: Vec<Instance> = (0..2_048).map(|i| rect_inst((i % 32) as f32, (i / 32) as f32)).collect();
        renderer.prepare_ui(&device, &queue, &mut atlas, &peak, size);
        assert_eq!(renderer.instances.capacity(), 2_048);

        renderer.prepare_ui(&device, &queue, &mut atlas, &peak[..513], size);
        renderer.submit_uploads();
        renderer.shrink_idle_text_textures();
        assert_eq!(renderer.instances.capacity(), 2_048, "below 4x must not shrink");

        renderer.next_instances(2, None, &peak[..256]);
        renderer.prepare_ui(&device, &queue, &mut atlas, &peak[..256], size);
        renderer.submit_uploads();
        renderer.uploads.shrink_idle();
        assert!(matches!(renderer.uploads.baseline, Baseline::Hashes { .. }));
        assert!(renderer.matches_prepared_ui_baseline(2, 256));

        renderer.uploads.unsubmitted_flush.store(true, Ordering::Release);
        renderer.shrink_idle_text_textures();
        assert_eq!(renderer.instances.capacity(), 2_048, "unsubmitted_flush blocks shrink");
        renderer.uploads.unsubmitted_flush.store(false, Ordering::Release);

        renderer.uploads.outstanding_encoders.store(1, Ordering::Release);
        renderer.shrink_idle_text_textures();
        assert_eq!(renderer.instances.capacity(), 2_048, "outstanding_encoders blocks shrink");
        renderer.uploads.outstanding_encoders.store(0, Ordering::Release);

        let seq_before = renderer.uploads.prepare_seq;
        renderer.shrink_idle_text_textures();
        assert_eq!(renderer.instances.capacity(), INITIAL_CHUNK_CAP);
        assert!(matches!(renderer.uploads.baseline, Baseline::Empty));
        assert!(!renderer.matches_prepared_ui_baseline(2, 256));
        assert_ne!(renderer.uploads.prepare_seq, seq_before);

        renderer.prepare_ui(&device, &queue, &mut atlas, &peak[..16], size);
        draw_and_submit(&renderer, &device, &queue, &target);

        // 2. `ChunkArena::buffer`: evict front chunk -> pinned tail keeps > 4x buffer -> idle
        //    shrink drops it, invalidates baseline, and next `prepare_chunks` + `draw` recovers.
        let small = vec![rect_inst(0.0, 0.0); 16];
        let nodes = [SpatialNode::IDENTITY];
        let refs_big = [
            DrawChunkRef { chunk_id: 1, revision: 1, spatial_id: 0, instances: &peak },
            DrawChunkRef { chunk_id: 2, revision: 1, spatial_id: 0, instances: &small },
        ];
        let refs_small = [DrawChunkRef { chunk_id: 2, revision: 1, spatial_id: 0, instances: &small }];
        renderer.prepare_chunks(&device, &queue, &mut atlas, &nodes, &refs_big, size);
        if renderer.is_chunk_mode_active() {
            renderer.next_instances(10, None, &small);
            renderer.prepare_chunks(&device, &queue, &mut atlas, &nodes, &refs_small, size);
            renderer.submit_uploads();
            renderer.uploads.shrink_idle();
            assert!(renderer.uploads.chunk_buffer_residency().is_some_and(|(a, _)| a >= 2_560 * stride));
            assert!(renderer.matches_prepared_ui_baseline(10, 16));

            renderer.uploads.unsubmitted_flush.store(true, Ordering::Release);
            renderer.shrink_idle_text_textures();
            assert!(renderer.uploads.chunk_buffer_residency().is_some());
            renderer.uploads.unsubmitted_flush.store(false, Ordering::Release);

            renderer.shrink_idle_text_textures();
            assert!(renderer.uploads.chunk_buffer_residency().is_none());
            assert!(!renderer.is_chunk_mode_active());
            assert_eq!(renderer.count, 0);
            assert!(!renderer.matches_prepared_ui_baseline(10, 16));

            renderer.prepare_chunks(&device, &queue, &mut atlas, &nodes, &refs_small, size);
            assert!(renderer.is_chunk_mode_active());
            assert_eq!(renderer.uploads.chunk_buffer_residency().map(|(a, _)| a), Some(INITIAL_CHUNK_CAP as u64 * stride));
            draw_and_submit(&renderer, &device, &queue, &target);
        }
        // 3. Windfoil `FillPass::instances`: shrinks 4x+ burst to floor without forgetting baseline.
        let _ = renderer.select(&device, variant::Event::OutlinesWanted);
        if matches!(renderer.uber, variant::Uber::Windfoil { .. }) {
            renderer.ensure_fill_pass(&device);
            if let variant::Uber::Windfoil { fill, .. } = &mut renderer.uber {
                let (buf, last) = fill.instances_mut_for_test();
                assert!(buf.ensure(&device, 128));
                *last = 128;
            }
            renderer.shrink_idle_text_textures();
            if let variant::Uber::Windfoil { fill, .. } = &renderer.uber {
                assert_eq!(fill.buffer_breakdown().2, 128 * stride, "2x fill must stay warm");
            }
            if let variant::Uber::Windfoil { fill, .. } = &mut renderer.uber {
                let (buf, last) = fill.instances_mut_for_test();
                assert!(buf.ensure(&device, 512));
                *last = 512;
            }
            let seq_fill = renderer.uploads.prepare_seq;
            renderer.uploads.unsubmitted_flush.store(true, Ordering::Release);
            renderer.shrink_idle_text_textures();
            if let variant::Uber::Windfoil { fill, .. } = &renderer.uber {
                assert!(fill.buffer_breakdown().2 >= 512 * stride);
            }
            renderer.uploads.unsubmitted_flush.store(false, Ordering::Release);
            renderer.shrink_idle_text_textures();
            if let variant::Uber::Windfoil { fill, .. } = &renderer.uber {
                assert_eq!(fill.buffer_breakdown().2, crate::fill::FILL_INSTANCE_MIN_BYTES);
            }
            assert_eq!(renderer.uploads.prepare_seq, seq_fill, "fill shrink must not forget instances");
        }

        // 4. `CompactGlyphGpu` in chunk mode: independent 4x vertex/style checks, guard, recovery,
        //    and cached-but-inactive chunks must not inflate reported active-frame glyph/style usage.
        let glyphs: Vec<Instance> = (0..64).map(|i| gray_glyph(i as f32 * 8.0)).collect();
        renderer.note_first_frame_submitted();
        renderer.prepare_ui(&device, &queue, &mut atlas, &glyphs, size);
        if renderer.compact_glyphs.is_building() {
            renderer.wait_compact_glyphs();
            renderer.prepare_ui(&device, &queue, &mut atlas, &glyphs, size);
        }
        renderer.submit_uploads();
        let refs_glyphs = [DrawChunkRef { chunk_id: 3, revision: 1, spatial_id: 0, instances: &glyphs }];
        renderer.prepare_chunks(&device, &queue, &mut atlas, &nodes, &refs_glyphs, size);
        renderer.submit_uploads();
        if renderer.uploads.chunks.as_deref().is_some_and(ChunkArena::has_any_compact)
            && renderer.compact_glyphs.is_active()
        {
            let _ = renderer.compact_glyphs.active_mut().expect("active").ensure_chunk_buffers(&device, 512, 2, false);
            renderer.shrink_idle_text_textures();
            let cg = renderer.compact_glyphs.active().expect("active");
            assert_eq!((cg.vertex_buffer.capacity(), cg.style_capacity_blocks()), (512, 2));
            // Style-only 4x shrink keeps 2x vertex buffer (512) intact.
            let _ = renderer.compact_glyphs.active_mut().expect("active").ensure_chunk_buffers(&device, 512, 8, false);
            renderer.shrink_idle_text_textures();
            let cg = renderer.compact_glyphs.active().expect("active");
            assert_eq!((cg.vertex_buffer.capacity(), cg.style_capacity_blocks()), (512, 1));
            assert!(!cg.has_chunk_usage());
            renderer.prepare_chunks(&device, &queue, &mut atlas, &nodes, &refs_glyphs, size);
            let _ = renderer.compact_glyphs.active_mut().expect("active").ensure_chunk_buffers(&device, 4_096, 8, false);
            let seq_cg = renderer.uploads.prepare_seq;
            renderer.uploads.unsubmitted_flush.store(true, Ordering::Release);
            renderer.shrink_idle_text_textures();
            assert_eq!(renderer.compact_glyphs.active().expect("active").style_capacity_blocks(), 8);
            renderer.uploads.unsubmitted_flush.store(false, Ordering::Release);
            renderer.shrink_idle_text_textures();
            let cg = renderer.compact_glyphs.active().expect("active");
            assert!(cg.vertex_buffer.buffer().size() < 4_096 * COMPACT_GLYPH_BYTES);
            assert_eq!(cg.style_capacity_blocks(), 1);
            assert!(!cg.has_chunk_usage() && !renderer.is_chunk_mode_active() && renderer.count == 0);
            assert_ne!(renderer.uploads.prepare_seq, seq_cg);
            // Two cached 64-glyph chunks with only chunk 3 visible still report 64 live glyphs.
            let refs_two = [refs_glyphs[0], DrawChunkRef { chunk_id: 4, revision: 1, spatial_id: 0, instances: &glyphs }];
            renderer.prepare_chunks(&device, &queue, &mut atlas, &nodes, &refs_two, size);
            renderer.prepare_chunks(&device, &queue, &mut atlas, &nodes, &refs_glyphs, size);
            renderer.submit_uploads();
            renderer.trim_unused(&mut resident, &images);
            assert!(renderer.uploads.chunks.as_deref().is_some_and(|a| a.slot(4).is_some()));
            let cg = renderer.compact_glyphs.active().expect("active");
            assert_eq!(cg.buffer_residency().1, 64 * COMPACT_GLYPH_BYTES);
            assert_eq!(cg.buffer_residency().3, cg.style_block_stride());
            draw_and_submit(&renderer, &device, &queue, &target);
        }
        // 5. Flat `trim_unused` (4,096 -> 1,024 glyphs) shrinks once to 1,366, never twice to 342.
        let mut r_flat = Renderer::new(&device, OFFSCREEN_FORMAT);
        let glyphs_4k: Vec<Instance> = (0..4_096).map(|i| gray_glyph((i % 64) as f32)).collect();
        r_flat.note_first_frame_submitted();
        r_flat.prepare_ui(&device, &queue, &mut atlas, &glyphs_4k, size);
        if r_flat.compact_glyphs.is_building() {
            r_flat.wait_compact_glyphs();
            r_flat.prepare_ui(&device, &queue, &mut atlas, &glyphs_4k, size);
        }
        if r_flat.compact_glyphs.is_active() {
            assert_eq!(r_flat.compact_glyphs.active().expect("active").vertex_buffer.capacity(), 4_096);
            r_flat.prepare_ui(&device, &queue, &mut atlas, &glyphs_4k[..1_024], size);
            r_flat.submit_uploads();
            r_flat.trim_unused(&mut resident, &images);
            assert_eq!(r_flat.compact_glyphs.active().expect("active").vertex_buffer.capacity(), 1_366);
            r_flat.prepare_ui(&device, &queue, &mut atlas, &glyphs_4k[..1_024], size);
            assert_eq!(r_flat.compact_glyphs.active().expect("active").vertex_buffer.capacity(), 1_366);
        }
    }
}
