//! Tests for process-wide GPU adapter selection (`gpu_adapters`, `set_gpu_adapter_selector`,
//! `clear_gpu_adapter_selector`, `App::gpu_adapter`) and live adapter identity reporting
//! (`Cx::gpu_adapter_info`, `WindowHandle::gpu_adapter_info`, `AppHandle::gpu_adapter_info`).
#![cfg(not(target_arch = "wasm32"))]

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use super::Gpu;

#[test]
fn apply_gpu_adapter_selector_installs_and_clears_before_invalidating() {
    let log = RefCell::new(Vec::new());
    super::apply_gpu_adapter_selector(
        |_: &[rune_gpu::AdapterInfo]| Some(0),
        |_| log.borrow_mut().push("install"),
        || log.borrow_mut().push("invalidate"),
    );
    assert_eq!(*log.borrow(), ["install", "invalidate"]);

    log.borrow_mut().clear();
    super::apply_clear_gpu_adapter_selector(
        || {
            log.borrow_mut().push("clear-some");
            true
        },
        || log.borrow_mut().push("invalidate"),
    );
    assert_eq!(*log.borrow(), ["clear-some", "invalidate"]);

    log.borrow_mut().clear();
    super::apply_clear_gpu_adapter_selector(
        || {
            log.borrow_mut().push("clear-none");
            false
        },
        || log.borrow_mut().push("invalidate"),
    );
    assert_eq!(*log.borrow(), ["clear-none"]);
}

#[test]
fn cx_gpu_adapter_info_is_none_on_headless_cpu_runtime_and_invalidates_on_transition() {
    use crate::memo::memo;
    use crate::{Cx, El, Env, RendererKind, Runtime, el};

    struct State {
        seen_name: RefCell<Option<String>>,
        cleared_is_none: Cell<bool>,
        view_runs: Cell<u32>,
        memo_runs: Cell<u32>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.view_runs.set(s.view_runs.get() + 1);
        let name = cx.gpu_adapter_info().map(|info| info.name.clone());
        *s.seen_name.borrow_mut() = name.clone();
        let mut sub = cx.core.clone();
        sub.clear_chrome();
        s.cleared_is_none.set(sub.gpu_adapter_info().is_none());
        memo("adapter-info-card", (), || {
            s.memo_runs.set(s.memo_runs.get() + 1);
            let _ = &name;
            el().size(40.0, 20.0)
        })
    }

    let mut rt = Runtime::new(
        State {
            seen_name: RefCell::new(Some("stale".into())),
            cleared_is_none: Cell::new(false),
            view_runs: Cell::new(0),
            memo_runs: Cell::new(0),
        },
        view,
        (120.0, 60.0),
        Env::default(),
    );

    // Headless runtime without a GPU starts with `None`.
    assert!(rt.core().gpu_adapter_info().is_none());
    rt.frame(0.0);
    assert_eq!(*rt.state.seen_name.borrow(), None);
    assert!(rt.state.cleared_is_none.get());
    assert_eq!(rt.state.view_runs.get(), 1);
    assert_eq!(rt.state.memo_runs.get(), 1);

    // Headless CPU painter runtime keeps `Cx::gpu_adapter_info()` as `None`.
    rt.set_renderer_kind(RendererKind::Cpu);
    rt.frame(0.0);
    assert_eq!(*rt.state.seen_name.borrow(), None);

    // Attaching a live GPU adapter publishes its info and invalidates view + memos once.
    let info = Arc::new(rune_gpu::AdapterInfo {
        name: "Test Discrete GPU".into(),
        ..rune_gpu::AdapterInfo::new(rune_gpu::DeviceType::DiscreteGpu, rune_gpu::Backend::Vulkan)
    });
    assert!(rt.core_mut().set_gpu_adapter_info(Some(info.clone())));
    assert_eq!(rt.core().gpu_adapter_info(), Some(info.as_ref()));
    let runs_before = rt.state.view_runs.get();
    let memos_before = rt.state.memo_runs.get();
    rt.frame(0.0);
    assert_eq!(rt.state.seen_name.borrow().as_deref(), Some("Test Discrete GPU"));
    assert!(rt.state.cleared_is_none.get());
    assert_eq!(rt.state.view_runs.get(), runs_before + 1);
    assert_eq!(rt.state.memo_runs.get(), memos_before + 1);

    // Policy epoch staleness helper rejects parked GPUs once selector policy advances.
    assert!(!crate::gpu::selector::is_policy_epoch_stale(4, 4, 4));
    assert!(crate::gpu::selector::is_policy_epoch_stale(4, 4, 5));
    assert!(crate::gpu::selector::is_policy_epoch_stale(4, 5, 5));

    // Re-setting identical info is a no-op; releasing back to `None` updates cleanly.
    assert!(!rt.core_mut().set_gpu_adapter_info(Some(info)));
    assert!(rt.core_mut().set_gpu_adapter_info(None));
    rt.frame(0.0);
    assert_eq!(*rt.state.seen_name.borrow(), None);
}

