//! Uncaptured GPU error policy tests across direct, prewarmed, adopted, and headless devices.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}};
use super::super::{Gpu, OFFSCREEN_FORMAT, Renderer};

fn trigger_validation_error(device: &rune_gpu::Device) -> std::thread::Result<()> {
    trigger_validation_error_labeled(device, "uncaptured-error-policy-probe")
}

fn trigger_validation_error_labeled(device: &rune_gpu::Device, label: &str) -> std::thread::Result<()> {
    catch_unwind(AssertUnwindSafe(|| {
        drop(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some(label),
            size: 4,
            usage: rune_gpu::BufferUsages::empty(),
            mapped_at_creation: false,
        }));
    }))
}

#[test]
fn surface_error_policy_is_tracked_without_suppressing_test_panics() {
    if !Gpu::test_adapter_available() { return; }
    let headless = Gpu::try_new(Gpu::wgpu_instance(), None).expect("headless wgpu device");
    assert!(!headless.has_surface_error_policy());

    let display = Gpu::try_for_display(Gpu::wgpu_instance(), rune_gpu::Features::empty())
        .expect("display wgpu device");
    assert!(display.has_surface_error_policy());
    // Under plain `cargo test`, Rune keeps wgpu's default validation panic active.
    assert!(
        trigger_validation_error(&display.device).is_err(),
        "default test runs must keep wgpu's validation panic",
    );
}

#[test]
#[ignore]
fn surface_error_policy_child() {
    super::enable_uncaptured_logging_for_test();

    // 1. Headless devices keep wgpu's default validation panic.
    let headless = Gpu::try_new(Gpu::wgpu_instance(), None).expect("headless wgpu device");
    assert!(!headless.has_surface_error_policy());
    assert!(
        trigger_validation_error(&headless.device).is_err(),
        "headless wgpu device must panic on uncaptured validation errors",
    );

    // 2. Display / prewarmed devices (warm.rs on Windows/Linux, prewarm.rs on macOS,
    //    embed::LayerHost) get the surface error policy at creation and do not panic.
    let display = Gpu::try_for_display(Gpu::wgpu_instance(), rune_gpu::Features::empty())
        .expect("display wgpu device");
    assert!(display.has_surface_error_policy());
    assert!(
        trigger_validation_error(&display.device).is_ok(),
        "display/prewarmed wgpu device must log uncaptured validation errors without panicking",
    );

    // Calling install_surface_error_policy again on a device that already has it is a no-op
    // and must not overwrite a handler installed later.
    let display_seen = Arc::new(AtomicUsize::new(0));
    let display_seen_cb = Arc::clone(&display_seen);
    display.device.on_uncaptured_error(Arc::new(move |_| {
        display_seen_cb.fetch_add(1, Ordering::SeqCst);
    }));
    display.install_surface_error_policy();
    assert!(trigger_validation_error(&display.device).is_ok());
    assert_eq!(
        display_seen.load(Ordering::SeqCst),
        1,
        "repeat install_surface_error_policy must not reinstall or overwrite the handler",
    );

    // 3. Adopting a device created without a surface installs the policy once.
    let adopted = Gpu::try_new(Gpu::wgpu_instance(), None).expect("unadopted wgpu device");
    assert!(!adopted.has_surface_error_policy());
    adopted.install_surface_error_policy();
    assert!(adopted.has_surface_error_policy());
    assert!(
        trigger_validation_error(&adopted.device).is_ok(),
        "adopted device must log uncaptured validation errors without panicking",
    );
    let adopted_seen = Arc::new(AtomicUsize::new(0));
    let adopted_seen_cb = Arc::clone(&adopted_seen);
    adopted.device.on_uncaptured_error(Arc::new(move |_| {
        adopted_seen_cb.fetch_add(1, Ordering::SeqCst);
    }));
    adopted.install_surface_error_policy();
    assert!(trigger_validation_error(&adopted.device).is_ok());
    assert_eq!(
        adopted_seen.load(Ordering::SeqCst),
        1,
        "second adoption call must be a no-op",
    );

    // 4. Gpu::from_device (external surface device) installs the policy at construction.
    let instance = Gpu::wgpu_instance();
    let adapter = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
        .expect("wgpu adapter");
    let (device, queue) = rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
        .expect("wgpu device");
    let external = Gpu::from_device(instance, adapter, device, queue);
    assert!(external.has_surface_error_policy());
    assert!(
        trigger_validation_error(&external.device).is_ok(),
        "Gpu::from_device must log uncaptured validation errors without panicking",
    );
}

