//! `prewarm_gpu` ordering and macOS Metal prewarm tests.

#[test]
fn prewarm_gpu_on_chooses_before_it_starts() {
    let log = std::cell::RefCell::new(Vec::new());
    super::device::choose_then_start(crate::GpuBackend::Metal, |b| log.borrow_mut().push(format!("choose {b:?}")), || log.borrow_mut().push("start".into()));
    assert_eq!(*log.borrow(), ["choose Metal", "start"]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn macos_prewarm_guard_skips_when_cpu_only_or_no_metal_device() {
    use crate::CpuFirst;
    use crate::gpu::fallback::Policy;

    let mut probes = 0usize;
    // RUNE_CPU_FIRST=only skips without probing Metal.
    assert!(super::device::should_skip_macos_prewarm(CpuFirst::Auto, Some("only"), Policy::Automatic, || { probes += 1; true }));
    assert!(super::device::should_skip_macos_prewarm(CpuFirst::Auto, Some("only"), Policy::Pinned, || { probes += 1; true }));
    // Builder CpuFirst::Only also skips without probing Metal.
    assert!(super::device::should_skip_macos_prewarm(CpuFirst::Only, None, Policy::Automatic, || { probes += 1; true }));
    assert!(super::device::should_skip_macos_prewarm(CpuFirst::Only, None, Policy::Pinned, || { probes += 1; true }));
    assert_eq!(probes, 0);

    // RUNE_CPU_FIRST=off and builder CpuFirst::Off never skip and do not probe Metal.
    assert!(!super::device::should_skip_macos_prewarm(CpuFirst::Auto, Some("off"), Policy::Automatic, || { probes += 1; false }));
    assert!(!super::device::should_skip_macos_prewarm(CpuFirst::Auto, Some("0"), Policy::Automatic, || { probes += 1; false }));
    assert!(!super::device::should_skip_macos_prewarm(CpuFirst::Off, None, Policy::Automatic, || { probes += 1; false }));
    assert!(!super::device::should_skip_macos_prewarm(CpuFirst::Only, Some("off"), Policy::Automatic, || { probes += 1; false }));
    assert_eq!(probes, 0);

    // Auto + Pinned never skips and does not probe Metal.
    assert!(!super::device::should_skip_macos_prewarm(CpuFirst::Auto, None, Policy::Pinned, || { probes += 1; false }));
    assert_eq!(probes, 0);

    // Auto / Gpu + Automatic (and RUNE_CPU_FIRST=auto/gpu overriding CpuFirst::Only) probes Metal.
    assert!(super::device::should_skip_macos_prewarm(CpuFirst::Auto, None, Policy::Automatic, || { probes += 1; false }));
    assert!(!super::device::should_skip_macos_prewarm(CpuFirst::Auto, Some("auto"), Policy::Automatic, || { probes += 1; true }));
    assert!(super::device::should_skip_macos_prewarm(CpuFirst::Only, Some("auto"), Policy::Automatic, || { probes += 1; false }));
    assert!(!super::device::should_skip_macos_prewarm(CpuFirst::Only, Some("auto"), Policy::Automatic, || { probes += 1; true }));
    assert!(!super::device::should_skip_macos_prewarm(CpuFirst::Gpu, None, Policy::Automatic, || { probes += 1; true }));
    assert!(super::device::should_skip_macos_prewarm(CpuFirst::Gpu, None, Policy::Automatic, || { probes += 1; false }));
    assert!(!super::device::should_skip_macos_prewarm(CpuFirst::Only, Some("gpu"), Policy::Automatic, || { probes += 1; true }));
    assert!(!super::device::should_skip_macos_prewarm(CpuFirst::Only, Some("prefer-gpu"), Policy::Automatic, || { probes += 1; true }));
    assert_eq!(probes, 8);
}

static PREWARM_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Serializes tests that touch the process-global GPU prewarm / warm-up slot and resets it to an
/// idle state on entry and exit (recovering cleanly even if an earlier test panicked).
pub(crate) struct PrewarmTestGuard {
    _guard: std::sync::MutexGuard<'static, ()>,
}

impl Drop for PrewarmTestGuard {
    fn drop(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = crate::shutdown_gpu();
            super::device::reopen_prewarm();
        }
    }
}

pub(crate) fn lock_prewarm_for_test() -> PrewarmTestGuard {
    let guard = PREWARM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = crate::shutdown_gpu();
        super::device::reopen_prewarm();
    }
    PrewarmTestGuard { _guard: guard }
}