#[test]
fn attaching_proprietary_kepler_vulkan_disables_spatial_nodes_and_repaints_flat() {
    use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, col, el};
    use rune_host::overlay::surface::apply_attached_gpu_renderer;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("grid")
            .size(200.0, 160.0)
            .scroll(ScrollSpec::default())
            .children((0..8).map(|_| {
                el()
                    .size(140.0, 128.0)
                    .shrink_by(0.0)
                    .radius(6.0)
                    .clip_rounded(6.0)
                    .fill(Color { r: 0.2, g: 0.3, b: 0.4, a: 1.0 })
            }))
    }

    let mut rt = Runtime::new((), view, (200.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.spatial_nodes_enabled());
    assert!(!rt.spatial_nodes().is_empty(), "expected active spatial scroll scope before handover");
    assert!(rt.instances().iter().any(|inst| inst.spatial_id() != 0));

    // Newer NVIDIA Vulkan GPUs keep spatial nodes enabled.
    let rtx = rune_gpu::AdapterInfo {
        name: "NVIDIA GeForce RTX 4090".into(),
        vendor: rune_gpu::present_policy::NVIDIA_VENDOR_ID,
        device: 0x2684,
        driver: "Vulkan".into(),
        ..rune_gpu::AdapterInfo::new(rune_gpu::DeviceType::DiscreteGpu, rune_gpu::Backend::Vulkan)
    };
    apply_attached_gpu_renderer(rt.core_mut(), &rtx);
    assert!(rt.spatial_nodes_enabled());

    // Proprietary NVIDIA Kepler Vulkan (e.g. GTX 780 on 470.xx) disables spatial nodes and forces
    // a flat repaint even when the view tree itself is unchanged.
    let gtx780 = rune_gpu::AdapterInfo {
        name: "NVIDIA GeForce GTX 780".into(),
        vendor: rune_gpu::present_policy::NVIDIA_VENDOR_ID,
        device: 0x1004,
        driver: "Vulkan".into(),
        ..rune_gpu::AdapterInfo::new(rune_gpu::DeviceType::DiscreteGpu, rune_gpu::Backend::Vulkan)
    };
    apply_attached_gpu_renderer(rt.core_mut(), &gtx780);
    assert!(!rt.spatial_nodes_enabled());
    rt.frame(0.0);
    assert!(rt.spatial_nodes().is_empty(), "spatial node table must clear after disabling");
    assert!(rt.draw_chunks().is_empty(), "draw chunks must clear after disabling");
    assert!(
        rt.instances().iter().all(|inst| inst.spatial_id() == 0),
        "all instances must repaint flat with spatial_id == 0",
    );
}

