use rune_alloc::{SmallBuf, SmallVec};

use super::super::init::{PendingLazyBuf, PreparedInlineClears, RecordedSlot, RecordedSlots};
use super::{
    BARRIER_RETAIN_FLOOR, Dx12EncoderScratch, PtrRing, RetainedResources, SCRATCH_VEC_RETAIN_CAP,
    is_read_only_binding_states, push_dedup, push_dedup_owned,
};
use crate::win_com::d3d12::{
    D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_STATE_COPY_DEST,
    D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_DEPTH_READ,
    D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_INDEX_BUFFER,
    D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET,
    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
    D3D12_RESOURCE_STATES,
};

#[test]
fn raw_barriers_reuses_allocation_across_steady_flushes_and_resets() {
    let mut scratch = Dx12EncoderScratch::default();
    assert!(scratch.is_empty());
    assert_eq!(scratch.raw_barriers.capacity(), 0);
    assert_eq!(scratch.prepare_raw_barriers(), 0);

    scratch.raw_barriers.reserve(8);
    for _ in 0..8 {
        scratch.raw_barriers.push(D3D12_RESOURCE_BARRIER::default());
    }
    assert!(!scratch.is_empty());
    let ptr = scratch.raw_barriers.as_ptr();
    let cap = scratch.raw_barriers.capacity();
    assert!(cap >= 8 && cap <= BARRIER_RETAIN_FLOOR);

    scratch.finish_barrier_flush(8);
    assert!(scratch.is_empty());
    assert_eq!(scratch.raw_barriers.as_ptr(), ptr);
    assert_eq!(scratch.raw_barriers.capacity(), cap);

    for _ in 0..16 {
        scratch.raw_barriers.clear();
        scratch.raw_barriers.reserve(8);
        for _ in 0..8 {
            scratch.raw_barriers.push(D3D12_RESOURCE_BARRIER::default());
        }
        assert_eq!(scratch.raw_barriers.as_ptr(), ptr);
        assert_eq!(scratch.raw_barriers.capacity(), cap);
        scratch.finish_barrier_flush(8);
        scratch.clear();
        assert!(scratch.is_empty());
        assert_eq!(scratch.raw_barriers.as_ptr(), ptr);
        assert_eq!(scratch.raw_barriers.capacity(), cap);
    }
}

#[test]
fn raw_barriers_shrinks_after_burst_flush_and_clear() {
    let mut scratch = Dx12EncoderScratch::default();
    scratch.raw_barriers.reserve(SCRATCH_VEC_RETAIN_CAP * 4);
    scratch.raw_barriers.push(D3D12_RESOURCE_BARRIER::default());
    scratch.clear();
    assert!(scratch.is_empty());
    assert!(scratch.raw_barriers.capacity() <= SCRATCH_VEC_RETAIN_CAP);

    scratch.raw_barriers.reserve(BARRIER_RETAIN_FLOOR * 8);
    scratch.raw_barriers.push(D3D12_RESOURCE_BARRIER::default());
    scratch.finish_barrier_flush(2);
    assert!(scratch.is_empty());
    assert!(scratch.raw_barriers.capacity() <= BARRIER_RETAIN_FLOOR);
}

#[test]
fn render_pass_inline_scratch_stays_inline_for_eight_targets() {
    for n in 0..=8 {
        let mut rtvs = SmallVec::<D3D12_CPU_DESCRIPTOR_HANDLE, 8>::with_capacity(n);
        let mut colors = SmallBuf::<(usize, D3D12_CPU_DESCRIPTOR_HANDLE), 8>::with_capacity(n);
        for i in 0..n {
            let h = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: i + 1 };
            rtvs.push(h);
            colors.push((i, h));
        }
        assert!(!rtvs.spilled());
        assert!(!colors.spilled());
        assert_eq!(rtvs.len(), n);
        assert_eq!(colors.len(), n);
    }
    let mut spilled_rtvs = SmallVec::<D3D12_CPU_DESCRIPTOR_HANDLE, 8>::with_capacity(9);
    spilled_rtvs.push(D3D12_CPU_DESCRIPTOR_HANDLE::default());
    assert!(spilled_rtvs.spilled());

    let mut spilled_colors = SmallBuf::<(usize, D3D12_CPU_DESCRIPTOR_HANDLE), 8>::with_capacity(9);
    spilled_colors.push((0, D3D12_CPU_DESCRIPTOR_HANDLE::default()));
    assert!(spilled_colors.spilled());

    assert_eq!(PendingLazyBuf::<'static>::inline_capacity(), 9);
}

