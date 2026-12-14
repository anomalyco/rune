use super::{
    DescriptorCommit, DescriptorCtx, DescriptorSlot, PROJECTION_BYTES, QUAD_BYTES,
    TrackedDescriptorRegistry,
};

#[test]
fn confirm_pending_synchronously_confirms_and_respects_fail_closed_ctx() {
    let ctx0 = DescriptorCtx { lost_gen: 0, error_gen: 0, device_lost: false };
    let ctx_err = DescriptorCtx { lost_gen: 0, error_gen: 1, device_lost: false };
    let ctx_lost = DescriptorCtx { lost_gen: 0, error_gen: 0, device_lost: true };

    let mut commit = DescriptorCommit::default();
    let mut slot = DescriptorSlot::<PROJECTION_BYTES>::new();
    let a = [7u8; PROJECTION_BYTES];
    let b = [9u8; PROJECTION_BYTES];

    // Empty commit is a fast no-op.
    assert!(!commit.confirm_pending());

    // First write stages pending; unconfirmed until confirm_pending runs.
    assert!(slot.needs_upload(&a, ctx0, &mut commit));
    assert!(!slot.is_confirmed_for(ctx0));
    assert!(commit.has_pending());

    // Synchronous confirmation (wasm32 path) drains pending and confirms slot immediately.
    assert!(commit.confirm_pending());
    assert!(!commit.has_pending());
    assert!(!commit.confirm_pending());
    assert!(slot.is_confirmed_for(ctx0));
    assert!(!slot.needs_upload(&a, ctx0, &mut commit));

    // Mutating bytes requires re-upload until confirmed again.
    assert!(slot.needs_upload(&b, ctx0, &mut commit));
    assert!(!slot.is_confirmed_for(ctx0));
    assert!(commit.confirm_pending());
    assert!(slot.is_confirmed_for(ctx0));

    // Uncaptured error or device loss still fails closed even after synchronous confirmation.
    assert!(!slot.is_confirmed_for(ctx_err));
    assert!(slot.needs_upload(&b, ctx_err, &mut commit));
    assert!(commit.confirm_pending());
    assert!(slot.is_confirmed_for(ctx_err));

    assert!(slot.needs_upload(&b, ctx_lost, &mut commit));
    assert!(!slot.is_confirmed_for(ctx_err));
}

#[test]
fn tracked_descriptor_registry_confirms_on_submit_drops_on_abandon_and_detects_late_conflicts() {
    let ctx0 = DescriptorCtx { lost_gen: 0, error_gen: 0, device_lost: false };
    let mut commit = DescriptorCommit::default();
    let mut reg = TrackedDescriptorRegistry::<u64>::default();
    let mut slot = DescriptorSlot::<QUAD_BYTES>::new();
    let a = [1u8; QUAD_BYTES];
    let b = [2u8; QUAD_BYTES];

    // 1. External unregistered encoder returns Err(guard) for fallback callback attachment.
    assert!(slot.needs_upload(&a, ctx0, &mut commit));
    let guard = commit.take_pending().expect("pending batch");
    let mut returned = reg.try_park(&999, guard).expect_err("unregistered key must fall back");
    assert!(!slot.is_confirmed_for(ctx0));
    returned.complete();
    assert!(slot.is_confirmed_for(ctx0));

    // 2. Registered tracked encoder parks guard; confirms synchronously on submit.
    reg.register(1);
    reg.register(1); // idempotent
    assert_eq!(reg.len(), 1);
    assert!(slot.needs_upload(&b, ctx0, &mut commit));
    let guard_b = commit.take_pending().expect("pending b");
    assert!(reg.try_park(&1, guard_b).is_ok());
    assert!(!slot.is_confirmed_for(ctx0), "held tracked encoder must not confirm before submit");
    for mut g in reg.take(&1) {
        g.complete();
    }
    assert_eq!(reg.len(), 0);
    assert!(slot.is_confirmed_for(ctx0));
    assert!(!slot.needs_upload(&b, ctx0, &mut commit));

    // 3. Abandoned/unwound tracked encoder drops parked guard without confirming.
    reg.register(2);
    assert!(slot.needs_upload(&a, ctx0, &mut commit));
    let guard_a = commit.take_pending().expect("pending a");
    assert!(reg.try_park(&2, guard_a).is_ok());
    drop(reg.take(&2));
    assert_eq!(reg.len(), 0);
    assert!(!slot.is_confirmed_for(ctx0), "abandoned tracked encoder must fail closed");

    // 4. Held conflicting tracked encoder B blocks A confirmation and invalidates A if submitted late.
    reg.register(10);
    reg.register(11);
    assert!(slot.needs_upload(&b, ctx0, &mut commit));
    assert!(reg.try_park(&10, commit.take_pending().expect("held b")).is_ok());

    assert!(slot.needs_upload(&a, ctx0, &mut commit));
    assert!(reg.try_park(&11, commit.take_pending().expect("live a")).is_ok());
    for mut g in reg.take(&11) {
        g.complete();
    }
    assert!(!slot.is_confirmed_for(ctx0), "held conflicting tracked encoder B must block A");

    // Late submit of B completes out of order -> invalidates A so next A re-uploads.
    for mut g in reg.take(&10) {
        g.complete();
    }
    assert!(!slot.is_confirmed_for(ctx0), "late-submitted conflicting B must invalidate A");
    assert!(slot.needs_upload(&a, ctx0, &mut commit));

    // Clean follow-up A reconverges synchronously.
    reg.register(12);
    assert!(reg.try_park(&12, commit.take_pending().expect("fresh a")).is_ok());
    for mut g in reg.take(&12) {
        g.complete();
    }
    assert!(slot.is_confirmed_for(ctx0));
    assert!(!slot.needs_upload(&a, ctx0, &mut commit));
}

