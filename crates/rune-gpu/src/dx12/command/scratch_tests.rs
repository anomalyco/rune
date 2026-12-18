use rune_alloc::{SmallBuf, SmallVec};

use super::super::init::PendingLazyBuf;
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
fn encoder_scratch_with_raw_barriers_remains_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Dx12EncoderScratch>();
    assert_send::<Box<Dx12EncoderScratch>>();
    assert_send::<D3D12_RESOURCE_BARRIER>();
}