#[test]
fn lazy_init_scratch_stays_inline_and_spills_past_caps() {
    assert_eq!(PreparedInlineClears::inline_capacity(), 4);

    // Filtered collect mirrors `build_lazy_init_preamble`'s `bufs`: `Filter`'s zero lower bound
    // keeps up to 8 matching references inline even when scanning a larger slice.
    let items: [u8; 16] = core::array::from_fn(|i| i as u8);
    let bufs: SmallBuf<&u8, 8> = items.iter().filter(|&&v| v & 1 == 0).collect();
    assert!(!bufs.spilled());
    assert_eq!(bufs.len(), 8);
    let mut sum_ref = 0usize;
    for &b in &bufs {
        sum_ref += usize::from(*b);
    }
    let mut sum_owned = 0usize;
    for b in bufs {
        sum_owned += usize::from(*b);
    }
    assert_eq!(sum_ref, 56);
    assert_eq!(sum_owned, 56);

    let mut more: SmallBuf<&u8, 8> = items[..8].iter().collect();
    assert!(!more.spilled());
    more.push(&items[8]);
    assert!(more.spilled());
    assert_eq!(more.len(), 9);

    // `seen` in `prepare_inline_clears` (4-tuple) and `updates` in `build_lazy_init_preamble`
    // (5-tuple) both stay inline through 16 entries and spill on the 17th.
    let mut seen: SmallVec<(usize, u32, u32, u32), 16> = SmallVec::new();
    for i in 0..16u32 {
        let key = (i as usize, i, 0, i & 1);
        assert!(!seen.contains(&key));
        seen.push(key);
        assert!(seen.contains(&key));
    }
    assert!(!seen.spilled());
    seen.push((16, 16, 0, 0));
    assert!(seen.spilled());

    let mut updates: SmallVec<(usize, u32, u32, u32, bool), 16> = SmallVec::new();
    for i in 0..16u32 {
        updates.push((i as usize, i, 0, 0, i & 1 == 0));
    }
    assert!(!updates.spilled());
    updates.push((16, 16, 0, 0, true));
    assert!(updates.spilled());
    assert_eq!(updates.into_iter().count(), 17);
}

#[test]
fn recorded_lazy_init_slots_stay_inline_up_to_four_and_spill_to_heap() {
    let mut empty = RecordedSlots::new(0);
    assert!(matches!(empty, RecordedSlots::Inline { len: 0, .. }));
    assert_eq!(empty.len(), 0);
    assert_eq!(empty.get(0), None);
    empty.record(0, true, true);
    assert_eq!(empty.get(0), None);

    let mut one = RecordedSlots::new(1);
    assert!(matches!(one, RecordedSlots::Inline { len: 1, .. }));
    assert_eq!(one.len(), 1);
    assert_eq!(one.get(0), None);
    assert_eq!(one.get(1), None);
    one.record(0, true, true);
    assert_eq!(one.get(0), Some(RecordedSlot { first_use_needs_clear: true, final_init: true }));
    one.record(0, false, false);
    assert_eq!(one.get(0), Some(RecordedSlot { first_use_needs_clear: true, final_init: false }));
    one.record(1, true, true);
    assert_eq!(one.get(1), None);

    let mut four = RecordedSlots::new(4);
    assert!(matches!(four, RecordedSlots::Inline { len: 4, .. }));
    assert_eq!(four.len(), 4);
    four.record(0, false, true);
    four.record(3, true, false);
    assert_eq!(four.get(0), Some(RecordedSlot { first_use_needs_clear: false, final_init: true }));
    assert_eq!(four.get(1), None);
    assert_eq!(four.get(2), None);
    assert_eq!(four.get(3), Some(RecordedSlot { first_use_needs_clear: true, final_init: false }));
    four.record(4, true, true);
    assert_eq!(four.get(4), None);

    let mut five = RecordedSlots::new(5);
    assert!(matches!(&five, RecordedSlots::Heap(v) if v.len() == 5));
    assert_eq!(five.len(), 5);
    five.record(4, true, true);
    assert_eq!(five.get(4), Some(RecordedSlot { first_use_needs_clear: true, final_init: true }));
    five.record(4, false, false);
    assert_eq!(five.get(4), Some(RecordedSlot { first_use_needs_clear: true, final_init: false }));
    assert_eq!(five.get(0), None);
    five.record(5, true, true);
    assert_eq!(five.get(5), None);
}

