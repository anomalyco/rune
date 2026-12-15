use std::cell::{Cell, RefCell};
use std::sync::Arc;

use super::create::evict_stale_gpu_pool;
use super::lifecycle::should_park_released_gpu;
use super::render::FrameIdleWait;
use crate::render::Gpu;

#[test]
fn should_park_released_gpu_requires_healthy_live_sibling_and_matching_pool() {
    assert!(should_park_released_gpu(true, true, false, false, 2, true));
    assert!(!should_park_released_gpu(false, true, false, false, 2, true), "give_up_surface must not park");
    assert!(!should_park_released_gpu(true, false, false, false, 2, true), "macOS/wasm must not park");
    assert!(!should_park_released_gpu(true, true, true, false, 2, true), "lost GPU must not park");
    assert!(!should_park_released_gpu(true, true, false, true, 2, true), "terminal-latched host must not park");
    assert!(!should_park_released_gpu(true, true, false, false, 1, true), "sole owner must drop immediately");
    assert!(!should_park_released_gpu(true, true, false, false, 0, true));
    assert!(!should_park_released_gpu(true, true, false, false, 2, false), "rotated/empty pool must not park");
}

#[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
#[test]
fn reconcile_parked_hosts_tracks_live_siblings_invalid_hosts_and_pool_rotation() {
    use crate::window::ParkedGpuInfo;
    use crate::window::startup::reconcile_parked_hosts;

    struct FakeHost {
        parked: Option<(Arc<u32>, bool)>,
    }

    let info = |h: &FakeHost| {
        h.parked.as_ref().map(|(gpu, invalid)| ParkedGpuInfo {
            gpu_id: Arc::as_ptr(gpu) as usize,
            strong_count: Arc::strong_count(gpu),
            invalid: *invalid,
        })
    };
    let drop_parked = |h: &mut FakeHost| {
        h.parked = None;
    };

    // 1. Live sibling + 2 parked hosts on the same GPU: both stay parked.
    let live_gpu = Arc::new(1u32);
    let weak_gpu = Arc::downgrade(&live_gpu);
    let gpu_id = Arc::as_ptr(&live_gpu) as usize;
    let mut hosts = vec![
        Some(Box::new(FakeHost { parked: Some((Arc::clone(&live_gpu), false)) })),
        Some(Box::new(FakeHost { parked: Some((Arc::clone(&live_gpu), false)) })),
    ];
    assert_eq!(reconcile_parked_hosts(&mut hosts, Some(gpu_id), info, drop_parked), 0);
    assert!(hosts[0].as_ref().unwrap().parked.is_some());
    assert!(hosts[1].as_ref().unwrap().parked.is_some());

    // 2. Marking one parked host invalid (e.g. local terminal latch) drops ONLY that host;
    //    the healthy parked sibling stays parked while `live_gpu` is still alive.
    hosts[0].as_mut().unwrap().parked.as_mut().unwrap().1 = true;
    assert_eq!(reconcile_parked_hosts(&mut hosts, Some(gpu_id), info, drop_parked), 1);
    assert!(hosts[0].as_ref().unwrap().parked.is_none());
    assert!(hosts[1].as_ref().unwrap().parked.is_some(), "healthy sibling stays parked while live owner exists");

    // 3. Re-park host 0, then drop the last live sibling: BOTH parked hosts must drop so the GPU frees.
    hosts[0].as_mut().unwrap().parked = Some((Arc::clone(&live_gpu), false));
    drop(live_gpu);
    assert_eq!(reconcile_parked_hosts(&mut hosts, Some(gpu_id), info, drop_parked), 2);
    assert!(hosts[0].as_ref().unwrap().parked.is_none());
    assert!(hosts[1].as_ref().unwrap().parked.is_none());
    assert!(weak_gpu.upgrade().is_none(), "GPU must be freed once the last live sibling closes");

    // 4. Pool rotation to another GPU (or empty pool) drops parked hosts even if another live ref exists.
    let old_gpu = Arc::new(2u32);
    let new_gpu = Arc::new(3u32);
    let new_id = Arc::as_ptr(&new_gpu) as usize;
    let mut rotated = vec![Some(Box::new(FakeHost { parked: Some((Arc::clone(&old_gpu), false)) }))];
    assert_eq!(reconcile_parked_hosts(&mut rotated, Some(new_id), info, drop_parked), 1);
    assert!(rotated[0].as_ref().unwrap().parked.is_none(), "pool rotation must evict stale parked GPU");

    rotated[0].as_mut().unwrap().parked = Some((Arc::clone(&old_gpu), false));
    assert_eq!(reconcile_parked_hosts(&mut rotated, None, info, drop_parked), 1);
    assert!(rotated[0].as_ref().unwrap().parked.is_none(), "cleared pool must evict parked GPU");
}

