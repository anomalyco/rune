use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::super::{Gpu, OFFSCREEN_FORMAT, Renderer};
use crate::render::loss_latch::{
    GpuFailureKind, GpuLossLatch, GpuLossPolicy, LatchState, TerminalLoss,
};
use crate::window::retire::{Retire, drain_host_gpus_for_drop};

fn is_armed(latch: &Arc<GpuLossLatch>) -> bool {
    matches!(*latch.state.lock().unwrap_or_else(|e| e.into_inner()), LatchState::Armed)
}

fn is_detached(latch: &Arc<GpuLossLatch>) -> bool {
    matches!(*latch.state.lock().unwrap_or_else(|e| e.into_inner()), LatchState::Detached)
}

#[test]
fn gpu_less_sibling_clean_drop_keeps_the_shared_latch_armed_and_failures_latch() {
    let latch = GpuLossLatch::new();
    let _w1 = TerminalLoss::new(GpuLossPolicy::Terminal, Some(Arc::clone(&latch)));
    let w2 = TerminalLoss::new(GpuLossPolicy::Terminal, Some(Arc::clone(&latch)));
    latch.note_gpu_attached();

    w2.prepare_clean_gpu_drop(None);
    assert_eq!(latch.attached_gpus(), 1, "closing a GPU-less sibling must not detach the GPU registration");
    assert!(is_armed(&latch), "the shared latch stays Armed while a GPU callback table holds it");
    assert!(
        latch.record_device_lost(true, "destroyed"),
        "a real Destroyed event must still latch while another window is attached",
    );
    assert!(latch.is_failed());
    assert_eq!(latch.kind(), Some(GpuFailureKind::DeviceLost));

    // The full host GPU drain path with no active or parked device takes the same None branch.
    let latch2 = GpuLossLatch::new();
    let w2_drain = TerminalLoss::new(GpuLossPolicy::Terminal, Some(Arc::clone(&latch2)));
    latch2.note_gpu_attached();
    let mut gpu_dropped = false;
    let mut initial_gpu = None;
    let mut parked_gpu = None;
    let mut active_gpu = None;
    let mut retire = Retire::default();
    drain_host_gpus_for_drop(
        &mut gpu_dropped,
        &mut initial_gpu,
        &mut parked_gpu,
        &mut active_gpu,
        &mut retire,
        &w2_drain,
        |_| unreachable!("no GPU is shared by a drain with no devices"),
    );
    assert!(gpu_dropped);
    assert_eq!(latch2.attached_gpus(), 1);
    assert!(is_armed(&latch2), "drain with active=None and parked=None must not disarm a sibling latch");
    assert!(latch2.record_device_lost(true, "destroyed"));
    assert_eq!(latch2.kind(), Some(GpuFailureKind::DeviceLost));
}

#[test]
fn single_window_zero_attached_clean_drop_detaches_so_destroyed_is_ignored() {
    let latch = GpuLossLatch::new();
    let tl = TerminalLoss::new(GpuLossPolicy::Terminal, Some(Arc::clone(&latch)));
    assert_eq!(latch.attached_gpus(), 0);
    tl.prepare_clean_gpu_drop(None);
    assert!(is_detached(&latch), "a zero-attached latch detaches on clean drop");
    assert!(
        !latch.record_device_lost(true, "destroyed"),
        "a detached latch ignores drop-triggered Destroyed",
    );
    assert!(!latch.is_failed());
    assert_eq!(latch.reason(), None);

    // A non-Destroyed DeviceLost is still a failure from Detached.
    assert!(latch.record_device_lost(false, "lost"));
    assert_eq!(latch.kind(), Some(GpuFailureKind::DeviceLost));
    assert_eq!(latch.reason().as_deref(), Some("lost"));

    // Drain with no devices is also a clean detach when nothing is attached.
    let latch2 = GpuLossLatch::new();
    let tl2 = TerminalLoss::new(GpuLossPolicy::Terminal, Some(Arc::clone(&latch2)));
    let mut gpu_dropped = false;
    let mut initial_gpu = None;
    let mut parked_gpu = None;
    let mut active_gpu = None;
    let mut retire = Retire::default();
    drain_host_gpus_for_drop(
        &mut gpu_dropped,
        &mut initial_gpu,
        &mut parked_gpu,
        &mut active_gpu,
        &mut retire,
        &tl2,
        |_| unreachable!("no GPU is shared by a drain with no devices"),
    );
    assert!(is_detached(&latch2));
    assert!(!latch2.record_device_lost(true, "destroyed"));
    assert!(!latch2.is_failed());
}