#[test]
fn shutdown_gpu_drains_cleanly_when_idle() {
    let _prewarm = lock_prewarm_for_test();
    assert!(crate::shutdown_gpu(), "idle GPU warm-up slot drains immediately");
    #[cfg(not(target_arch = "wasm32"))]
    super::device::reopen_prewarm();
}

/// `prewarm_gpu` and how a window picks it up, on a bare Metal layer (no window server needed).
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use super::super::{Gpu, Renderer};
    use rune_objc::Retained;
    use rune_objc::quartz_core::CAMetalLayer;

    fn layer() -> Retained<CAMetalLayer> {
        CAMetalLayer::new()
    }

    fn surface<'w>(
        instance: &rune_gpu::Instance,
        layer: &Retained<CAMetalLayer>,
    ) -> Result<rune_gpu::Surface<'w>, String> {
        // SAFETY: the layer outlives the surface in each test.
        unsafe { crate::gpu::create_metal_surface_from_layer(instance, layer.as_ptr().cast()) }
    }

    /// The window gets the thread's device and its compiled pipeline, once, in the Mac window format.
    #[test]
    fn a_window_takes_the_prewarmed_gpu_and_renderer_once() {
        let _prewarm = super::lock_prewarm_for_test();
        let (sent, handed) = std::sync::mpsc::channel();
        crate::prewarm_gpu_with(move |gpu| sent.send(gpu).unwrap());
        crate::prewarm_gpu();
        let layer = layer();
        let (gpu, _surface, renderer) = match Gpu::for_surface_setup(
            rune_gpu::Features::empty(),
            false,
            |i| surface(i, &layer),
            |_, _, r| Ok(r),
        ) {
            Ok(taken) => taken,
            Err(error) => return eprintln!("skipped: {}", error.message),
        };
        let Some(renderer) = renderer else { return eprintln!("skipped: no GPU for the prewarm thread") };
        // Rune's Metal backend loads its metallib without advertising passthrough.
        #[cfg(feature = "metal-backend")]
        let native = crate::gpu::metal::raw_device(&gpu.device).is_some();
        #[cfg(not(feature = "metal-backend"))]
        let native = false;
        assert!(native);
        assert_eq!(renderer.format, rune_gpu::TextureFormat::Bgra8Unorm);
        // `prewarm_gpu_with` handed over the device the window took, before its first frame.
        let handle = handed.recv_timeout(std::time::Duration::from_secs(30)).expect("the prewarmed device's handle");
        assert_eq!(handle.key(), renderer.device_key(), "the key of the window's frames");
        assert_eq!(handle.with(|device, _| device.adapter_info()), Some(gpu.device.adapter_info()));
        drop((renderer, gpu));
        assert!(handle.is_lost(), "the handle lets go with the window's GPU");
        let (_, _surface, again) = Gpu::for_surface_setup(
            rune_gpu::Features::empty(),
            false,
            |i| surface(i, &layer),
            |_, _, r| Ok(r),
        ).expect("a second GPU");
        assert!(again.is_none(), "the prewarmed GPU goes to one window");

        // A slot that already took or discarded a GPU ignores a later `start`, so a late
        // `prewarm_gpu()` call cannot leave an unclaimed GPU in memory.
        let taken = super::super::prewarm::Slot::new();
        assert!(taken.take().is_none());
        taken.start_for(crate::CpuFirst::Auto);
        assert!(taken.take().is_none());

        let discarded = super::super::prewarm::Slot::new();
        discarded.start_for(crate::CpuFirst::Auto);
        discarded.discard();
        assert!(discarded.take().is_none());
        discarded.start_for(crate::CpuFirst::Auto);
        assert!(discarded.take().is_none());

        // `restart` replaces a working thread and leaves an idle or finished slot alone.
        let restarted = super::super::prewarm::Slot::new();
        restarted.restart();
        restarted.start_for(crate::CpuFirst::Auto);
        restarted.restart();
        assert!(restarted.take().is_some(), "the new thread's GPU");
        restarted.restart();
        assert!(restarted.take().is_none(), "a taken slot stays taken");
    }

    /// A prewarmed device without a feature the window wants (and the adapter has) is replaced on
    /// the same instance, with the surface made once: a second surface would add a second layer.
    #[test]
    fn a_prewarmed_gpu_missing_wanted_features_is_redone_on_its_instance() {
        let Some(early) = Gpu::test_headless() else { return };
        let plain = rune_gpu::Features::FLOAT32_FILTERABLE | rune_gpu::Features::DEPTH32FLOAT_STENCIL8 | rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM;
        let missing = (early.adapter.features() - early.device.features()) & plain;
        let Some(wanted) = missing.iter().next() else { return eprintln!("skipped: the adapter has none of the test's features") };
        let renderer = Renderer::new(&early.device, rune_gpu::TextureFormat::Bgra8UnormSrgb);
        let layer = layer();
        let mut made = 0;
        let (gpu, _surface, renderer) = Gpu::for_surface_setup_from(
            Some((early, renderer)),
            wanted,
            false,
            |i| { made += 1; surface(i, &layer) },
            |_, _, r| Ok(r),
        )
        .expect("a GPU with the wanted feature");
        assert_eq!(made, 1);
        assert!(renderer.is_none(), "the prewarmed renderer belongs to the dropped device");
        assert!(gpu.device.features().contains(wanted));

        let Some(early) = Gpu::test_headless() else { return };
        let renderer = Renderer::new(&early.device, rune_gpu::TextureFormat::Bgra8UnormSrgb);
        let (_, _surface, kept) = Gpu::for_surface_setup_from(
            Some((early, renderer)),
            rune_gpu::Features::empty(),
            false,
            |i| surface(i, &layer),
            |_, _, r| Ok(r),
        ).expect("a GPU");
        assert!(kept.is_some(), "a suitable prewarmed device keeps its renderer");
    }

    /// A compositor wanting a feature the native Metal backend lacks gets wgpu's device, when
    /// Metal is only the default, with the prewarmed native GPU dropped before any surface.
    #[cfg(feature = "metal-backend")]
    #[test]
    fn a_compositor_wanting_what_the_native_backend_lacks_draws_with_wgpu() {
        if !crate::gpu::metal::enabled()
            || std::env::var_os("RUNE_GPU_BACKEND").is_some()
            || !crate::gpu::backend::wgpu_for(rune_gpu::Features::POLYGON_MODE_LINE)
        {
            return eprintln!("skipped: the native backend isn't falling back to wgpu here");
        }
        let Some(early) = Gpu::test_headless() else { return };
        assert!(crate::gpu::metal::raw_device(&early.device).is_some());
        let renderer = Renderer::new(&early.device, rune_gpu::TextureFormat::Bgra8UnormSrgb);
        let layer = layer();
        let mut made = 0;
        let wanted = rune_gpu::Features::POLYGON_MODE_LINE;
        let (gpu, _surface, renderer) = Gpu::for_surface_setup_from(
            Some((early, renderer)),
            wanted,
            false,
            |i| { made += 1; surface(i, &layer) },
            |_, _, r| Ok(r),
        )
        .expect("a wgpu GPU");
        assert_eq!(made, 1);
        assert!(renderer.is_none());
        assert!(crate::gpu::metal::raw_device(&gpu.device).is_none(), "wgpu's device");
        assert!(gpu.device.features().contains(wanted));
        let described = crate::gpu::backend::describe(&gpu.device);
        assert!(described.starts_with("wgpu Metal on ") && described.contains("which Rune's Metal backend lacks"), "{described}");
        assert!(crate::gpu::backend::describe(&Gpu::headless().device).ends_with("(the default)"));
        assert!(!crate::gpu::backend::serves(&Gpu::headless().device, wanted));
        assert!(crate::gpu::backend::serves(&Gpu::headless().device, rune_gpu::Features::TIMESTAMP_QUERY));
    }

    /// A compositor wanting immediates keeps the native backend and the prewarmed device, which
    /// has them whether or not anything asked, with the adapter's immediate size.
    #[cfg(feature = "metal-backend")]
    #[test]
    fn a_compositor_wanting_immediates_keeps_the_native_backend_and_the_prewarmed_gpu() {
        if !crate::gpu::metal::enabled() || std::env::var_os("RUNE_GPU_BACKEND").is_some() {
            return eprintln!("skipped: the native backend isn't the default here");
        }
        let Some(early) = Gpu::test_headless() else { return };
        let renderer = Renderer::new(&early.device, rune_gpu::TextureFormat::Bgra8UnormSrgb);
        let layer = layer();
        let wanted = rune_gpu::Features::IMMEDIATES;
        let (gpu, _surface, kept) = Gpu::for_surface_setup_from(
            Some((early, renderer)),
            wanted,
            false,
            |i| surface(i, &layer),
            |_, _, r| Ok(r),
        ).expect("a GPU");
        assert!(kept.is_some(), "the prewarmed renderer");
        assert!(crate::gpu::metal::raw_device(&gpu.device).is_some(), "the native backend's device");
        assert!(gpu.device.features().contains(wanted));
        assert_eq!(gpu.device.limits().max_immediate_size, 4096);
        let described = crate::gpu::backend::describe(&gpu.device);
        assert!(described.starts_with("Rune's Metal backend on ") && described.ends_with("(the default)"), "{described}");
    }

    /// What `prewarm_gpu_with` asks for runs once a device is made, or at once after; a later
    /// device's handle replaces the earlier one.
    #[test]
    fn prepares_run_with_the_latest_prewarmed_device() {
        use crate::compose::{DeviceKey, GpuHandle};
        use std::sync::{Arc, Weak, atomic::AtomicBool, mpsc};
        let handle = || GpuHandle::new(Weak::new(), Arc::new(AtomicBool::new(false)), DeviceKey::next());
        let prepared = super::super::prewarm::Prepared::new();
        let generation = prepared.begin();
        let (sent, got) = mpsc::channel::<DeviceKey>();
        let wait = std::time::Duration::from_secs(5);
        let early = sent.clone();
        prepared.add(Box::new(move |gpu| early.send(gpu.key()).unwrap()));
        assert!(got.try_recv().is_err(), "waits for a device");
        let first = handle();
        prepared.made(generation, first.clone());
        assert_eq!(got.recv_timeout(wait).unwrap(), first.key());
        let late = sent.clone();
        prepared.add(Box::new(move |gpu| late.send(gpu.key()).unwrap()));
        assert_eq!(got.recv_timeout(wait).unwrap(), first.key(), "runs at once once one exists");
        let second = handle();
        prepared.made(generation, second.clone());
        prepared.add(Box::new(move |gpu| sent.send(gpu.key()).unwrap()));
        assert_eq!(got.recv_timeout(wait).unwrap(), second.key(), "with the latest device");
    }

    /// A new or discarded prewarm forgets the last handle, a superseded thread's handle is
    /// ignored, and what waits on a prewarm that fails or is cancelled is dropped unrun.
    #[test]
    fn prepares_wait_for_the_current_prewarm_and_drop_when_it_fails() {
        use crate::compose::{DeviceKey, GpuHandle};
        use std::sync::{Arc, Weak, atomic::AtomicBool, mpsc};
        let handle = || GpuHandle::new(Weak::new(), Arc::new(AtomicBool::new(false)), DeviceKey::next());
        let prepared = super::super::prewarm::Prepared::new();
        let wait = std::time::Duration::from_secs(5);
        let old = prepared.begin();
        prepared.made(old, handle());
        // Another backend's prewarm starts: the first one's handle is forgotten.
        let new = prepared.begin();
        let (sent, got) = mpsc::channel::<DeviceKey>();
        let early = sent.clone();
        prepared.add(Box::new(move |gpu| early.send(gpu.key()).unwrap()));
        assert!(got.try_recv().is_err(), "waits for the new prewarm, not the forgotten handle");
        prepared.made(old, handle());
        assert!(got.try_recv().is_err(), "a superseded thread's handle is ignored");
        let current = handle();
        prepared.made(new, current.clone());
        assert_eq!(got.recv_timeout(wait).unwrap(), current.key());
        // A prewarm that fails, or is cancelled, drops what waits on it.
        let failing = prepared.begin();
        prepared.add(Box::new(move |gpu| sent.send(gpu.key()).unwrap()));
        prepared.failed(failing);
        assert_eq!(got.recv_timeout(wait), Err(mpsc::RecvTimeoutError::Disconnected), "dropped unrun");
        let (sent, got) = mpsc::channel::<DeviceKey>();
        prepared.add(Box::new(move |gpu| sent.send(gpu.key()).unwrap()));
        prepared.forget(true);
        assert_eq!(got.recv_timeout(wait), Err(mpsc::RecvTimeoutError::Disconnected));
    }

    /// Dropping an unclaimed `Prewarmed` cancels and joins `WarmRenderer::pinned_building`
    /// before `Gpu` (`DevicePipelineGuard`, `wgpu::Device`) tears down.
    #[test]
    fn prewarmed_drop_joins_pinned_state_before_dropping_gpu() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        };
        let Some(gpu) = Gpu::test_headless() else { return };
        let device = gpu.device.clone();
        let had_cache = super::super::pipelines::cache::is_registered(&device);
        let lease_after = Arc::downgrade(&gpu.lease);
        let lease_worker = Arc::downgrade(&gpu.lease);
        let device_worker = gpu.device.clone();

        let Ok(mut renderer) = Renderer::try_new_warm(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm) else {
            return;
        };
        let (entered_tx, entered_rx) = mpsc::channel();
        let gpu_alive_on_cancel = Arc::new(AtomicBool::new(false));
        let cache_alive_on_cancel = Arc::new(AtomicBool::new(false));
        let alive_flag = Arc::clone(&gpu_alive_on_cancel);
        let cache_flag = Arc::clone(&cache_alive_on_cancel);

        assert!(renderer.pinned_building.spawn(rune_gpu::TextureFormat::Bgra8Unorm, move |cancel, _sent| {
            entered_tx.send(()).ok();
            while !cancel.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            alive_flag.store(lease_worker.strong_count() > 0, Ordering::Release);
            cache_flag.store(
                !had_cache || super::super::pipelines::cache::is_registered(&device_worker),
                Ordering::Release,
            );
        }));
        entered_rx.recv().expect("pinned worker entered");

        let prewarmed = super::super::prewarm::Prewarmed { renderer, gpu };
        drop(prewarmed);

        assert!(
            gpu_alive_on_cancel.load(Ordering::Acquire),
            "Prewarmed drop must cancel and join PinnedState before dropping Gpu",
        );
        assert!(
            cache_alive_on_cancel.load(Ordering::Acquire),
            "Prewarmed drop must keep DevicePipelineGuard registered until PinnedState joins",
        );
        assert_eq!(lease_after.strong_count(), 0, "Gpu must drop after WarmRenderer");
        assert!(
            !super::super::pipelines::cache::is_registered(&device),
            "DevicePipelineGuard must evict after Prewarmed drops",
        );
    }

    #[cfg(feature = "cpu-boot")]
    #[test]
    fn start_for_skips_spawning_synchronously_for_cpu_only() {
        use crate::CpuFirst;
        use crate::gpu::fallback::Policy;
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

        let probes = Arc::new(AtomicUsize::new(0));
        let cases = [
            (CpuFirst::Only, None, Policy::Automatic),
            (CpuFirst::Only, None, Policy::Pinned),
            (CpuFirst::Auto, Some("only"), Policy::Automatic),
            (CpuFirst::Auto, Some("only"), Policy::Pinned),
        ];
        for (mode, env, policy) in cases {
            let slot = super::super::prewarm::Slot::new();
            let probes_ref = Arc::clone(&probes);
            slot.start_for_with(
                mode,
                || (env.map(str::to_owned), policy),
                move |_| {
                    probes_ref.fetch_add(1, Ordering::AcqRel);
                    true
                },
            );
            assert!(
                slot.is_done(),
                "expected synchronous Done without spawning for {mode:?} {env:?} {policy:?}",
            );
            // A repeat call on a Done slot must not re-read config or re-probe.
            let probes_again = Arc::clone(&probes);
            slot.start_for_with(
                CpuFirst::Auto,
                || panic!("Done slot must not re-read config"),
                move |_| {
                    probes_again.fetch_add(1, Ordering::AcqRel);
                    true
                },
            );
            assert!(slot.take().is_none());
        }
        assert_eq!(probes.load(Ordering::Acquire), 0);
    }

    #[cfg(feature = "cpu-boot")]
    #[test]
    fn start_for_probes_off_thread_fails_cleanly_and_skips_reprobe() {
        use crate::CpuFirst;
        use crate::compose::DeviceKey;
        use crate::gpu::fallback::Policy;
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}, mpsc};

        let _prewarm = super::lock_prewarm_for_test();
        let wait = std::time::Duration::from_secs(5);
        let probes = Arc::new(AtomicUsize::new(0));
        let probes_worker = Arc::clone(&probes);
        let probes_running = Arc::clone(&probes);
        let probes_done = Arc::clone(&probes);

        let (entered_tx, entered_rx) = mpsc::channel();
        let (gate_tx, gate_rx) = mpsc::channel();
        let (prep_tx, prep_rx) = mpsc::channel::<DeviceKey>();
        super::super::prewarm::prepare(Box::new(move |gpu| {
            prep_tx.send(gpu.key()).ok();
        }));

        let caller = std::thread::current().id();
        super::super::prewarm::start_global_for_with(
            CpuFirst::Auto,
            None,
            Policy::Automatic,
            move |resolved| {
                assert_eq!(resolved, CpuFirst::Auto);
                probes_worker.fetch_add(1, Ordering::AcqRel);
                entered_tx.send(std::thread::current().id()).ok();
                gate_rx.recv_timeout(wait).ok();
                false
            },
        );

        let worker = entered_rx.recv_timeout(wait).expect("Metal probe runs on worker thread");
        assert_ne!(worker, caller, "Metal probe must run off the caller thread");
        assert_eq!(probes.load(Ordering::Acquire), 1);

        // A second prewarm call while Running returns immediately without re-probing.
        super::super::device::prewarm_gpu_for(CpuFirst::Auto);
        super::super::prewarm::start_global_for_with(
            CpuFirst::Auto,
            None,
            Policy::Automatic,
            move |_| {
                probes_running.fetch_add(1, Ordering::AcqRel);
                true
            },
        );
        assert_eq!(probes.load(Ordering::Acquire), 1);

        gate_tx.send(()).ok();
        assert_eq!(
            prep_rx.recv_timeout(wait),
            Err(mpsc::RecvTimeoutError::Disconnected),
            "off-thread skip calls failed() and drops waiting prepare callbacks",
        );
        assert!(super::super::prewarm::take().is_none(), "take() returns None without hanging");

        // Starting again after Done also does not re-probe.
        super::super::prewarm::start_global_for_with(
            CpuFirst::Auto,
            None,
            Policy::Automatic,
            move |_| {
                probes_done.fetch_add(1, Ordering::AcqRel);
                true
            },
        );
        assert_eq!(probes.load(Ordering::Acquire), 1);
        assert!(crate::shutdown_gpu(), "skipped prewarm worker drains cleanly");
    }

    #[test]
    fn probe_cached_metal_device_memoizes_and_respects_unavailable() {
        use crate::platform::macos::surface::probe_cached_metal_device;
        use std::sync::atomic::{AtomicBool, Ordering};

        let slot = AtomicBool::new(false);
        let mut probes = 0usize;
        // Absence is not cached so a newly attached GPU (e.g. an Intel Mac eGPU) is detected.
        assert!(!probe_cached_metal_device(&slot, false, || { probes += 1; false }));
        assert!(!slot.load(Ordering::Acquire));
        assert_eq!(probes, 1);

        // Unavailable bypass skips probing and leaves the slot unset.
        assert!(!probe_cached_metal_device(&slot, true, || { probes += 1; true }));
        assert!(!slot.load(Ordering::Acquire), "unavailable bypass leaves slot unset");
        assert_eq!(probes, 1);

        // Once a probe observes a device, the positive result is cached lock-free.
        assert!(probe_cached_metal_device(&slot, false, || { probes += 1; true }));
        assert!(slot.load(Ordering::Acquire));
        assert_eq!(probes, 2);
        assert!(probe_cached_metal_device(&slot, false, || { probes += 1; false }));
        assert_eq!(probes, 2);

        // Unavailable bypass returns false without re-probing or clearing the cached positive.
        assert!(!probe_cached_metal_device(&slot, true, || { probes += 1; true }));
        assert!(slot.load(Ordering::Acquire));
        assert_eq!(probes, 2);
    }
}
