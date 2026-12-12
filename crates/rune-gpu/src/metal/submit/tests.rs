//! Pure-Rust unit tests for [`Keep`] recent-pointer coalescing and usage balance.

use std::any::Any;
use std::sync::Arc;
use super::{KEEP_RECENT, Keep, TextureUses};

#[test]
fn keep_coalesces_repeated_objects_and_resets_on_clear() {
    let mut keep = Keep::with_capacity(16);
    let a = Arc::new(11u32);
    let b = Arc::new(22u32);

    // Interleaved `retain(&Arc<T>)` and `push(Arc<dyn Any>)` for the same allocation share the
    // exact same data pointer address and coalesce to a single entry and single Arc clone.
    for _ in 0..16 {
        keep.retain(&a);
        keep.push(Arc::clone(&a) as Arc<dyn Any + Send + Sync>);
    }
    assert_eq!(keep.objects_len(), 1);
    assert_eq!(Arc::strong_count(&a), 2, "caller + single Keep entry");

    // Up to KEEP_RECENT distinct items stay simultaneously deduplicated in the 8-way ring.
    let others: Vec<Arc<u32>> = (0..KEEP_RECENT - 1).map(|i| Arc::new(i as u32)).collect();
    for item in &others {
        keep.retain(item);
    }
    assert_eq!(keep.objects_len(), KEEP_RECENT);
    keep.retain(&a);
    for item in &others {
        keep.retain(item);
    }
    assert_eq!(
        keep.objects_len(),
        KEEP_RECENT,
        "all KEEP_RECENT entries must stay coalesced"
    );

    // Pushing a (KEEP_RECENT + 1)-th distinct item evicts the oldest (`a`) from the ring;
    // re-retaining `a` appends cleanly without losing any previously retained items.
    keep.retain(&b);
    assert_eq!(keep.objects_len(), KEEP_RECENT + 1);
    keep.retain(&a);
    assert_eq!(keep.objects_len(), KEEP_RECENT + 2);
    assert_eq!(Arc::strong_count(&a), 3);

    // `clear()` releases every retained Arc and resets the recent ring so subsequent retains land.
    keep.clear();
    assert_eq!(keep.objects_len(), 0);
    assert_eq!(Arc::strong_count(&a), 1);
    assert_eq!(Arc::strong_count(&b), 1);

    keep.retain(&a);
    assert_eq!(keep.objects_len(), 1);
    assert_eq!(Arc::strong_count(&a), 2);
}

#[test]
fn keep_coalesces_texture_uses_and_balances_to_zero_on_clear_and_drop() {
    let mut keep = Keep::default();
    let tex_a = Arc::new(TextureUses::new());

    for _ in 0..100 {
        keep.use_texture(&tex_a);
    }
    assert_eq!(tex_a.active(), 1);
    assert_eq!(keep.texture_uses_len(), 1);
    assert_eq!(keep.texture_use_count(&tex_a), 1);
    assert!(keep.uses_texture(&tex_a));

    // Up to KEEP_RECENT distinct textures coalesce to 1 use each.
    let ring: Vec<Arc<TextureUses>> = (0..KEEP_RECENT - 1)
        .map(|_| Arc::new(TextureUses::new()))
        .collect();
    for _ in 0..10 {
        keep.use_texture(&tex_a);
        for tex in &ring {
            keep.use_texture(tex);
        }
    }
    assert_eq!(keep.texture_uses_len(), KEEP_RECENT);
    assert_eq!(tex_a.active(), 1);
    for tex in &ring {
        assert_eq!(tex.active(), 1);
        assert_eq!(keep.texture_use_count(tex), 1);
    }

    // `clear()` restores every counter to 0 and resets the ring so reuse increments cleanly.
    keep.clear();
    assert_eq!(keep.texture_uses_len(), 0);
    assert_eq!(tex_a.active(), 0);
    for tex in &ring {
        assert_eq!(tex.active(), 0);
    }

    // Exceeding KEEP_RECENT distinct textures still keeps exact atomic/vec balance across clear.
    let many: Vec<Arc<TextureUses>> = (0..KEEP_RECENT + 4)
        .map(|_| Arc::new(TextureUses::new()))
        .collect();
    for _ in 0..2 {
        for tex in &many {
            keep.use_texture(tex);
        }
    }
    for tex in &many {
        assert_eq!(
            tex.active(),
            keep.texture_use_count(tex),
            "in-flight atomic count must match exact entries in texture_uses"
        );
    }
    keep.clear();
    for tex in &many {
        assert_eq!(tex.active(), 0);
    }

    // Dropping `Keep` without explicit `clear()` must also balance every counter back to 0.
    {
        let mut scoped = Keep::default();
        for _ in 0..5 {
            scoped.use_texture(&tex_a);
        }
        assert_eq!(tex_a.active(), 1);
    }
    assert_eq!(tex_a.active(), 0);
}