#[test]
fn surface_error_policy_matches_across_direct_prewarm_adopted_and_headless_devices() {
    if !Gpu::test_adapter_available() { return; }
    let exe = std::env::current_exe().expect("test binary path");
    let output = std::process::Command::new(&exe)
        .args([
            "--exact",
            "render::gpu_loss::tests::surface_error_policy_child",
            "--ignored",
            "--nocapture",
        ])
        .output()
        .expect("spawn child test");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "child test failed: status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
    );
    assert!(
        stderr.contains("rune: a GPU error went uncaptured"),
        "expected uncaptured error log in stderr, got:\n{stderr}",
    );
}

#[test]
#[ignore]
fn restore_device_callbacks_surface_and_headless_child() {
    super::enable_uncaptured_logging_for_test();

    // 1. Surface device: restore re-installs both device-lost and bounded deduplicated
    //    uncaptured-error logging, preserving Printed deduplication across the restore.
    let surface = Gpu::try_for_display(Gpu::wgpu_instance(), rune_gpu::Features::empty())
        .expect("display wgpu device");
    let mut surface_renderer = Renderer::new(&surface.device, OFFSCREEN_FORMAT);
    surface_renderer.attach_gpu(&surface);
    assert!(surface.has_surface_error_policy());

    // Log probe-a once before foreign code overwrites the callbacks.
    assert!(trigger_validation_error_labeled(&surface.device, "restore-dedup-probe-a").is_ok());

    let foreign_lost = Arc::new(AtomicBool::new(false));
    let foreign_lost_cb = Arc::clone(&foreign_lost);
    surface.device.set_device_lost_callback(move |_, _| {
        foreign_lost_cb.store(true, Ordering::SeqCst);
    });
    let foreign_errors = Arc::new(AtomicUsize::new(0));
    let foreign_errors_cb = Arc::clone(&foreign_errors);
    surface.device.on_uncaptured_error(Arc::new(move |_| {
        foreign_errors_cb.fetch_add(1, Ordering::SeqCst);
    }));

    // Confirm the foreign error handler took over the single slot before restoration.
    assert!(trigger_validation_error_labeled(&surface.device, "restore-foreign-only").is_ok());
    assert_eq!(foreign_errors.load(Ordering::SeqCst), 1);

    // Restore Rune's callbacks through Renderer (the path Frame::restore_device_callbacks uses).
    surface_renderer.restore_device_callbacks(&surface.device);

    // Re-triggering probe-a must not panic, must not hit the foreign callback, and must be
    // deduplicated by the shared Printed log (parent asserts count == 1).
    assert!(trigger_validation_error_labeled(&surface.device, "restore-dedup-probe-a").is_ok());
    // A distinct error probe-b must be logged once by the restored Rune handler without panicking.
    assert!(trigger_validation_error_labeled(&surface.device, "restore-dedup-probe-b").is_ok());
    assert_eq!(
        foreign_errors.load(Ordering::SeqCst),
        1,
        "foreign uncaptured-error callback must not run after restore_device_callbacks",
    );

    surface.device.destroy();
    rune_gpu::health::poll(&surface.device, rune_gpu::PollType::Poll).ok();
    assert!(surface.is_lost(), "surface Gpu::is_lost must flip after restore + destroy");
    assert!(
        !foreign_lost.load(Ordering::SeqCst),
        "foreign device-lost callback must not run after restore_device_callbacks",
    );

    // 2. Headless device (draws_surfaces == false): restore re-installs device-lost but keeps
    //    wgpu's default validation panic intact.
    let headless = Gpu::try_new(Gpu::wgpu_instance(), None).expect("headless wgpu device");
    let mut headless_renderer = Renderer::new(&headless.device, OFFSCREEN_FORMAT);
    headless_renderer.attach_gpu(&headless);
    assert!(!headless.has_surface_error_policy());

    let headless_foreign_lost = Arc::new(AtomicBool::new(false));
    let headless_foreign_lost_cb = Arc::clone(&headless_foreign_lost);
    headless.device.set_device_lost_callback(move |_, _| {
        headless_foreign_lost_cb.store(true, Ordering::SeqCst);
    });
    headless_renderer.restore_device_callbacks(&headless.device);
    assert!(
        trigger_validation_error_labeled(&headless.device, "restore-headless-panic").is_err(),
        "headless device must keep wgpu's validation panic after restore_device_callbacks",
    );
    headless.device.destroy();
    rune_gpu::health::poll(&headless.device, rune_gpu::PollType::Poll).ok();
    assert!(headless.is_lost(), "headless Gpu::is_lost must flip after restore + destroy");
    assert!(!headless_foreign_lost.load(Ordering::SeqCst));
}

