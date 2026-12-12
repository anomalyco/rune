//! Unit tests for active/idle `Baseline::Shadow` and `Baseline::Hashes` slack trimming.

#![forbid(unsafe_code)]

use std::time::Duration;

use bytemuck::Zeroable;

use super::super::block_hash::{
    BLOCK, Baseline, BlockDigest, SHADOW_QUIET_AFTER, SHADOW_SPARSE_DEMOTE_TICKS, ShadowCadence,
};
use super::super::image_fast::SpanImageScan;
use super::{HashesWake, Uploads};
use crate::{Instance, KIND_RECT, NO_CLIP};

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
    assert_eq!(SHADOW_QUIET_AFTER, Duration::from_millis(250));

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
fn sparse_cadence_demotes_1hz_and_2hz_ticks_to_hashes_and_promotes_on_active_burst() {
    assert_eq!(SHADOW_SPARSE_DEMOTE_TICKS, 2);
    let mut cadence = ShadowCadence::Active;
    // 60 Hz / 120 Hz active ticks stay Active and never demote.
    for _ in 0..10 {
        assert!(!cadence.note_upload(Duration::from_millis(16)));
        assert_eq!(cadence, ShadowCadence::Active);
    }
    // Single 2 Hz caret tick (500 ms) arms Sparse(1) without demoting yet; fast input resets it.
    assert!(!cadence.note_upload(Duration::from_millis(500)));
    assert_eq!(cadence, ShadowCadence::Sparse { streak: 1 });
    assert!(!cadence.note_upload(Duration::from_millis(50)));
    assert_eq!(cadence, ShadowCadence::Active);

    // Two consecutive 2 Hz caret-blink (500 ms) or 1 Hz PerfPanel (1000 ms) ticks trigger demotion.
    assert!(!cadence.note_upload(Duration::from_millis(500)));
    assert!(cadence.note_upload(Duration::from_millis(1_000)));

    // Demoting a 10,000-instance shadow (~1.28 MB) to sparse Hashes shrinks heap > 300x.
    let t0 = rune_core::time::now();
    let vec: Vec<Instance> = (0..10_000)
        .map(|i| rect_inst((i % 100) as f32, (i / 100) as f32))
        .collect();
    let mut baseline = Baseline::shadow_at(vec, Some(1), t0);
    let shadow_bytes = baseline.heap_bytes();
    assert!(shadow_bytes >= 10_000 * size_of::<Instance>());
    assert!(baseline.demote_to_sparse_hashes(t0 + Duration::from_secs(1)));
    assert!(baseline.heap_bytes() < shadow_bytes / 100);

    // Subsequent 2 Hz / 1 Hz same-length mutated ticks stay in compact Hashes; fast burst or
    // length change restores Shadow immediately.
    let Baseline::Hashes { mut wake, .. } = baseline else {
        panic!("expected Baseline::Hashes after sparse demotion");
    };
    let t1 = t0 + Duration::from_secs(1);
    assert!(!wake.on_ui_frame_at(true, true, t1 + Duration::from_millis(500)));
    assert!(!wake.on_ui_frame_at(true, true, t1 + Duration::from_millis(1_500)));
    assert!(
        wake.on_ui_frame_at(true, true, t1 + Duration::from_millis(1_516)),
        "60 Hz burst (< SHADOW_QUIET_AFTER) must promote back to Baseline::Shadow",
    );

    let mut sparse_resize = HashesWake::Sparse { last_tick: t1 };
    assert!(
        sparse_resize.on_ui_frame_at(true, false, t1 + Duration::from_secs(1)),
        "instance count change must promote back to Baseline::Shadow",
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
        &mut std::collections::HashMap<u64, u64>,
        &crate::ImageAtlas,
    ) -> bool;
    type TrimUnusedFn =
        fn(&mut crate::Renderer, &mut std::collections::HashMap<u64, u64>, &crate::ImageAtlas);
    let _give_back: GiveBackFn = crate::Renderer::give_back;
    let _trim_unused: TrimUnusedFn = crate::Renderer::trim_unused;
    let _trim_uploads: fn(&crate::Renderer) = crate::Renderer::trim_uploads;
    let _drop_shaders: fn(&mut crate::Renderer) = crate::Renderer::drop_shader_modules;
    let _clear_images: fn(&mut crate::Renderer) -> bool = crate::Renderer::clear_images;
    let _prune_images: fn(&mut crate::Renderer, &crate::ImageAtlas) -> bool =
        crate::Renderer::prune_images;
    let _sync_outlines: fn(&mut crate::Renderer, u32) = crate::Renderer::sync_outline_used_rows;
    let _blur_give_back: fn(&mut crate::backdrop_blur::BackdropBlur) =
        crate::backdrop_blur::BackdropBlur::give_back;
    let _blur_drop_shader: fn(&mut crate::backdrop_blur::BackdropBlur) =
        crate::backdrop_blur::BackdropBlur::drop_shader_module;
    let _trim_spare_aged: fn(&mut crate::layers::Layers, u64, u64, usize, u64) =
        crate::layers::Layers::trim_spare_aged;
}