#[test]
fn independent_renderer_registries_with_identical_encoder_keys_never_collide() {
    let ctx0 = DescriptorCtx { lost_gen: 0, error_gen: 0, device_lost: false };

    // Simulate two independent Renderers on separate wgpu::Instances whose encoders hash to the
    // exact same per-instance hub key (`shared_key = 42`).
    let mut commit_a = DescriptorCommit::default();
    let mut commit_b = DescriptorCommit::default();
    assert_ne!(commit_a.renderer_id(), commit_b.renderer_id());

    let mut reg_a = TrackedDescriptorRegistry::<u64>::default();
    let mut reg_b = TrackedDescriptorRegistry::<u64>::default();
    let shared_key = 42u64;
    reg_a.register(shared_key);
    reg_b.register(shared_key);

    let mut slot_a = DescriptorSlot::<PROJECTION_BYTES>::new();
    let mut slot_b = DescriptorSlot::<PROJECTION_BYTES>::new();
    let bytes_a = [3u8; PROJECTION_BYTES];
    let bytes_b = [4u8; PROJECTION_BYTES];

    assert!(slot_a.needs_upload(&bytes_a, ctx0, &mut commit_a));
    assert!(reg_a.try_park(&shared_key, commit_a.take_pending().expect("a batch")).is_ok());

    assert!(slot_b.needs_upload(&bytes_b, ctx0, &mut commit_b));
    assert!(reg_b.try_park(&shared_key, commit_b.take_pending().expect("b batch")).is_ok());

    // Confirming renderer A's encoder must NOT confirm renderer B's descriptors.
    for mut g in reg_a.take(&shared_key) {
        g.complete();
    }
    assert!(slot_a.is_confirmed_for(ctx0));
    assert!(!slot_b.is_confirmed_for(ctx0), "renderer A submit must never confirm renderer B");
    assert_eq!(reg_a.len(), 0);
    assert_eq!(reg_b.len(), 1);

    // Dropping renderer B's encoder unsubmitted leaves slot B unconfirmed while slot A stays valid.
    drop(reg_b.take(&shared_key));
    assert!(slot_a.is_confirmed_for(ctx0));
    assert!(!slot_b.is_confirmed_for(ctx0), "abandoned renderer B encoder must stay unconfirmed");
}