#[test]
fn restore_device_callbacks_restores_loss_and_deduplicated_error_logging() {
    if !Gpu::test_adapter_available() { return; }
    let exe = std::env::current_exe().expect("test binary path");
    let output = std::process::Command::new(&exe)
        .args([
            "--exact",
            "render::gpu_loss::tests::restore_device_callbacks_surface_and_headless_child",
            "--ignored",
            "--nocapture",
        ])
        .output()
        .expect("spawn child test");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "child test failed: status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
    );
    assert_eq!(
        stderr.matches("rune: a GPU error went uncaptured").count(),
        2,
        "expected exactly two uncaptured error headers (probe-a once, probe-b once), got:\n{stderr}",
    );
    assert_eq!(
        stderr.matches("restore-dedup-probe-a").count(),
        1,
        "expected restore-dedup-probe-a logged exactly once (deduplicated across restore), got:\n{stderr}",
    );
    assert_eq!(
        stderr.matches("restore-dedup-probe-b").count(),
        1,
        "expected restore-dedup-probe-b logged once by restored handler, got:\n{stderr}",
    );
    assert!(
        !stderr.contains("restore-foreign-only"),
        "foreign error while overwritten must not be logged by Rune, got:\n{stderr}",
    );
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use super::*;
    use super::super::super::Renderer;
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

    #[test]
    #[ignore]
    fn macos_prewarmed_wgpu_surface_device_child() {
        let _prewarm = crate::render::lock_prewarm_for_test();
        super::super::enable_uncaptured_logging_for_test();
        // Production rejects `GpuBackend::Wgpu` on Apple without `wgpu-metal-fallback`;
        // prewarm the default backend when that feature is off so this test still exercises
        // prewarm adoption, fresh setup, promotion, and headless validation-error policy.
        #[cfg(feature = "wgpu-metal-fallback")]
        crate::prewarm_gpu_on(crate::GpuBackend::Wgpu);
        #[cfg(not(feature = "wgpu-metal-fallback"))]
        crate::prewarm_gpu();
        let layer = layer();

        // 1. Adopted prewarmed device through the production surface setup path.
        let (adopted_gpu, _surface, took_prewarm) = Gpu::for_surface_setup(
            rune_gpu::Features::empty(),
            false,
            |i| surface(i, &layer),
            |gpu, _surface, prewarmed| {
                assert!(gpu.has_surface_error_policy(), "policy must be installed before setup runs");
                Ok(prewarmed.is_some())
            },
        )
        .expect("surface setup adopting prewarmed wgpu device");
        assert!(took_prewarm, "expected window setup to adopt the prewarmed device");
        #[cfg(feature = "metal-backend")]
        if !crate::gpu::metal::owns_instance(&adopted_gpu.instance) {
            assert!(crate::gpu::metal::raw_device(&adopted_gpu.device).is_none(), "expected wgpu Metal device");
        }
        assert!(
            trigger_validation_error(&adopted_gpu.device).is_ok(),
            "adopted prewarmed wgpu surface device must log uncaptured validation errors instead of panicking",
        );

        // 2. Freshly created surface device (prewarm slot is now empty).
        let (fresh_gpu, _surface2, took_prewarm_2) = Gpu::for_surface_setup(
            rune_gpu::Features::empty(),
            false,
            |i| surface(i, &layer),
            |gpu, _surface, prewarmed| {
                assert!(gpu.has_surface_error_policy());
                Ok(prewarmed.is_some())
            },
        )
        .expect("surface setup creating a fresh wgpu device");
        assert!(!took_prewarm_2, "prewarm slot must be empty on the second surface");
        assert!(
            trigger_validation_error(&fresh_gpu.device).is_ok(),
            "fresh wgpu surface device must log uncaptured validation errors instead of panicking",
        );

        // 3. Adopting a device created without a surface installs the policy before setup runs.
        let early = Gpu::try_new(Gpu::wgpu_instance(), None).expect("headless wgpu device");
        assert!(!early.has_surface_error_policy());
        let renderer = Renderer::new(&early.device, rune_gpu::TextureFormat::Bgra8Unorm);
        let (promoted_gpu, _surface3, kept) = Gpu::for_surface_setup_from(
            Some((early, renderer)),
            rune_gpu::Features::empty(),
            false,
            |i| surface(i, &layer),
            |gpu, _surface, prewarmed| {
                assert!(gpu.has_surface_error_policy(), "adoption must install policy before setup");
                assert!(
                    trigger_validation_error(&gpu.device).is_ok(),
                    "validation errors during surface setup on an adopted device must not panic",
                );
                Ok(prewarmed.is_some())
            },
        )
        .expect("surface setup adopting headless-created device");
        assert!(kept, "expected early device and renderer to be adopted");
        assert!(
            trigger_validation_error(&promoted_gpu.device).is_ok(),
            "promoted surface device must log uncaptured validation errors instead of panicking",
        );

        // 4. Headless device still panics on uncaptured validation errors.
        let headless = Gpu::try_new(Gpu::wgpu_instance(), None).expect("headless wgpu device");
        assert!(!headless.has_surface_error_policy());
        assert!(
            trigger_validation_error(&headless.device).is_err(),
            "headless wgpu device must keep wgpu's default validation panic",
        );
    }

    #[test]
    fn macos_prewarmed_wgpu_surface_device_logs_uncaptured_validation_error() {
        if !Gpu::test_adapter_available() { return; }
        let exe = std::env::current_exe().expect("test binary path");
        let output = std::process::Command::new(&exe)
            .args([
                "--exact",
                "render::gpu_loss::tests::macos::macos_prewarmed_wgpu_surface_device_child",
                "--ignored",
                "--nocapture",
            ])
            .output()
            .expect("spawn child test");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "child test failed: status={:?}\nstdout={}\nstderr={stderr}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
        );
        assert!(
            stderr.contains("rune: a GPU error went uncaptured"),
            "expected uncaptured error log in stderr, got:\n{stderr}",
        );
    }

    #[cfg(feature = "metal-backend")]
    #[test]
    fn macos_native_metal_restore_device_lost_callback() {
        let gpu = Gpu::try_new(crate::gpu::metal::instance(), None).expect("native Metal device");
        assert!(
            crate::gpu::metal::raw_device(&gpu.device).is_some(),
            "expected Rune's native Metal backend device",
        );
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        renderer.attach_gpu(&gpu);
        assert!(renderer.gpu_instance().is_some());
        assert_eq!(
            renderer.gpu_adapter().map(rune_gpu::Adapter::get_info),
            Some(gpu.device.adapter_info()),
        );

        let foreign_lost = Arc::new(AtomicBool::new(false));
        let foreign_lost_cb = Arc::clone(&foreign_lost);
        gpu.device.set_device_lost_callback(move |_, _| {
            foreign_lost_cb.store(true, Ordering::SeqCst);
        });
        renderer.restore_device_callbacks(&gpu.device);
        assert!(!gpu.is_lost());
        gpu.device.destroy();
        rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll).ok();
        assert!(
            gpu.is_lost(),
            "native Metal Gpu::is_lost must flip to true on device.destroy() after restore_device_callbacks",
        );
        assert!(
            !foreign_lost.load(Ordering::SeqCst),
            "foreign device-lost callback must not run after restore_device_callbacks",
        );
    }
}