#[test]
fn pending_callback_vecs_reuse_capacity_and_cap_after_burst() {
    let mut scratch = Dx12EncoderScratch::default();
    assert!(scratch.is_empty());
    assert_eq!(scratch.pending_maps.capacity(), 0);
    assert_eq!(scratch.pending_work_done.capacity(), 0);

    scratch.pending_maps.reserve(4);
    let maps_ptr = scratch.pending_maps.as_ptr();
    let maps_cap = scratch.pending_maps.capacity();
    assert!(maps_cap >= 4 && maps_cap <= SCRATCH_VEC_RETAIN_CAP);

    scratch.pending_work_done.reserve(4);
    scratch.pending_work_done.push(Box::new(|| {}));
    assert!(!scratch.is_empty());
    let work_ptr = scratch.pending_work_done.as_ptr();
    let work_cap = scratch.pending_work_done.capacity();
    assert!(work_cap >= 4 && work_cap <= SCRATCH_VEC_RETAIN_CAP);

    scratch.clear();
    assert!(scratch.is_empty());
    assert_eq!((scratch.pending_maps.as_ptr(), scratch.pending_maps.capacity()), (maps_ptr, maps_cap));
    assert_eq!(
        (scratch.pending_work_done.as_ptr(), scratch.pending_work_done.capacity()),
        (work_ptr, work_cap),
    );

    scratch.pending_maps.reserve(SCRATCH_VEC_RETAIN_CAP * 4);
    scratch.pending_work_done.reserve(SCRATCH_VEC_RETAIN_CAP * 4);
    scratch.pending_work_done.push(Box::new(|| {}));
    scratch.clear();
    assert!(scratch.is_empty());
    assert!(scratch.pending_maps.capacity() <= SCRATCH_VEC_RETAIN_CAP);
    assert!(scratch.pending_work_done.capacity() <= SCRATCH_VEC_RETAIN_CAP);
}

#[test]
fn ptr_ring_dedups_evicts_fifo_and_clears() {
    let mut ring: PtrRing<usize, 4> = PtrRing::default();
    assert_eq!(ring.len, 0);
    // Zero is a valid key rather than an empty sentinel.
    assert!(!ring.contains(0));
    assert!(ring.insert(0));
    assert_eq!(ring.len, 1);
    assert!(ring.contains(0));
    assert!(!ring.insert(0));

    // Fill remaining slots; duplicate inserts must not advance the eviction cursor.
    assert!(ring.insert(0x10));
    assert!(ring.insert(0x20));
    assert!(ring.insert(0x30));
    for _ in 0..4 {
        assert!(!ring.insert(0));
        assert!(!ring.insert(0x10));
    }

    // Distinct inserts past capacity evict oldest-first and wrap cleanly across laps.
    assert!(ring.insert(0x40));
    assert!(!ring.contains(0));
    assert!(ring.contains(0x10));
    assert!(ring.insert(0x50));
    assert!(!ring.contains(0x10));
    assert!(ring.insert(0x60));
    assert!(ring.insert(0x70));
    assert!(ring.insert(0x80));
    assert!(!ring.contains(0x40));
    assert!(ring.contains(0x80));

    ring.clear();
    assert_eq!(ring.len, 0);
    assert!(!ring.contains(0x80));
    assert!(ring.insert(0x80));
}