#[test]
fn note_gpu_detached_saturates_at_zero_and_last_detach_allows_clean_drop() {
    let latch = GpuLossLatch::new();
    let tl = TerminalLoss::new(GpuLossPolicy::Terminal, Some(Arc::clone(&latch)));

    latch.note_gpu_detached();
    assert_eq!(latch.attached_gpus(), 0, "detaching at zero must saturate at zero");
    latch.note_gpu_attached();
    latch.note_gpu_attached();
    assert_eq!(latch.attached_gpus(), 2);

    tl.prepare_clean_gpu_drop(None);
    assert!(is_armed(&latch), "two attachments keep the latch Armed");
    latch.note_gpu_detached();
    assert_eq!(latch.attached_gpus(), 1);
    tl.prepare_clean_gpu_drop(None);
    assert!(is_armed(&latch), "one remaining attachment keeps the latch Armed");
    latch.note_gpu_detached();
    assert_eq!(latch.attached_gpus(), 0);
    latch.note_gpu_detached();
    assert_eq!(latch.attached_gpus(), 0, "repeated detaches still saturate at zero");

    tl.prepare_clean_gpu_drop(None);
    assert!(is_detached(&latch), "once the last registration detaches, a clean drop disarms the latch");
    assert!(!latch.record_device_lost(true, "destroyed"));
    assert!(!latch.is_failed());
}

#[test]
fn real_gpu_callbacks_multiset_registration_survives_gpu_less_prepare_drop() {
    let Some(gpu) = Gpu::test_headless_or_noop().map(Arc::new) else { return };
    let latch = GpuLossLatch::new();
    let w1 = TerminalLoss::new(GpuLossPolicy::Terminal, Some(Arc::clone(&latch)));
    let w2 = TerminalLoss::new(GpuLossPolicy::Terminal, Some(Arc::clone(&latch)));

    w1.attach_gpu(&gpu);
    assert_eq!(latch.attached_gpus(), 1);
    w2.prepare_clean_gpu_drop(None);
    assert_eq!(
        latch.attached_gpus(),
        1,
        "a GPU-less prepare on sibling w2 must keep w1's callback registration",
    );
    assert!(is_armed(&latch));

    w2.attach_gpu(&gpu);
    assert_eq!(latch.attached_gpus(), 2, "two Terminal owners sharing a latch register twice");
    w1.detach_gpu(&gpu);
    assert_eq!(latch.attached_gpus(), 1);
    w2.prepare_clean_gpu_drop(None);
    assert_eq!(latch.attached_gpus(), 1);
    assert!(is_armed(&latch));
    w2.detach_gpu(&gpu);
    assert_eq!(latch.attached_gpus(), 0);
    w2.prepare_clean_gpu_drop(None);
    assert!(is_detached(&latch));
    assert!(!latch.record_device_lost(true, "destroyed"));
    assert!(!latch.is_failed());
}

#[test]
fn drain_host_gpus_for_drop_parked_only_shared_keeps_sibling_registration_and_latch_armed() {
    let Some(gpu) = Gpu::test_headless_or_noop().map(Arc::new) else { return };
    let latch = GpuLossLatch::new();
    let sibling = TerminalLoss::new(GpuLossPolicy::Terminal, Some(Arc::clone(&latch)));
    let closing = TerminalLoss::new(GpuLossPolicy::Terminal, Some(Arc::clone(&latch)));
    sibling.attach_gpu(&gpu);
    assert_eq!(latch.attached_gpus(), 1);

    let sibling_gpu = Arc::clone(&gpu);
    let renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut gpu_dropped = false;
    let mut initial_gpu = None;
    let mut parked_gpu = Some((gpu, renderer));
    let mut active_gpu: Option<(Arc<Gpu>, Renderer)> = None;
    let mut retire = Retire::default();
    let mut shared_calls = 0usize;
    drain_host_gpus_for_drop(
        &mut gpu_dropped,
        &mut initial_gpu,
        &mut parked_gpu,
        &mut active_gpu,
        &mut retire,
        &closing,
        |shared| {
            shared_calls += 1;
            assert!(Arc::ptr_eq(&shared, &sibling_gpu));
            drop(shared);
        },
    );
    assert!(gpu_dropped);
    assert!(parked_gpu.is_none());
    assert!(active_gpu.is_none());
    assert_eq!(shared_calls, 1, "the still-shared parked GPU is handed to on_shared");
    assert_eq!(
        latch.attached_gpus(),
        1,
        "dropping a parked-only GPU shared with a live sibling must not decrement the sibling's registration",
    );
    assert!(is_armed(&latch), "the shared latch stays Armed for the live sibling");
    assert!(!latch.is_failed());
    assert!(
        latch.record_device_lost(true, "destroyed"),
        "the sibling still observes Destroyed on the shared device",
    );
    assert_eq!(latch.kind(), Some(GpuFailureKind::DeviceLost));
    drop(sibling_gpu);
}