#[test]
fn recover_wakes_one_shot_no_storm_and_guard_drop() {
    let hooks = super::RecoverHooks::default();
    let count_a = Arc::new(AtomicUsize::new(0));
    let count_b = Arc::new(AtomicUsize::new(0));
    let count_c = Arc::new(AtomicUsize::new(0));
    let a = Arc::clone(&count_a);
    let b = Arc::clone(&count_b);
    let c = Arc::clone(&count_c);

    let guard_a = super::register_recover_wake(&hooks, Arc::new(move || { a.fetch_add(1, Ordering::SeqCst); }));
    let guard_b = super::register_recover_wake(&hooks, Arc::new(move || { b.fetch_add(1, Ordering::SeqCst); }));
    let guard_c = super::register_recover_wake(&hooks, Arc::new(move || { c.fetch_add(1, Ordering::SeqCst); }));
    assert_eq!(hooks.lock().unwrap().hooks.len(), 3);

    // Dropping one guard unregisters only that hook.
    drop(guard_b);
    assert_eq!(hooks.lock().unwrap().hooks.len(), 2);

    // Repeated loss notifications fire each live hook strictly once (no wake storm).
    super::fire_recover_wakes(&hooks);
    super::fire_recover_wakes(&hooks);
    super::fire_recover_wakes(&hooks);
    assert_eq!(count_a.load(Ordering::SeqCst), 1);
    assert_eq!(count_b.load(Ordering::SeqCst), 0);
    assert_eq!(count_c.load(Ordering::SeqCst), 1);
    assert_eq!(hooks.lock().unwrap().hooks.len(), 0);

    // Late registration after loss invokes immediately once and retains nothing.
    let late = Arc::new(AtomicUsize::new(0));
    let late_cb = Arc::clone(&late);
    let late_guard = super::register_recover_wake(&hooks, Arc::new(move || { late_cb.fetch_add(1, Ordering::SeqCst); }));
    assert_eq!(late.load(Ordering::SeqCst), 1);
    assert_eq!(hooks.lock().unwrap().hooks.len(), 0);
    drop(late_guard);
    drop((guard_a, guard_c));
}