#[test]
fn frame_idle_wait_polls_device_at_most_once_across_all_four_gates() {
    // 1. All four Windows post-submit gates in the same frame share one wait_indefinitely poll.
    let mut wait = FrameIdleWait::default();
    let polls = Cell::new(0u32);
    let mut gate = |lost: bool| {
        wait.wait_live(
            || {
                polls.set(polls.get() + 1);
                Ok(wgpu::PollStatus::QueueEmpty)
            },
            || lost,
        )
    };
    assert!(gate(false), "rebind commit gate");
    assert!(gate(false), "resize_sync drag exit gate");
    assert!(gate(false), "first_frame readiness gate");
    assert!(gate(false), "cloak lift gate");
    assert_eq!(polls.get(), 1, "all four sequential post-submit gates must share one wait_indefinitely poll");

    // 2. If the device flips lost after the first gate, subsequent gates fail without re-polling.
    assert!(!gate(true), "later gate must still respect gpu.is_lost()");
    assert_eq!(polls.get(), 1, "must not re-poll when device becomes lost");

    // 3. When the first poll returns PollFailed::Lost, subsequent gates short-circuit without re-polling.
    let mut failed_wait = FrameIdleWait::default();
    let mut failed_polls = 0u32;
    for _ in 0..4 {
        assert!(!failed_wait.wait_live(
            || {
                failed_polls += 1;
                Err(rune_gpu::health::PollFailed::Lost)
            },
            || false,
        ));
    }
    assert_eq!(failed_polls, 1, "failed wait_indefinitely must not re-poll in the same frame");
}

#[test]
fn evict_stale_gpu_pool_clears_matching_and_lost_entries_and_preserves_healthy_replacement() {
    if !Gpu::test_adapter_available() {
        return;
    }
    let old_gpu = Arc::new(
        Gpu::try_for_display(Gpu::wgpu_instance(), wgpu::Features::empty())
            .expect("old display wgpu device"),
    );
    let new_gpu = Arc::new(
        Gpu::try_for_display(Gpu::wgpu_instance(), wgpu::Features::empty())
            .expect("new display wgpu device"),
    );

    // 1. Pool upgrades to the evicted old_gpu (even before mark_lost): must be cleared.
    let pool = RefCell::new(Arc::downgrade(&old_gpu));
    assert!(evict_stale_gpu_pool(&pool, Some(&old_gpu)));
    assert!(pool.borrow().upgrade().is_none(), "evicting old_gpu must clear matching gpu_pool");

    // 2. Pool already rotated to healthy new_gpu: evicting old_gpu must leave new_gpu intact.
    *pool.borrow_mut() = Arc::downgrade(&new_gpu);
    assert!(!evict_stale_gpu_pool(&pool, Some(&old_gpu)));
    assert!(
        pool.borrow().upgrade().is_some_and(|g| Arc::ptr_eq(&g, &new_gpu)),
        "healthy replacement in gpu_pool must not be cleared when evicting an older GPU",
    );

    // 3. Pool holds a lost GPU with old_gpu == None: must be cleared.
    old_gpu.device.destroy();
    rune_gpu::health::poll(&old_gpu.device, wgpu::PollType::Poll).ok();
    assert!(old_gpu.is_lost());
    *pool.borrow_mut() = Arc::downgrade(&old_gpu);
    assert!(evict_stale_gpu_pool(&pool, None));
    assert!(pool.borrow().upgrade().is_none(), "lost gpu_pool entry must be cleared");

    // 4. Pool holds healthy new_gpu with old_gpu == None: preserved.
    *pool.borrow_mut() = Arc::downgrade(&new_gpu);
    assert!(!evict_stale_gpu_pool(&pool, None));
    assert!(pool.borrow().upgrade().is_some_and(|g| Arc::ptr_eq(&g, &new_gpu)));
}