#[test]
fn retained_dedup_ring_skips_clones_and_clears_with_scratch() {
    use core::cell::Cell;

    struct Tracked<'a>(&'a Cell<usize>);
    impl Clone for Tracked<'_> {
        fn clone(&self) -> Self {
            self.0.set(self.0.get() + 1);
            Self(self.0)
        }
    }

    let clones = Cell::new(0);
    let item = Tracked(&clones);
    let mut ring: PtrRing<(usize, usize), 4> = PtrRing::default();
    let mut kept: Vec<Tracked<'_>> = Vec::new();
    for key in [(1, 10), (2, 10), (1, 10), (1, 20), (2, 10), (1, 20)] {
        push_dedup(&mut ring, &mut kept, key, &item);
    }
    // Same PSO with a different root signature stays distinct from `(1, 10)`.
    assert_eq!(kept.len(), 3);
    assert_eq!(clones.get(), 3);

    let mut scratch = Dx12EncoderScratch::default();
    assert!(scratch.retained.recent_buffers.insert(0x10));
    assert!(scratch.retained.recent_textures.insert(0x20));
    assert!(scratch.retained.recent_views.insert(0x30));
    assert!(scratch.retained.recent_bind_groups.insert(0x100));
    assert!(scratch.retained.recent_render_pipelines.insert((0x200, 0x300)));
    assert!(scratch.retained.recent_compute_pipelines.insert((0x400, 0x500)));
    assert!(scratch.pass_read_only_groups.insert(0x100));
    assert!(!scratch.retained.is_empty());
    assert!(!scratch.is_empty());

    scratch.clear();
    assert!(scratch.retained.is_empty());
    assert!(scratch.is_empty());
    assert!(!scratch.pass_read_only_groups.contains(0x100));
    assert!(scratch.retained.recent_buffers.insert(0x10));
    assert!(scratch.retained.recent_textures.insert(0x20));
    assert!(scratch.retained.recent_views.insert(0x30));
    assert!(scratch.retained.recent_bind_groups.insert(0x100));
    let taken = core::mem::take(&mut scratch.retained);
    assert!(scratch.retained.is_empty());
    assert!(!taken.is_empty());
}