#[test]
fn drain_host_gpus_for_drop_parked_only_sole_arc_marks_clean_drop_and_detaches() {
    let real_gpu = Gpu::test_adapter_available();
    let Some(gpu) = Gpu::test_headless_or_noop().map(Arc::new) else { return };
    let latch = GpuLossLatch::new();
    let closing = TerminalLoss::new(GpuLossPolicy::Terminal, Some(Arc::clone(&latch)));
    closing.attach_gpu(&gpu);
    closing.detach_gpu(&gpu);
    assert_eq!(latch.attached_gpus(), 0);

    let wake_hits = Arc::new(AtomicUsize::new(0));
    let hits = Arc::clone(&wake_hits);
    let _wake = gpu.add_recover_wake(Arc::new(move || {
        hits.fetch_add(1, Ordering::SeqCst);
    }));
    let device = gpu.device.clone();
    let renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut gpu_dropped = false;
    let mut initial_gpu = None;
    let mut parked_gpu = Some((gpu, renderer));
    let mut active_gpu: Option<(Arc<Gpu>, Renderer)> = None;
    let mut retire = Retire::default();
    let mut shared_gpu = None;
    drain_host_gpus_for_drop(
        &mut gpu_dropped,
        &mut initial_gpu,
        &mut parked_gpu,
        &mut active_gpu,
        &mut retire,
        &closing,
        |shared| {
            assert!(shared_gpu.is_none());
            shared_gpu = Some(shared);
        },
    );
    assert!(gpu_dropped);
    assert!(parked_gpu.is_none());
    assert!(active_gpu.is_none());
    assert_eq!(latch.attached_gpus(), 0);
    assert!(
        is_detached(&latch),
        "a sole-arc parked-only GPU with zero registrations detaches the latch",
    );
    assert!(!latch.record_device_lost(true, "destroyed"));
    assert!(!latch.is_failed());

    assert!(shared_gpu.is_none(), "sole-arc parked GPU must not be reported as shared");
    if real_gpu {
        device.destroy();
        rune_gpu::health::poll(&device, rune_gpu::PollType::Poll).ok();
        assert_eq!(
            wake_hits.load(Ordering::SeqCst),
            0,
            "mark_clean_drop on the sole-arc parked GPU must suppress recover wakes",
        );
    }
    drop(device);
}

#[test]
fn clean_drop_of_one_distinct_gpu_keeps_shared_latch_armed_for_other_gpu() {
    if !Gpu::test_adapter_available() {
        return;
    }
    let gpu_a = Arc::new(
        Gpu::try_for_display(Gpu::wgpu_instance(), rune_gpu::Features::empty())
            .expect("gpu_a"),
    );
    let gpu_b = Arc::new(
        Gpu::try_for_display(Gpu::wgpu_instance(), rune_gpu::Features::empty())
            .expect("gpu_b"),
    );
    let latch = GpuLossLatch::new();
    let w_a = TerminalLoss::new(GpuLossPolicy::Terminal, Some(Arc::clone(&latch)));
    let w_b = TerminalLoss::new(GpuLossPolicy::Terminal, Some(Arc::clone(&latch)));
    w_a.attach_gpu(&gpu_a);
    w_b.attach_gpu(&gpu_b);
    assert_eq!(latch.attached_gpus(), 2);

    // Dropping gpu_a (its sole Arc) must mark gpu_a clean-drop without disarming the shared
    // latch while gpu_b is still attached.
    w_a.prepare_clean_gpu_drop(Some(&gpu_a));
    assert_eq!(latch.attached_gpus(), 1);
    assert!(is_armed(&latch), "shared latch must stay Armed while gpu_b remains attached");
    drop(gpu_a);
    assert!(is_armed(&latch));
    assert!(!latch.is_failed());

    // Once gpu_b also cleanly drops, attached_gpus reaches 0 and the latch detaches.
    w_b.prepare_clean_gpu_drop(Some(&gpu_b));
    assert_eq!(latch.attached_gpus(), 0);
    assert!(is_detached(&latch));
    drop(gpu_b);
}