#[test]
fn window_handle_and_app_handle_gpu_adapter_info_track_attach_release_and_close() {
    let app = crate::App::new(crate::AppSpec::new("adapter", (64.0, 48.0), || (), |_, _| crate::el()));
    let app_handle = app.handle();
    let window_handle = crate::WindowHandle::new("main");
    app_handle
        .shared
        .core
        .set_native_window(Some(Arc::downgrade(window_handle.native_for_test())));

    // Before a GPU attaches, both handles report None.
    assert!(window_handle.gpu_adapter_info().is_none());
    assert!(app_handle.gpu_adapter_info().is_none());

    // Publishing an adapter updates WindowHandle and flows through to AppHandle.
    let info = Arc::new(rune_gpu::AdapterInfo {
        name: "Test Adapter".into(),
        ..rune_gpu::AdapterInfo::new(rune_gpu::DeviceType::IntegratedGpu, rune_gpu::Backend::Metal)
    });
    window_handle.set_gpu_adapter_info(Some(info.clone()));
    app_handle.shared.core.set_gpu_adapter_info(Some(info.clone()));
    assert_eq!(window_handle.gpu_adapter_info().as_ref(), Some(info.as_ref()));
    assert_eq!(app_handle.gpu_adapter_info().as_ref(), Some(info.as_ref()));

    // Releasing the GPU clears both handles back to None.
    window_handle.set_gpu_adapter_info(None);
    app_handle.shared.core.set_gpu_adapter_info(None);
    assert!(window_handle.gpu_adapter_info().is_none());
    assert!(app_handle.gpu_adapter_info().is_none());

    // Closing the window or host reports None even if an adapter was attached.
    window_handle.set_gpu_adapter_info(Some(info.clone()));
    app_handle.shared.core.set_gpu_adapter_info(Some(info));
    window_handle.mark_closed(None);
    assert!(window_handle.gpu_adapter_info().is_none());
    app_handle.shared.core.close_host();
    assert!(app_handle.gpu_adapter_info().is_none());
}

#[test]
fn adapter_info_and_device_type_are_reexported_at_crate_root() {
    let cx_fn: fn(&crate::Cx<()>) -> Option<&crate::AdapterInfo> = crate::Cx::gpu_adapter_info;
    let app_fn: fn(&crate::AppHandle<()>) -> Option<crate::AdapterInfo> =
        crate::AppHandle::gpu_adapter_info;
    let _ = (cx_fn, app_fn);

    let variants = [
        crate::DeviceType::Other,
        crate::DeviceType::IntegratedGpu,
        crate::DeviceType::DiscreteGpu,
        crate::DeviceType::VirtualGpu,
        crate::DeviceType::Cpu,
    ];
    assert_eq!(variants[0], rune_gpu::DeviceType::Other);
    assert_eq!(variants[1], rune_gpu::DeviceType::IntegratedGpu);
    assert_eq!(variants[2], rune_gpu::DeviceType::DiscreteGpu);
    assert_eq!(variants[3], rune_gpu::DeviceType::VirtualGpu);
    assert_eq!(variants[4], rune_gpu::DeviceType::Cpu);
    let info: crate::AdapterInfo =
        crate::AdapterInfo::new(crate::DeviceType::DiscreteGpu, rune_gpu::Backend::Vulkan);
    assert_eq!(info.device_type, crate::DeviceType::DiscreteGpu);

    #[cfg(all(target_os = "linux", feature = "native-surface"))]
    {
        let _: fn() -> Option<[u8; 16]> = crate::native_surface::linux::device_uuid;
        let _: fn(fn([u8; 16])) = crate::native_surface::linux::on_device_uuid;
    }
}