#[test]
fn ptr_ring_eight_slot_arc_dedup_and_owned_drop() {
    use std::sync::Arc;

    let mut ring: PtrRing<usize, 8> = PtrRing::default();
    let mut kept: Vec<Arc<u32>> = Vec::new();
    let arcs: [Arc<u32>; 9] = core::array::from_fn(|i| Arc::new(i as u32));

    for arc in &arcs[..8] {
        push_dedup(&mut ring, &mut kept, Arc::as_ptr(arc).addr(), arc);
    }
    assert_eq!(kept.len(), 8);
    assert_eq!((ring.len, ring.cursor), (8, 0));
    for arc in &arcs[..8] {
        assert_eq!(Arc::strong_count(arc), 2);
    }

    // Re-inserting any resident Arc skips `Arc::clone` and leaves `cursor` unchanged.
    for arc in &arcs[..8] {
        push_dedup(&mut ring, &mut kept, Arc::as_ptr(arc).addr(), arc);
        assert_eq!(Arc::strong_count(arc), 2);
    }
    assert_eq!(kept.len(), 8);
    assert_eq!(ring.cursor, 0);

    // A 9th distinct Arc evicts slot 0 (oldest), allowing re-insert while slot 1 stays resident.
    push_dedup(&mut ring, &mut kept, Arc::as_ptr(&arcs[8]).addr(), &arcs[8]);
    assert_eq!(kept.len(), 9);
    assert_eq!(Arc::strong_count(&arcs[8]), 2);
    assert!(!ring.contains(Arc::as_ptr(&arcs[0]).addr()));
    assert!(ring.contains(Arc::as_ptr(&arcs[1]).addr()));

    push_dedup(&mut ring, &mut kept, Arc::as_ptr(&arcs[0]).addr(), &arcs[0]);
    assert_eq!(kept.len(), 10);
    assert_eq!(Arc::strong_count(&arcs[0]), 3);
    assert!(!ring.contains(Arc::as_ptr(&arcs[1]).addr()));

    ring.clear();
    kept.clear();
    assert_eq!((ring.len, ring.cursor), (0, 0));
    assert!(ring.insert(Arc::as_ptr(&arcs[8]).addr()));
    ring.clear();
    for arc in &arcs {
        assert_eq!(Arc::strong_count(arc), 1);
    }

    // Owned dedup moves on miss and drops duplicate without pushing.
    push_dedup_owned(&mut ring, &mut kept, Arc::as_ptr(&arcs[0]).addr(), Arc::clone(&arcs[0]));
    assert_eq!(kept.len(), 1);
    assert_eq!(Arc::strong_count(&arcs[0]), 2);
    push_dedup_owned(&mut ring, &mut kept, Arc::as_ptr(&arcs[0]).addr(), Arc::clone(&arcs[0]));
    assert_eq!(kept.len(), 1);
    assert_eq!(Arc::strong_count(&arcs[0]), 2);
    push_dedup_owned(&mut ring, &mut kept, Arc::as_ptr(&arcs[1]).addr(), Arc::clone(&arcs[1]));
    assert_eq!(kept.len(), 2);
    assert_eq!(Arc::strong_count(&arcs[1]), 2);
    ring.clear();
    push_dedup_owned(&mut ring, &mut kept, Arc::as_ptr(&arcs[0]).addr(), Arc::clone(&arcs[0]));
    assert_eq!(kept.len(), 3);
    assert_eq!(Arc::strong_count(&arcs[0]), 3);

    // `RetainedResources::default()` starts empty and `clear()` resets each resource ring.
    let mut retained = RetainedResources::default();
    assert!(retained.is_empty());
    assert!(retained.recent_buffers.insert(0x1));
    assert!(!retained.is_empty());
    retained.clear();
    assert!(retained.is_empty());
    assert!(retained.recent_textures.insert(0x2));
    assert!(!retained.is_empty());
    retained.clear();
    assert!(retained.is_empty());
    assert!(retained.recent_views.insert(0x3));
    assert!(!retained.is_empty());
    retained.clear();
    assert!(retained.is_empty());
}

#[test]
fn read_only_binding_states_accepts_only_combinable_reads() {
    let srv = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
        | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
    let ro_bufs = [
        D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
        D3D12_RESOURCE_STATE_INDEX_BUFFER,
        D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        srv,
    ];
    let ro_views = [srv, D3D12_RESOURCE_STATE_DEPTH_READ, D3D12_RESOURCE_STATE_COPY_SOURCE];
    assert!(is_read_only_binding_states(core::iter::empty(), core::iter::empty()));
    assert!(is_read_only_binding_states(ro_bufs.into_iter(), ro_views.into_iter()));

    for bad in [
        D3D12_RESOURCE_STATES(0),
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_RENDER_TARGET,
        D3D12_RESOURCE_STATE_DEPTH_WRITE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    ] {
        assert!(!is_read_only_binding_states([bad].into_iter(), core::iter::empty()));
        assert!(!is_read_only_binding_states(core::iter::empty(), [bad].into_iter()));
    }
    assert!(!is_read_only_binding_states(
        core::iter::empty(),
        [D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER].into_iter(),
    ));
}

#[test]
fn encoder_scratch_with_raw_barriers_remains_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Dx12EncoderScratch>();
    assert_send::<Box<Dx12EncoderScratch>>();
    assert_send::<D3D12_RESOURCE_BARRIER>();
}
