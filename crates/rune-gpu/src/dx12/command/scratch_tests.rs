use rune_alloc::{SmallBuf, SmallVec};

use super::super::init::{PendingLazyBuf, PreparedInlineClears, RecordedSlot, RecordedSlots};
use super::{BARRIER_RETAIN_FLOOR, Dx12EncoderScratch, SCRATCH_VEC_RETAIN_CAP};
use crate::win_com::d3d12::{D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_RESOURCE_BARRIER};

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
fn encoder_scratch_with_raw_barriers_remains_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Dx12EncoderScratch>();
    assert_send::<Box<Dx12EncoderScratch>>();
    assert_send::<D3D12_RESOURCE_BARRIER>();
}