#[test]
fn keep_append_transfers_entries_and_resets_source_rings() {
    let mut rec_keep = Keep::default();
    let mut pass_keep = Keep::default();
    let obj = Arc::new(7u32);
    let tex = Arc::new(TextureUses::new());

    for _ in 0..4 {
        pass_keep.retain(&obj);
        pass_keep.use_texture(&tex);
    }
    assert_eq!(pass_keep.objects_len(), 1);
    assert_eq!(pass_keep.texture_uses_len(), 1);
    assert_eq!(tex.active(), 1);

    rec_keep.append(&mut pass_keep);
    assert_eq!(rec_keep.objects_len(), 1);
    assert_eq!(rec_keep.texture_uses_len(), 1);
    assert_eq!(pass_keep.objects_len(), 0);
    assert_eq!(pass_keep.texture_uses_len(), 0);
    assert_eq!(tex.active(), 1);

    // `pass_keep`'s rings were reset by `append`, so re-retaining on it does not skip entries.
    pass_keep.retain(&obj);
    pass_keep.use_texture(&tex);
    assert_eq!(pass_keep.objects_len(), 1);
    assert_eq!(pass_keep.texture_uses_len(), 1);
    assert_eq!(tex.active(), 2);

    rec_keep.clear();
    assert_eq!(tex.active(), 1);
    pass_keep.clear();
    assert_eq!(tex.active(), 0);
    assert_eq!(Arc::strong_count(&obj), 1);
}

#[test]
fn keep_extend_coalesces_duplicate_items() {
    let mut keep = Keep::default();
    let a = Arc::new(1u64);
    let b = Arc::new(2u64);

    keep.extend([
        Arc::clone(&a) as Arc<dyn Any + Send + Sync>,
        Arc::clone(&a) as Arc<dyn Any + Send + Sync>,
        Arc::clone(&b) as Arc<dyn Any + Send + Sync>,
        Arc::clone(&a) as Arc<dyn Any + Send + Sync>,
    ]);
    assert_eq!(keep.objects_len(), 2);
    assert_eq!(Arc::strong_count(&a), 2);
    assert_eq!(Arc::strong_count(&b), 2);

    keep.clear();
    assert_eq!(Arc::strong_count(&a), 1);
    assert_eq!(Arc::strong_count(&b), 1);
}

#[test]
fn texture_uses_fence_tracks_submission_serials_without_waiting_for_idle() {
    use crate::SharedTextureFence;

    let uses = Arc::new(TextureUses::new());
    assert_eq!(uses.capture_fence(), SharedTextureFence::Idle);

    // Frame 1 encodes, submits as serial 10, while frame 2 is still encoding.
    let mut f1 = Keep::default();
    f1.use_texture(&uses);
    let mut fence_during_encode = uses.capture_fence();
    assert!(matches!(fence_during_encode, SharedTextureFence::PendingEncode { .. }));
    assert!(!uses.is_fence_complete(10, &mut fence_during_encode));

    f1.stamp_submit(10);
    // Still not signaled at 9 -> transitions PendingEncode -> Submission(10).
    assert!(!uses.is_fence_complete(9, &mut fence_during_encode));
    assert_eq!(fence_during_encode, SharedTextureFence::Submission(10));

    // Frame 2 starts using the same texture (serial 11) before frame 1 signals.
    let mut f2 = Keep::default();
    f2.use_texture(&uses);
    f2.stamp_submit(11);
    assert_eq!(uses.active(), 2);

    // Frame 1 signals 10 while frame 2 is still in flight (active > 0): fence 10 completes!
    assert!(uses.is_fence_complete(10, &mut fence_during_encode));
    assert_eq!(fence_during_encode, SharedTextureFence::Idle);

    // Unsubmitted encoder cancellation also drains PendingEncode cleanly.
    let mut aborted = Keep::default();
    aborted.use_texture(&uses);
    let mut abort_fence = uses.capture_fence();
    assert!(matches!(abort_fence, SharedTextureFence::PendingEncode { .. }));
    drop(aborted);
    assert!(!uses.is_fence_complete(10, &mut abort_fence));
    assert_eq!(abort_fence, SharedTextureFence::Submission(11));
    assert!(uses.is_fence_complete(11, &mut abort_fence));

    // Overlapping-encoder non-starvation: Encoder A is open when fence is captured; Encoder B
    // opens BEFORE Encoder A submits (keeping global unsubmitted > 0 continuously). Submitting
    // Encoder A must promote the fence to Submission(12) immediately without waiting on Encoder B!
    let mut enc_a = Keep::default();
    enc_a.use_texture(&uses);
    let mut overlap_fence = uses.capture_fence();
    assert!(matches!(overlap_fence, SharedTextureFence::PendingEncode { .. }));

    let mut enc_b = Keep::default();
    enc_b.use_texture(&uses);
    enc_a.stamp_submit(12);
    // Encoder B is STILL unsubmitted, yet overlap_fence promotes to Submission(12)!
    assert!(!uses.is_fence_complete(11, &mut overlap_fence));
    assert_eq!(overlap_fence, SharedTextureFence::Submission(12));
    assert!(uses.is_fence_complete(12, &mut overlap_fence));
    assert_eq!(overlap_fence, SharedTextureFence::Idle);

    enc_a.clear();
    enc_b.clear();
    f1.clear();
    f2.clear();
    assert_eq!(uses.active(), 0);
    assert_eq!(uses.capture_fence(), SharedTextureFence::Idle);
}
