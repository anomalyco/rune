//! Unit tests for `webgpu/command/cache.rs` (dynamic-offset bind-group probing, inline capacity,
//! `Rc` retention lifetimes, and render-pass vertex/index/scissor deduplication).

use std::rc::Rc;

use crate::types::IndexFormat;

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use crate::webgpu::command::cache::{
    BgProbe, CACHED_SLOTS, ComputePassCache, MAX_CACHED_OFFSETS, RenderPassCache,
};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[path = "command/cache.rs"]
mod cache;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use self::cache::{
    BgProbe, CACHED_SLOTS, ComputePassCache, MAX_CACHED_OFFSETS, RenderPassCache,
};

#[test]
fn bind_group_dynamic_offsets_probe_and_overflow_semantics() {
    assert_eq!(MAX_CACHED_OFFSETS, 4);
    let g1 = Rc::new(10u32);
    let g2 = Rc::new(20u32);
    let mut cache: ComputePassCache<u32, u32> = ComputePassCache::default();

    // Initial bind with 0 offsets misses, then hits; empty vs `[0]` is distinct.
    assert_eq!(cache.probe_bg(0, Some(&g1), &[]), BgProbe::Miss);
    cache.set_bg(0, Some(&g1), &[]);
    assert_eq!(Rc::strong_count(&g1), 2);
    assert_eq!(cache.probe_bg(0, Some(&g1), &[]), BgProbe::Hit);

    // 1, 2, and 4 inline offsets update in place without bumping `Rc::strong_count`.
    for offsets in [&[0u32][..], &[256], &[256, 512], &[256, 768], &[0, 256, 512, 768]] {
        assert_eq!(cache.probe_bg(0, Some(&g1), offsets), BgProbe::SameGroupNewOffsets);
        cache.set_bg(0, Some(&g1), offsets);
        assert_eq!(Rc::strong_count(&g1), 2);
        assert_eq!(cache.probe_bg(0, Some(&g1), offsets), BgProbe::Hit);
    }

    // Shrinking offsets ignores stale trailing entries from the previous 4-offset write.
    assert_eq!(cache.probe_bg(0, Some(&g1), &[0, 256]), BgProbe::SameGroupNewOffsets);
    cache.set_bg(0, Some(&g1), &[0, 256]);
    assert_eq!(cache.probe_bg(0, Some(&g1), &[0, 256]), BgProbe::Hit);
    assert_eq!(cache.probe_bg(0, Some(&g1), &[0, 256, 512, 768]), BgProbe::SameGroupNewOffsets);

    // 5 offsets (> MAX_CACHED_OFFSETS) retain `group` for SameGroupNewOffsets but never Hit.
    let five = [0u32, 256, 512, 768, 1024];
    assert_eq!(cache.probe_bg(0, Some(&g1), &five), BgProbe::SameGroupNewOffsets);
    cache.set_bg(0, Some(&g1), &five);
    assert_eq!(Rc::strong_count(&g1), 2);
    assert_eq!(cache.probe_bg(0, Some(&g1), &five), BgProbe::SameGroupNewOffsets);
    assert_eq!(cache.probe_bg(0, Some(&g1), &[]), BgProbe::SameGroupNewOffsets);

    // Returning to <= 4 offsets after overflow restores Hit matching in place.
    cache.set_bg(0, Some(&g1), &[512, 1024]);
    assert_eq!(Rc::strong_count(&g1), 2);
    assert_eq!(cache.probe_bg(0, Some(&g1), &[512, 1024]), BgProbe::Hit);

    // First bind in another slot with 5 offsets starts as Miss, then stays SameGroupNewOffsets.
    assert_eq!(cache.probe_bg(1, Some(&g1), &five), BgProbe::Miss);
    cache.set_bg(1, Some(&g1), &five);
    assert_eq!(Rc::strong_count(&g1), 3);
    assert_eq!(cache.probe_bg(1, Some(&g1), &five), BgProbe::SameGroupNewOffsets);
    // Slot 0 remains intact.
    assert_eq!(cache.probe_bg(0, Some(&g1), &[512, 1024]), BgProbe::Hit);

    // Replacing a slot with a different group drops the prior `Rc` and retains the new one.
    assert_eq!(cache.probe_bg(0, Some(&g2), &[512, 1024]), BgProbe::Miss);
    cache.set_bg(0, Some(&g2), &[512, 1024]);
    assert_eq!((Rc::strong_count(&g1), Rc::strong_count(&g2)), (2, 2));
    assert_eq!(cache.probe_bg(0, Some(&g2), &[512, 1024]), BgProbe::Hit);
}