#[test]
fn tracked_descriptor_registry_parks_common_guards_inline_and_recycles_overflow_capacity() {
    use std::sync::{Arc, atomic::AtomicUsize};

    let ctx0 = DescriptorCtx { lost_gen: 0, error_gen: 0, device_lost: false };
    let mut commit = DescriptorCommit::default();
    let mut reg = TrackedDescriptorRegistry::<u64>::default();
    let mut slot = DescriptorSlot::<QUAD_BYTES>::new();
    let counter = Arc::new(AtomicUsize::new(0));

    // Steady state (1 outstanding + 1 batch guard): zero overflow heap allocation.
    reg.register(1);
    assert!(reg.try_park_outstanding(&1, &counter));
    assert!(slot.needs_upload(&[1u8; QUAD_BYTES], ctx0, &mut commit));
    assert!(reg.try_park(&1, commit.take_pending().expect("batch 1")).is_ok());
    let mut g1 = reg.take(&1);
    assert_eq!(g1.overflow_capacity(), 0, "two guards must fit inline with zero heap alloc");
    g1.complete_all();
    assert_eq!(counter.load(std::sync::atomic::Ordering::Acquire), 0);

    // Overflow (>2 guards): recycles overflow Vec capacity on subsequent frames.
    reg.register(2);
    assert!(reg.try_park_outstanding(&2, &counter));
    for v in 2u8..=4 {
        assert!(slot.needs_upload(&[v; QUAD_BYTES], ctx0, &mut commit));
        assert!(reg.try_park(&2, commit.take_pending().expect("batch")).is_ok());
    }
    let mut g2 = reg.take(&2);
    let cap2 = g2.overflow_capacity();
    assert!(cap2 > 0, "4 guards spill into overflow Vec");
    g2.complete_all();
    reg.recycle_overflow(g2.into_overflow());
    assert_eq!(reg.spare_overflow_len(), 1);

    reg.register(3);
    assert!(reg.try_park_outstanding(&3, &counter));
    for v in 5u8..=7 {
        assert!(slot.needs_upload(&[v; QUAD_BYTES], ctx0, &mut commit));
        assert!(reg.try_park(&3, commit.take_pending().expect("batch")).is_ok());
    }
    let mut g3 = reg.take(&3);
    assert_eq!(reg.spare_overflow_len(), 0, "recycled overflow Vec must be popped and reused");
    assert!(g3.overflow_capacity() >= cap2);
    g3.complete_all();
    assert_eq!(counter.load(std::sync::atomic::Ordering::Acquire), 0);
}

#[test]
fn tracked_descriptor_registry_compacts_inline_holes_preserving_insertion_order() {
    let ctx0 = DescriptorCtx { lost_gen: 0, error_gen: 0, device_lost: false };
    let mut commit = DescriptorCommit::default();
    let mut reg = TrackedDescriptorRegistry::<u64>::default();
    let mut slot_a = DescriptorSlot::<QUAD_BYTES>::new();
    let mut slot_b = DescriptorSlot::<QUAD_BYTES>::new();
    let mut slot_c = DescriptorSlot::<QUAD_BYTES>::new();

    // Park 3 raw guards: A (inline[0]), B (inline[1]), C (overflow[0]).
    assert!(slot_a.needs_upload(&[1u8; QUAD_BYTES], ctx0, &mut commit));
    let arc_a = reg.park_raw(7, commit.take_pending().expect("a"));
    assert!(slot_b.needs_upload(&[2u8; QUAD_BYTES], ctx0, &mut commit));
    let arc_b = reg.park_raw(7, commit.take_pending().expect("b"));
    assert!(slot_c.needs_upload(&[3u8; QUAD_BYTES], ctx0, &mut commit));
    let arc_c = reg.park_raw(7, commit.take_pending().expect("c"));

    // Drop A so retain prunes inline[0]; subsequent park of D must compact [B, C] and append D last.
    drop(arc_a);
    assert!(slot_a.needs_upload(&[4u8; QUAD_BYTES], ctx0, &mut commit));
    let _arc_d = reg.park_raw(7, commit.take_pending().expect("d"));

    let mut guards = reg.take(&7).into_iter();
    let mut first = guards.next().expect("first surviving guard must be B");
    first.complete();
    assert!(slot_b.is_confirmed_for(ctx0), "B must remain first after pruning A");
    assert!(!slot_c.is_confirmed_for(ctx0), "C must come after B");
    assert!(!slot_a.is_confirmed_for(ctx0), "D must come last after compaction");

    let mut second = guards.next().expect("second surviving guard must be C");
    second.complete();
    assert!(slot_c.is_confirmed_for(ctx0), "C must stay second after compaction");
    assert!(!slot_a.is_confirmed_for(ctx0), "D must stay strictly after C");

    let mut third = guards.next().expect("third guard must be D");
    third.complete();
    assert!(slot_a.is_confirmed_for(ctx0), "D must complete last");
    assert!(guards.next().is_none());
    drop((arc_b, arc_c));
}