#[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
#[test]
fn clear_for_park_drops_surface_textures_while_preserving_renderer_for_reopen() {
    use crate::el::{El, el};
    use crate::pixels::Pixels;
    use crate::render::{OFFSCREEN_FORMAT, Offscreen, Renderer};
    use crate::runtime::{Cx, Env, Runtime};

    let Some(gpu) = Gpu::test_headless() else { return };
    fn view(px: &Pixels, _: &mut Cx<Pixels>) -> El {
        el().size(16.0, 16.0).pixels(px)
    }
    let px = Pixels::new();
    px.set(4, 4, [20, 180, 90, 255].repeat(16));
    let mut rt = Runtime::new(px, view, (16.0, 16.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let original_key = renderer.device_key();
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (16, 16));
    renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
    // First armed frame primes without allocating; second consecutive armed frame allocates retained damage.
    renderer.arm_damage(&gpu.device, &gpu.queue, &[[0, 0, 16, 16]], [0.0; 4], (16, 16), OFFSCREEN_FORMAT, true);
    assert!(!renderer.has_retained_damage(), "first armed frame defers retained damage allocation");
    let prime_target = Offscreen::new(&gpu.device, 16, 16);
    let mut prime_enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut prime_enc, &prime_target.view, [0.0; 4]);
    assert_eq!(renderer.damage_drawn(), Ok(crate::render::KeptDraw::Whole));
    renderer.submit(&gpu.queue, prime_enc);
    renderer.arm_damage(&gpu.device, &gpu.queue, &[[0, 0, 16, 16]], [0.0; 4], (16, 16), OFFSCREEN_FORMAT, true);
    assert!(renderer.has_images());
    assert!(renderer.has_retained_damage());

    renderer.clear_for_park();
    assert!(!renderer.has_images(), "clear_for_park must drop image textures");
    assert!(!renderer.has_retained_damage(), "clear_for_park must drop retained damage texture");
    assert_eq!(renderer.device_key(), original_key, "reused renderer keeps its identity and compiled pipelines");

    // Reopening on the same format reuses the renderer cleanly without rebuilding pipelines.
    renderer.try_set_format(&gpu.device, OFFSCREEN_FORMAT).expect("same format is a no-op");
    rt.text.atlas.invalidate();
    rt.images.invalidate();
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (16, 16));
    renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
    let target = Offscreen::new(&gpu.device, 16, 16);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0; 4]);
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    let out = target.read(&gpu.device);
    for (got, want) in out[..4].iter().zip([20u8, 180, 90, 255]) {
        assert!(got.abs_diff(want) <= 1, "reopened pixel {got} != {want}");
    }
}

#[test]
fn minimized_gpu_intentional_release_is_immune_to_terminal_loss_latch_and_rearms_on_restore() {
    use std::time::Duration;
    use super::minimized_gpu::{
        MinimizedGpu, MinimizedGpuEffect, MinimizedGpuEvent, should_evict_gpu_pool, step,
    };
    use crate::gpu::fallback::GpuMode;
    use crate::machine::{Effects, Seq};
    use crate::render::loss_latch::{GpuLossPolicy, TerminalLoss};
    use crate::time::Instant;

    if !Gpu::test_adapter_available() {
        return;
    }
    let tl = TerminalLoss::new(GpuLossPolicy::Terminal, None);
    let mut seq = Seq::new();
    let mut state = MinimizedGpu::default();
    let t0 = Instant::now();
    let after = Duration::from_secs(30);

    // 1. Minimize -> deadline wake -> intentional release (sole owner).
    let gpu1 = Arc::new(
        Gpu::try_for_display(Gpu::wgpu_instance(), wgpu::Features::empty())
            .expect("initial display wgpu device"),
    );
    let pool = RefCell::new(Arc::downgrade(&gpu1));
    tl.attach_gpu(&gpu1);

    assert_eq!(
        step(&mut seq, &mut state, MinimizedGpuEvent::Minimized { now: t0, after }),
        Effects::none(),
    );
    let (attempt, due) = state.waiting().expect("waiting for minimized release");
    assert_eq!(
        step(&mut seq, &mut state, MinimizedGpuEvent::Woke { attempt, now: due, mode: GpuMode::Hardware }),
        Effects::one(MinimizedGpuEffect::Release),
    );
    assert_eq!(state, MinimizedGpu::Released { mode: GpuMode::Hardware });

    // Clean teardown detaches LossLatch before dropping the sole Arc<Gpu> and evicts gpu_pool.
    tl.prepare_clean_gpu_drop(Some(&gpu1));
    assert!(should_evict_gpu_pool(Arc::strong_count(&gpu1), gpu1.is_lost()));
    assert!(evict_stale_gpu_pool(&pool, Some(&gpu1)));
    assert!(pool.borrow().upgrade().is_none(), "unshared release must evict gpu_pool");
    drop(gpu1);
    assert!(!tl.is_failed(), "intentional minimized GPU drop must never trip TerminalLoss");

    // 2. Restore reattaches in remembered Hardware mode and re-arms TerminalLoss.
    assert_eq!(
        step(&mut seq, &mut state, MinimizedGpuEvent::Restored),
        Effects::one(MinimizedGpuEffect::Reattach(GpuMode::Hardware)),
    );
    let gpu2 = Arc::new(
        Gpu::try_for_display(Gpu::wgpu_instance(), wgpu::Features::empty())
            .expect("restored display wgpu device"),
    );
    tl.attach_gpu(&gpu2);
    *pool.borrow_mut() = Arc::downgrade(&gpu2);
    assert_eq!(step(&mut seq, &mut state, MinimizedGpuEvent::Reattached), Effects::none());
    assert_eq!(state, MinimizedGpu::Kept);
    assert!(!tl.is_failed());

    // 3. A genuine device loss after restore must still trip the re-armed TerminalLoss.
    gpu2.device.destroy();
    rune_gpu::health::poll(&gpu2.device, wgpu::PollType::Poll).ok();
    assert!(tl.is_failed(), "re-armed TerminalLoss must still catch genuine loss after restore");
}