#[test]
fn recover_wakes_reentrant_guard_drop_does_not_deadlock() {
    let hooks = super::RecoverHooks::default();
    let slot: Arc<std::sync::Mutex<Option<super::RecoverWake>>> = Arc::default();
    let slot_cb = Arc::clone(&slot);
    let fired = Arc::new(AtomicUsize::new(0));
    let fired_cb = Arc::clone(&fired);
    let guard = super::register_recover_wake(
        &hooks,
        Arc::new(move || {
            fired_cb.fetch_add(1, Ordering::SeqCst);
            drop(slot_cb.lock().unwrap().take());
        }),
    );
    *slot.lock().unwrap() = Some(guard);

    super::fire_recover_wakes(&hooks);
    assert_eq!(fired.load(Ordering::SeqCst), 1);
    assert!(slot.lock().unwrap().is_none());
}

#[test]
fn recover_wake_fires_once_on_async_destroy_and_sees_gpu_handle_lost() {
    let _diag_lock = super::DIAGNOSTIC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !Gpu::test_adapter_available() {
        return;
    }
    let gpu = Gpu::try_for_display(Gpu::wgpu_instance(), rune_gpu::Features::empty())
        .expect("display wgpu device");
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let handle = renderer.gpu_handle().expect("attached renderer exposes GpuHandle");
    assert!(!handle.is_lost());

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let handle_cb = handle.clone();
    let saw_lost = Arc::new(AtomicBool::new(false));
    let saw_lost_cb = Arc::clone(&saw_lost);
    let _guard = gpu.add_recover_wake(Arc::new(move || {
        saw_lost_cb.store(handle_cb.is_lost(), Ordering::SeqCst);
        wakes_cb.fetch_add(1, Ordering::SeqCst);
    }));
    assert_eq!(gpu.recover_wake_count(), 1);

    gpu.device.destroy();
    let _poll = rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll);
    assert!(gpu.is_lost());
    assert!(handle.is_lost());
    assert!(saw_lost.load(Ordering::SeqCst), "GpuHandle::is_lost must already be true inside wake");
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert_eq!(gpu.recover_wake_count(), 0);

    // Subsequent loss notifications must not cause a wake storm.
    gpu.mark_lost();
    gpu.callbacks.notify_removed();
    gpu.device.destroy();
    let _poll = rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
}

#[test]
fn recover_wake_survives_restore_device_callbacks() {
    let _diag_lock = super::DIAGNOSTIC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !Gpu::test_adapter_available() {
        return;
    }
    let gpu = Gpu::try_for_display(Gpu::wgpu_instance(), rune_gpu::Features::empty())
        .expect("display wgpu device");
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let handle = renderer.gpu_handle().expect("attached renderer exposes GpuHandle");

    // Register after renderer.attach_gpu (same order as Host::create / Host::reattach).
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let _guard = gpu.add_recover_wake(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::SeqCst);
    }));

    let foreign = Arc::new(AtomicBool::new(false));
    let foreign_cb = Arc::clone(&foreign);
    gpu.device.set_device_lost_callback(move |_, _| {
        foreign_cb.store(true, Ordering::SeqCst);
    });
    renderer.restore_device_callbacks(&gpu.device);

    gpu.device.destroy();
    let _poll = rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll);
    assert!(gpu.is_lost());
    assert!(handle.is_lost());
    assert!(!foreign.load(Ordering::SeqCst), "foreign callback must be replaced by restore");
    assert_eq!(wakes.load(Ordering::SeqCst), 1, "RecoverWake must survive restore_device_callbacks");
}