#[test]
#[ignore]
fn gpu_adapter_selector_child() {
    let mode = crate::env::var("RUNE_TEST_GPU_ADAPTER_SELECTOR").expect("adapter selector test mode");
    match mode.as_str() {
        "set-clear-and-enumerate" => {
            #[cfg(all(target_os = "linux", feature = "native-surface"))]
            assert_eq!(crate::native_surface::linux::device_uuid(), None);
            assert!(!crate::gpu::selector::is_set());
            let adapters = crate::gpu_adapters();

            crate::set_gpu_adapter_selector(|list| list.first().map(|_| 0));
            assert!(crate::gpu::selector::is_set());

            if !adapters.is_empty() {
                if let Some(gpu) = Gpu::test_headless_or_noop() {
                    assert!(!gpu.is_lost());
                }
            }

            crate::clear_gpu_adapter_selector();
            assert!(!crate::gpu::selector::is_set());
        }
        "reentrant-gpu-adapters-no-deadlock" => {
            let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let flag = called.clone();
            crate::set_gpu_adapter_selector(move |list| {
                let reentrant = crate::gpu_adapters();
                flag.store(true, std::sync::atomic::Ordering::Release);
                if !reentrant.is_empty() && !list.is_empty() { Some(0) } else { None }
            });
            let before_epoch = crate::gpu::selector::policy_epoch();
            if let Some(gpu) = Gpu::test_headless_or_noop() {
                assert!(!gpu.is_lost());
                assert_eq!(gpu.policy_epoch(), before_epoch);
            }
            if !crate::gpu_adapters().is_empty() && crate::env::var("WGPU_ADAPTER_NAME").is_none() {
                assert!(called.load(std::sync::atomic::Ordering::Acquire), "selector must run without deadlocking on gpu_adapters()");
            }
            crate::clear_gpu_adapter_selector();
            assert!(crate::gpu::selector::policy_epoch() > before_epoch, "clearing active selector must bump policy epoch");
        }
        "app-builder-and-oob-fallback" => {
            let _app = crate::App::new(crate::AppSpec::new("test", (40.0, 30.0), || (), |_, _| crate::el()))
                .gpu_adapter(|_| Some(usize::MAX));
            assert!(crate::gpu::selector::is_set());
            if let Some(gpu) = Gpu::test_headless_or_noop() {
                assert!(!gpu.is_lost(), "out-of-range selector index must fall back automatically");
            }
            crate::clear_gpu_adapter_selector();
            assert!(!crate::gpu::selector::is_set());
        }
        "parked-invalidation" => {
            #[cfg(not(target_os = "macos"))]
            {
                let _prewarm = crate::render::lock_prewarm_for_test();
                let Some(gpu) = Gpu::test_headless_or_noop() else { return };
                let renderer = super::super::Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
                super::super::prewarm::park(gpu, renderer, super::super::prewarm::PARKED);

                // Clearing when no selector is set keeps the parked GPU.
                crate::clear_gpu_adapter_selector();
                let (gpu, renderer) = super::super::prewarm::take()
                    .expect("clearing absent selector keeps parked GPU");
                super::super::prewarm::park(gpu, renderer, super::super::prewarm::PARKED);

                // Installing a selector via App::gpu_adapter discards the parked GPU.
                let _app = crate::App::new(crate::AppSpec::new("test", (40.0, 30.0), || (), |_, _| crate::el()))
                    .gpu_adapter(|_| None);
                assert!(
                    super::super::prewarm::take().is_none(),
                    "App::gpu_adapter must discard parked GPU",
                );

                // Re-parking and clearing the active selector discards the parked GPU.
                let Some(gpu) = Gpu::test_headless_or_noop() else { return };
                let renderer = super::super::Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
                super::super::prewarm::park(gpu, renderer, super::super::prewarm::PARKED);
                crate::clear_gpu_adapter_selector();
                assert!(
                    super::super::prewarm::take().is_none(),
                    "clearing active adapter selector must discard parked GPU",
                );
            }
        }
        other => panic!("unexpected RUNE_TEST_GPU_ADAPTER_SELECTOR: {other}"),
    }
}

/// Verifies `gpu_adapters`, `set_gpu_adapter_selector`, `clear_gpu_adapter_selector`, and
/// `App::gpu_adapter` end-to-end in isolated child processes so parallel tests never race on
/// process-wide selector state or the parked warm-up slot.
#[test]
fn gpu_adapter_selector_lifecycle_and_parked_invalidation() {
    let exe = std::env::current_exe().expect("test binary path");
    for mode in [
        "set-clear-and-enumerate",
        "reentrant-gpu-adapters-no-deadlock",
        "app-builder-and-oob-fallback",
        "parked-invalidation",
    ] {
        let output = std::process::Command::new(&exe)
            .args([
                "--exact",
                "render::device::adapter_tests::gpu_adapter_selector_child",
                "--ignored",
                "--nocapture",
            ])
            .env("RUNE_TEST_GPU_ADAPTER_SELECTOR", mode)
            .output()
            .expect("spawn child test");
        assert!(
            output.status.success(),
            "mode={mode} failed: status={:?}\nstdout={}\nstderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}