#[test]
fn minimized_gpu_shared_release_preserves_sibling_pool_and_terminal_detection() {
    use super::minimized_gpu::should_evict_gpu_pool;
    use crate::render::loss_latch::{GpuLossPolicy, TerminalLoss};

    if !Gpu::test_adapter_available() {
        return;
    }
    let gpu_b = Arc::new(
        Gpu::try_for_display(Gpu::wgpu_instance(), wgpu::Features::empty())
            .expect("shared display wgpu device"),
    );
    let gpu_a = Arc::clone(&gpu_b);
    let pool = RefCell::new(Arc::downgrade(&gpu_b));

    let tl_a = TerminalLoss::new(GpuLossPolicy::Terminal, None);
    let tl_b = TerminalLoss::new(GpuLossPolicy::Terminal, None);
    tl_a.attach_gpu(&gpu_a);
    tl_b.attach_gpu(&gpu_b);

    // Minimized Window A releases while Window B still owns the shared healthy Gpu.
    assert!(!should_evict_gpu_pool(Arc::strong_count(&gpu_a), gpu_a.is_lost()));
    tl_a.prepare_clean_gpu_drop(Some(&gpu_a));
    drop(gpu_a);
    assert!(!tl_a.is_failed());
    assert!(!tl_b.is_failed());
    assert!(
        pool.borrow().upgrade().is_some_and(|g| Arc::ptr_eq(&g, &gpu_b)),
        "shared release must preserve gpu_pool for live siblings",
    );

    // A later genuine loss on the shared Gpu still latches live sibling Window B.
    gpu_b.device.destroy();
    rune_gpu::health::poll(&gpu_b.device, wgpu::PollType::Poll).ok();
    assert!(!tl_a.is_failed(), "detached minimized window must stay unlatched");
    assert!(tl_b.is_failed(), "live sibling must still catch real device loss");
}

#[test]
fn minimized_gpu_repeated_cycles_never_charge_surface_retries_or_trigger_software_fallback() {
    use std::time::Duration;
    use super::minimized_gpu::{MinimizedGpu, MinimizedGpuEffect, MinimizedGpuEvent, step};
    use crate::gpu::fallback::{GpuMode, Policy};
    use crate::machine::{Effects, Seq};
    use crate::time::Instant;
    use crate::window::surface::{SurfaceRetries, SurfaceStep};

    let mut seq = Seq::new();
    let mut state = MinimizedGpu::default();
    let mut retries = SurfaceRetries::for_mode(GpuMode::Hardware);
    let mut now = Instant::now();
    let after = Duration::from_secs(10);

    // 10 intentional minimize -> release -> restore cycles (> SURFACE_TRIES = 3) must record 0 losses.
    for _ in 0..10 {
        assert_eq!(
            step(&mut seq, &mut state, MinimizedGpuEvent::Minimized { now, after }),
            Effects::none(),
        );
        let (attempt, due) = state.waiting().expect("waiting");
        now = due;
        let mode = retries.mode().unwrap_or(GpuMode::Hardware);
        assert_eq!(
            step(&mut seq, &mut state, MinimizedGpuEvent::Woke { attempt, now, mode }),
            Effects::one(MinimizedGpuEffect::Release),
        );
        assert_eq!(
            step(&mut seq, &mut state, MinimizedGpuEvent::Restored),
            Effects::one(MinimizedGpuEffect::Reattach(GpuMode::Hardware)),
        );
        assert_eq!(step(&mut seq, &mut state, MinimizedGpuEvent::Reattached), Effects::none());
        assert_eq!(retries.failures(now), 0, "intentional minimize release must never burn loss strikes");
        assert_eq!(retries.mode(), Some(GpuMode::Hardware));
        now += Duration::from_secs(1);
    }

    // First real loss afterward still gets Hardware recovery without premature software fallback.
    assert_eq!(
        retries.attempt(now, Policy::Automatic, true),
        SurfaceStep::Replace { mode: GpuMode::Hardware, switched_to_software: false },
    );
}