#[test]
fn bind_group_none_out_of_range_distinct_rc_and_reset() {
    let g_a = Rc::new(42u32);
    let g_b = Rc::new(42u32);
    let mut cache: ComputePassCache<u32, u32> = ComputePassCache::default();

    // `None` always probes as Miss (matching forwarding semantics) even on an empty slot.
    assert_eq!(cache.probe_bg(0, None, &[]), BgProbe::Miss);
    assert_eq!(cache.probe_bg(0, None, &[0]), BgProbe::Miss);

    // Distinct `Rc` allocations with identical inner values must Miss and swap retention.
    cache.set_bg(0, Some(&g_a), &[64]);
    assert_eq!(Rc::strong_count(&g_a), 2);
    assert_eq!(cache.probe_bg(0, Some(&g_b), &[64]), BgProbe::Miss);
    cache.set_bg(0, Some(&g_b), &[64]);
    assert_eq!((Rc::strong_count(&g_a), Rc::strong_count(&g_b)), (1, 2));
    assert_eq!(cache.probe_bg(0, Some(&g_b), &[64]), BgProbe::Hit);

    // `None` unbinds and drops the cached `Rc`; repeated `None` still returns Miss.
    assert_eq!(cache.probe_bg(0, None, &[]), BgProbe::Miss);
    cache.set_bg(0, None, &[]);
    assert_eq!(Rc::strong_count(&g_b), 1);
    assert_eq!(cache.probe_bg(0, None, &[]), BgProbe::Miss);
    assert_eq!(cache.probe_bg(0, Some(&g_b), &[64]), BgProbe::Miss);
    cache.set_bg(0, Some(&g_b), &[64]);
    assert_eq!(cache.probe_bg(0, Some(&g_b), &[64]), BgProbe::Hit);

    // Slots `>= CACHED_SLOTS` bypass the cache without retaining `Rc` or clobbering `0..4`.
    for slot in [CACHED_SLOTS as u32, CACHED_SLOTS as u32 + 1, u32::MAX] {
        cache.set_bg(slot, Some(&g_a), &[64]);
        assert_eq!(cache.probe_bg(slot, Some(&g_a), &[64]), BgProbe::Miss);
        assert_eq!(Rc::strong_count(&g_a), 1);
    }
    assert_eq!(cache.probe_bg(0, Some(&g_b), &[64]), BgProbe::Hit);

    // `reset()` clears every cached slot and drops all retained `Rc` handles.
    cache.set_bg(3, Some(&g_a), &[0, 256, 512, 768]);
    assert_eq!((Rc::strong_count(&g_a), Rc::strong_count(&g_b)), (2, 2));
    cache.reset();
    assert_eq!(cache.probe_bg(0, Some(&g_b), &[64]), BgProbe::Miss);
    assert_eq!(cache.probe_bg(3, Some(&g_a), &[0, 256, 512, 768]), BgProbe::Miss);
    assert_eq!((Rc::strong_count(&g_a), Rc::strong_count(&g_b)), (1, 1));
}

#[test]
fn compute_pipeline_and_render_pass_cache_dedup_transfer_and_reset() {
    let (p1, p2) = (Rc::new(1u32), Rc::new(2u32));
    let (g, b) = (Rc::new(3u32), Rc::new(4u32));
    let mut cache: RenderPassCache<u32, u32, u32> = RenderPassCache::default();

    assert!(!cache.common.same_pipeline(&p1));
    cache.common.set_pipeline(&p1);
    assert!(cache.common.same_pipeline(&p1));
    assert!(!cache.common.same_pipeline(&p2));
    cache.common.set_pipeline(&p2);
    assert_eq!((Rc::strong_count(&p1), Rc::strong_count(&p2)), (1, 2));

    cache.common.set_bg(2, Some(&g), &[128]);
    assert!(!cache.same_vb(0, &b, 0, 64));
    cache.set_vb(0, &b, 0, 64);
    assert!(cache.same_vb(0, &b, 0, 64));
    assert!(!cache.same_vb(0, &b, 4, 64));
    cache.set_vb(CACHED_SLOTS as u32, &b, 0, 16);
    assert!(!cache.same_vb(CACHED_SLOTS as u32, &b, 0, 16));

    assert!(!cache.same_ib(&b, IndexFormat::Uint16, 0, 32));
    cache.set_ib(&b, IndexFormat::Uint16, 0, 32);
    assert!(cache.same_ib(&b, IndexFormat::Uint16, 0, 32));
    assert!(!cache.same_ib(&b, IndexFormat::Uint32, 0, 32));
    cache.scissor = Some((0, 0, 800, 600));

    let mut moved = core::mem::take(&mut cache);
    assert_eq!(cache.scissor, None);
    assert_eq!(moved.common.probe_bg(2, Some(&g), &[128]), BgProbe::Hit);
    assert_eq!(Rc::strong_count(&b), 3);

    moved.reset();
    assert_eq!(moved.scissor, None);
    assert!(!moved.common.same_pipeline(&p2));
    assert!(!moved.same_vb(0, &b, 0, 64));
    assert!(!moved.same_ib(&b, IndexFormat::Uint16, 0, 32));
    assert_eq!((Rc::strong_count(&p2), Rc::strong_count(&g), Rc::strong_count(&b)), (1, 1, 1));
}