#[test]
fn recover_wake_suppressed_on_clean_drop() {
    if !Gpu::test_adapter_available() {
        return;
    }
    let gpu = Gpu::try_for_display(Gpu::wgpu_instance(), rune_gpu::Features::empty())
        .expect("display wgpu device");
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let guard = gpu.add_recover_wake(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::SeqCst);
    }));

    gpu.callbacks.mark_clean_drop();
    gpu.device.destroy();
    let _poll = rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll);
    assert_eq!(wakes.load(Ordering::SeqCst), 0, "clean drop must not fire a spurious recovery wake");

    // Even a late registration after clean drop does not spuriously wake.
    let late = Arc::new(AtomicUsize::new(0));
    let late_cb = Arc::clone(&late);
    let late_guard = gpu.add_recover_wake(Arc::new(move || {
        late_cb.fetch_add(1, Ordering::SeqCst);
    }));
    assert_eq!(late.load(Ordering::SeqCst), 0);
    drop((late_guard, guard));
    assert_eq!(gpu.recover_wake_count(), 0);
}

#[test]
fn recover_wake_shared_gpu_with_sibling_terminal_latch_and_independent_unregister() {
    if !Gpu::test_adapter_available() {
        return;
    }
    let gpu = Arc::new(
        Gpu::try_for_display(Gpu::wgpu_instance(), rune_gpu::Features::empty())
            .expect("display wgpu device"),
    );
    let win_a = Arc::new(AtomicUsize::new(0));
    let win_b = Arc::new(AtomicUsize::new(0));
    let win_c = Arc::new(AtomicUsize::new(0));
    let (a, b, c) = (Arc::clone(&win_a), Arc::clone(&win_b), Arc::clone(&win_c));
    let _guard_a = gpu.add_recover_wake(Arc::new(move || { a.fetch_add(1, Ordering::SeqCst); }));
    let guard_b = gpu.add_recover_wake(Arc::new(move || { b.fetch_add(1, Ordering::SeqCst); }));
    let _guard_c = gpu.add_recover_wake(Arc::new(move || { c.fetch_add(1, Ordering::SeqCst); }));

    // Sibling Terminal latch reinstalls the device-lost callback; Recover wakes must stay intact.
    let latch = super::super::loss_latch::GpuLossLatch::new();
    gpu.attach_terminal_latch(Arc::clone(&latch));
    assert_eq!(gpu.recover_wake_count(), 3);

    // An uncaptured validation error trips only the Terminal latch; Recover windows stay asleep.
    let _diag_lock = super::DIAGNOSTIC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _err = trigger_validation_error(&gpu.device);
    let _poll = rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll);
    assert!(latch.is_failed());
    assert!(!gpu.is_lost());
    assert_eq!((win_a.load(Ordering::SeqCst), win_b.load(Ordering::SeqCst), win_c.load(Ordering::SeqCst)), (0, 0, 0));

    // Closing window B unregisters only B.
    drop(guard_b);
    assert_eq!(gpu.recover_wake_count(), 2);

    gpu.device.destroy();
    let _poll = rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll);
    assert_eq!(win_a.load(Ordering::SeqCst), 1);
    assert_eq!(win_b.load(Ordering::SeqCst), 0);
    assert_eq!(win_c.load(Ordering::SeqCst), 1);
}

#[test]
fn recover_wake_fires_once_across_mark_lost_notify_removed_and_destroy() {
    let _diag_lock = super::DIAGNOSTIC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !Gpu::test_adapter_available() {
        return;
    }
    let gpu1 = Gpu::try_for_display(Gpu::wgpu_instance(), rune_gpu::Features::empty())
        .expect("display wgpu device");
    let wakes1 = Arc::new(AtomicUsize::new(0));
    let w1 = Arc::clone(&wakes1);
    let _g1 = gpu1.add_recover_wake(Arc::new(move || { w1.fetch_add(1, Ordering::SeqCst); }));
    gpu1.mark_lost();
    gpu1.device.destroy();
    let _poll = rune_gpu::health::poll(&gpu1.device, rune_gpu::PollType::Poll);
    assert_eq!(wakes1.load(Ordering::SeqCst), 1);

    let gpu2 = Gpu::try_for_display(Gpu::wgpu_instance(), rune_gpu::Features::empty())
        .expect("display wgpu device");
    let wakes2 = Arc::new(AtomicUsize::new(0));
    let w2 = Arc::clone(&wakes2);
    let _g2 = gpu2.add_recover_wake(Arc::new(move || { w2.fetch_add(1, Ordering::SeqCst); }));
    gpu2.callbacks.notify_removed();
    gpu2.device.destroy();
    let _poll = rune_gpu::health::poll(&gpu2.device, rune_gpu::PollType::Poll);
    assert_eq!(wakes2.load(Ordering::SeqCst), 1);
}

#[test]
fn print_once_emits_uncaptured_error_diagnostics_mutes_at_cap_and_catches_hook_panic() {
    let _diag_lock = super::DIAGNOSTIC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tid = std::thread::current().id();
    let panic_tap = crate::tap_diagnostics(move |_| {
        if std::thread::current().id() == tid {
            panic!("simulated panicking diagnostic hook inside uncaptured-error path");
        }
    });
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _tap = crate::tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            sink.lock().unwrap().push(diag.clone());
        }
    });

    let printed = std::sync::Mutex::new(super::Printed::default());
    // Duplicate of first message is printed and emitted only once.
    super::print_once(&printed, "err-0".into());
    super::print_once(&printed, "err-0".into());
    for i in 1..super::PRINTED {
        super::print_once(&printed, format!("err-{i}"));
    }
    // Overflow beyond PRINTED emits one DiagnosticsMuted notice, then stays silent.
    super::print_once(&printed, "err-overflow-1".into());
    super::print_once(&printed, "err-overflow-2".into());

    let list = seen.lock().unwrap();
    assert_eq!(list.len(), super::PRINTED + 1);
    for (i, diag) in list[..super::PRINTED].iter().enumerate() {
        assert_eq!(diag.subsystem(), crate::DiagnosticSubsystem::Gpu);
        assert_eq!(diag.severity(), crate::DiagnosticSeverity::Error);
        assert_eq!(diag.code(), crate::DiagnosticCode::GpuUncapturedError);
        assert_eq!(diag.window(), None);
        assert!(diag.message().contains(&format!("err-{i}")));
    }
    let mute = list.last().expect("mute diagnostic");
    assert_eq!(mute.code(), crate::DiagnosticCode::DiagnosticsMuted);
    assert_eq!(mute.severity(), crate::DiagnosticSeverity::Degraded);
    assert_eq!(mute.window(), None);
    assert!(mute.message().contains("gpu_uncaptured_error"));
    drop(list);
    drop(panic_tap);
}

#[test]
fn report_device_lost_skips_intentional_clean_drop_and_emits_unintentional_loss() {
    let _diag_lock = super::DIAGNOSTIC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tid = std::thread::current().id();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _tap = crate::tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            sink.lock().unwrap().push(diag.clone());
        }
    });

    super::report_device_lost(true, rune_gpu::DeviceLostReason::Destroyed, "clean window close");
    super::report_device_lost(false, rune_gpu::DeviceLostReason::Unknown, "TDR reset");
    super::report_device_lost(false, rune_gpu::DeviceLostReason::Destroyed, "   ");

    let list = seen.lock().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].subsystem(), crate::DiagnosticSubsystem::Gpu);
    assert_eq!(list[0].severity(), crate::DiagnosticSeverity::Error);
    assert_eq!(list[0].code(), crate::DiagnosticCode::GpuDeviceLost);
    assert_eq!(list[0].window(), None);
    assert_eq!(list[0].message(), "the GPU device was lost (Unknown): TDR reset");
    assert_eq!(list[1].code(), crate::DiagnosticCode::GpuDeviceLost);
    assert_eq!(list[1].message(), "the GPU device was lost (Destroyed)");
}

#[test]
fn device_destroy_callback_emits_diagnostic_and_survives_panicking_hook() {
    let _diag_lock = super::DIAGNOSTIC_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !Gpu::test_adapter_available() {
        return;
    }
    let gpu = Gpu::try_for_display(Gpu::wgpu_instance(), rune_gpu::Features::empty())
        .expect("display wgpu device");
    let seen = Arc::new(AtomicUsize::new(0));
    let seen_cb = Arc::clone(&seen);
    let _panic_tap = crate::tap_diagnostics(|diag| {
        if diag.code() == crate::DiagnosticCode::GpuDeviceLost {
            panic!("simulated panic in set_device_lost_callback diagnostic hook");
        }
    });
    let _tap = crate::tap_diagnostics(move |diag| {
        if diag.code() == crate::DiagnosticCode::GpuDeviceLost {
            seen_cb.fetch_add(1, Ordering::SeqCst);
        }
    });

    gpu.device.destroy();
    let _poll = rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll);
    assert!(gpu.is_lost());
    assert!(seen.load(Ordering::SeqCst) >= 1, "expected GpuDeviceLost diagnostic on destroy");
}

fn trigger_headless_policy_probe(gpu: &Gpu, label: &str) -> std::thread::Result<()> {
    // DX12 accepts 4-byte `BufferUsages::empty()` descriptors, so exceed `max_buffer_size` to
    // hit its pre-allocation `InvalidArgument` -> `report_validation` path on Windows.
    if gpu.backend() == rune_gpu::Backend::Dx12 {
        let size = gpu.device.limits().max_buffer_size.saturating_add(4);
        return catch_unwind(AssertUnwindSafe(|| {
            drop(gpu.device.create_buffer(&rune_gpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: rune_gpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }));
    }
    trigger_validation_error_labeled(&gpu.device, label)
}

#[test]
#[ignore]
fn install_headless_error_policy_child() {
    super::enable_uncaptured_logging_for_test();

    let headless = Gpu::try_new(Gpu::wgpu_instance(), None).expect("headless device");
    let display = Gpu::try_for_display(Gpu::wgpu_instance(), rune_gpu::Features::empty())
        .expect("display device");
    assert!(!headless.has_surface_error_policy());
    assert!(display.has_surface_error_policy());

    display.install_headless_error_policy();
    assert!(!display.has_surface_error_policy());
    let headless_panics = trigger_headless_policy_probe(&headless, "fresh-headless-probe").is_err();
    let restored_panics = trigger_headless_policy_probe(&display, "restored-headless-probe").is_err();
    assert_eq!(
        restored_panics, headless_panics,
        "restored headless device must match a fresh headless device's uncaptured-error behavior",
    );
    #[cfg(all(target_vendor = "apple", feature = "metal-backend", not(feature = "test-gpu-noop")))]
    assert!(restored_panics, "restored native Metal headless device must panic on uncaptured validation errors");

    // `restore_device_callbacks` must not reinstall the surface logger once cleared.
    let mut renderer = Renderer::new(&display.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&display);
    renderer.restore_device_callbacks(&display.device);
    assert!(!display.has_surface_error_policy());
    assert_eq!(
        trigger_headless_policy_probe(&display, "restored-headless-after-restore").is_err(),
        headless_panics,
        "restore_device_callbacks must preserve restored headless uncaptured-error behavior",
    );

    // A repeat call is a no-op and must not overwrite a handler installed afterward.
    let foreign_seen = Arc::new(AtomicUsize::new(0));
    let foreign_seen_cb = Arc::clone(&foreign_seen);
    display.device.on_uncaptured_error(Arc::new(move |_| {
        foreign_seen_cb.fetch_add(1, Ordering::SeqCst);
    }));
    display.install_headless_error_policy();
    assert!(trigger_headless_policy_probe(&display, "restored-headless-foreign").is_ok());
    assert_eq!(
        foreign_seen.load(Ordering::SeqCst),
        1,
        "repeat install_headless_error_policy must not overwrite a foreign handler",
    );

    // Re-enabling surface policy succeeds once the flag is cleared.
    display.install_surface_error_policy();
    assert!(display.has_surface_error_policy());
    assert!(trigger_headless_policy_probe(&display, "repromoted-surface-probe").is_ok());
    assert_eq!(foreign_seen.load(Ordering::SeqCst), 1);
}

#[test]
fn headless_error_policy_restores_fresh_headless_behavior() {
    if !Gpu::test_adapter_available() { return; }
    let exe = std::env::current_exe().expect("test binary path");
    let output = std::process::Command::new(&exe)
        .args([
            "--exact",
            "render::gpu_loss::tests::install_headless_error_policy_child",
            "--ignored",
            "--nocapture",
        ])
        .output()
        .expect("spawn child test");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "child test failed: status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
    );
    assert!(
        !stderr.lines().any(|l| l.contains("a GPU error went uncaptured:") && l.contains("restored-headless-")),
        "restored headless probes must not hit the surface logger, got:\n{stderr}",
    );
    assert_eq!(
        stderr.lines().filter(|l| l.contains("rune: a GPU error went uncaptured:")).count(),
        1,
        "expected only the repromoted surface probe to be logged, got:\n{stderr}",
    );
}
