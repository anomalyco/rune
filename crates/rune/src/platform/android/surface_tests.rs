use super::{
    AcquireOutcome, SurfaceAlpha, acquire_guarded, apply_alpha_config, apply_resize_config,
    select_android_gpu_and_surface, select_surface_alpha,
};
use crate::frame::host_step::Acquire;
use crate::platform::embed_frame::{EmbedSurfaceEvent, EmbedSurfaceHealth};
use crate::window::Missed;

fn test_config(width: u32, height: u32) -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Rgba8Unorm,
        width,
        height,
        present_mode: rune_gpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Auto,
        view_formats: Vec::new(),
        color_space: Default::default(),
    }
}

#[test]
fn acquire_guarded_refuses_lost_gpu_without_touching_surface_or_reconfiguring() {
    let mut get_calls = 0usize;
    let mut reconfig_calls = 0usize;
    let got = acquire_guarded::<u32>(
        || true,
        true,
        || {
            get_calls += 1;
            AcquireOutcome::Ready(1)
        },
        || {
            reconfig_calls += 1;
            Ok(())
        },
    );
    assert!(matches!(got, Acquire::Missed(Missed::Unconfigured)));
    assert_eq!(get_calls, 0, "lost GPU must never call get_current_texture");
    assert_eq!(reconfig_calls, 0, "lost GPU must never call configure");
}

#[test]
fn acquire_guarded_stops_before_reconfigure_if_gpu_is_lost_during_acquire() {
    let lost = std::cell::Cell::new(false);
    let mut get_calls = 0usize;
    let mut reconfig_calls = 0usize;
    let got = acquire_guarded::<u32>(
        || lost.get(),
        true,
        || {
            get_calls += 1;
            lost.set(true);
            AcquireOutcome::OutdatedOrLost
        },
        || {
            reconfig_calls += 1;
            Ok(())
        },
    );
    assert!(matches!(got, Acquire::Missed(Missed::Unconfigured)));
    assert_eq!(get_calls, 1);
    assert_eq!(reconfig_calls, 0, "mid-acquire device loss must skip reconfiguration");
}

#[test]
fn acquire_guarded_preserves_healthy_retry_and_miss_behaviour() {
    // Detached surface: Missed::Unconfigured without touching surface.
    let mut get_calls = 0usize;
    let detached = acquire_guarded::<u32>(
        || false,
        false,
        || {
            get_calls += 1;
            AcquireOutcome::Ready(1)
        },
        || Ok(()),
    );
    assert!(matches!(detached, Acquire::Missed(Missed::Unconfigured)));
    assert_eq!(get_calls, 0);

    // Healthy immediate ready.
    let ready = acquire_guarded(|| false, true, || AcquireOutcome::Ready(7u32), || Ok(()));
    assert!(matches!(ready, Acquire::Ready(7)));

    // Single Outdated -> reconfigure succeeds -> retry succeeds.
    let mut attempt = 0usize;
    let mut reconfig_calls = 0usize;
    let recovered = acquire_guarded(
        || false,
        true,
        || {
            attempt += 1;
            if attempt == 1 {
                AcquireOutcome::OutdatedOrLost
            } else {
                AcquireOutcome::Ready(9u32)
            }
        },
        || {
            reconfig_calls += 1;
            Ok(())
        },
    );
    assert!(matches!(recovered, Acquire::Ready(9)));
    assert_eq!(attempt, 2);
    assert_eq!(reconfig_calls, 1);

    // Persistent Outdated exhausts 1 retry and reports Missed::Outdated.
    let mut get_outdated = 0usize;
    let mut reconfig_outdated = 0usize;
    let exhausted = acquire_guarded::<u32>(
        || false,
        true,
        || {
            get_outdated += 1;
            AcquireOutcome::OutdatedOrLost
        },
        || {
            reconfig_outdated += 1;
            Ok(())
        },
    );
    assert!(matches!(exhausted, Acquire::Missed(Missed::Outdated)));
    assert_eq!(get_outdated, 2);
    assert_eq!(reconfig_outdated, 2);

    // Reconfigure failure reports Missed::Unconfigured immediately.
    let failed = acquire_guarded::<u32>(
        || false,
        true,
        || AcquireOutcome::OutdatedOrLost,
        || Err("configure refused".into()),
    );
    assert!(matches!(failed, Acquire::Missed(Missed::Unconfigured)));

    // Other (Timeout/Occluded/Validation) reports Missed::Timeout.
    let timeout = acquire_guarded::<u32>(|| false, true, || AcquireOutcome::Other, || Ok(()));
    assert!(matches!(timeout, Acquire::Missed(Missed::Timeout)));
}

#[test]
fn apply_resize_config_keeps_previous_dimensions_when_configure_fails() {
    let mut config = test_config(1080, 1920);
    let mut health = EmbedSurfaceHealth::default();
    health.step(EmbedSurfaceEvent::Missed(Missed::Unconfigured));
    assert_eq!(health, EmbedSurfaceHealth::GaveUp);

    let mut seen_candidate = None;
    let res = apply_resize_config(&mut config, &mut health, (1440, 2560), |candidate| {
        seen_candidate = Some((candidate.width, candidate.height));
        Err("swapchain refused 1440x2560".into())
    });

    assert!(res.is_err());
    assert_eq!(seen_candidate, Some((1440, 2560)), "configure must be called with candidate dimensions");
    assert_eq!((config.width, config.height), (1080, 1920), "rejected dimensions must not be stored in config");
    assert_eq!(health, EmbedSurfaceHealth::GaveUp, "failed resize must not falsely reset GaveUp health");
}

#[test]
fn apply_resize_config_commits_accepted_dimensions_and_skips_unchanged_size() {
    let mut config = test_config(1080, 1920);
    let mut health = EmbedSurfaceHealth::default();
    health.step(EmbedSurfaceEvent::Missed(Missed::Unconfigured));
    assert_eq!(health, EmbedSurfaceHealth::GaveUp);

    // Same dimensions: skips configure and resets surface health to Ready.
    let mut configure_calls = 0usize;
    let same = apply_resize_config(&mut config, &mut health, (1080, 1920), |_| {
        configure_calls += 1;
        Ok(())
    });
    assert!(same.is_ok());
    assert_eq!(configure_calls, 0);
    assert_eq!(health, EmbedSurfaceHealth::Ready);

    // New dimensions accepted: commits candidate dimensions and resets health to Ready.
    health.step(EmbedSurfaceEvent::Missed(Missed::Unconfigured));
    let accepted = apply_resize_config(&mut config, &mut health, (1440, 2560), |candidate| {
        configure_calls += 1;
        assert_eq!((candidate.width, candidate.height), (1440, 2560));
        Ok(())
    });
    assert!(accepted.is_ok());
    assert_eq!(configure_calls, 1);
    assert_eq!((config.width, config.height), (1440, 2560));
    assert_eq!(health, EmbedSurfaceHealth::Ready);
}

#[test]
fn select_surface_alpha_follows_transparent_option_and_backend() {
    use rune_gpu::{Backend, CompositeAlphaMode};

    // Opaque default keeps Auto on both Vulkan and GLES even when a translucent mode is offered.
    assert_eq!(
        select_surface_alpha(
            CompositeAlphaMode::Auto,
            Some(CompositeAlphaMode::PreMultiplied),
            Backend::Vulkan,
            false,
        ),
        SurfaceAlpha { mode: CompositeAlphaMode::Auto, transparent: false },
    );
    assert_eq!(
        select_surface_alpha(CompositeAlphaMode::Auto, None, Backend::Gl, false),
        SurfaceAlpha { mode: CompositeAlphaMode::Auto, transparent: false },
    );

    // Transparent Vulkan takes the offered translucent mode (PreMultiplied, PostMultiplied, or
    // Inherit), and falls back to opaque when the driver advertises none.
    for offered in [
        CompositeAlphaMode::PreMultiplied,
        CompositeAlphaMode::PostMultiplied,
        CompositeAlphaMode::Inherit,
    ] {
        assert_eq!(
            select_surface_alpha(CompositeAlphaMode::Auto, Some(offered), Backend::Vulkan, true),
            SurfaceAlpha { mode: offered, transparent: true },
        );
    }
    assert_eq!(
        select_surface_alpha(CompositeAlphaMode::Auto, None, Backend::Vulkan, true),
        SurfaceAlpha { mode: CompositeAlphaMode::Auto, transparent: false },
    );

    // Transparent GLES keeps Auto (wgpu-hal advertises only [Opaque]) while keeping runtime
    // transparency enabled so EGL RGBA8888 / SurfaceFlinger composites alpha.
    assert_eq!(
        select_surface_alpha(CompositeAlphaMode::Auto, None, Backend::Gl, true),
        SurfaceAlpha { mode: CompositeAlphaMode::Auto, transparent: true },
    );
}

#[test]
fn apply_alpha_config_commits_accepted_mode_and_preserves_prior_on_refusal() {
    use rune_gpu::CompositeAlphaMode;

    let mut config = test_config(1080, 1920);
    assert_eq!(config.alpha_mode, CompositeAlphaMode::Auto);

    // Unchanged alpha mode skips reconfiguration.
    let mut calls = 0usize;
    let same = apply_alpha_config(
        &mut config,
        SurfaceAlpha { mode: CompositeAlphaMode::Auto, transparent: false },
        |_| {
            calls += 1;
            Ok(())
        },
    );
    assert!(same.is_ok());
    assert_eq!(calls, 0);

    // Refused reconfiguration keeps the prior alpha mode.
    let refused = apply_alpha_config(
        &mut config,
        SurfaceAlpha { mode: CompositeAlphaMode::PreMultiplied, transparent: true },
        |candidate| {
            calls += 1;
            assert_eq!(candidate.alpha_mode, CompositeAlphaMode::PreMultiplied);
            Err("swapchain refused alpha mode".into())
        },
    );
    assert!(refused.is_err());
    assert_eq!(calls, 1);
    assert_eq!(config.alpha_mode, CompositeAlphaMode::Auto);

    // Accepted reconfiguration commits the new alpha mode.
    let accepted = apply_alpha_config(
        &mut config,
        SurfaceAlpha { mode: CompositeAlphaMode::PreMultiplied, transparent: true },
        |candidate| {
            calls += 1;
            assert_eq!(candidate.alpha_mode, CompositeAlphaMode::PreMultiplied);
            Ok(())
        },
    );
    assert!(accepted.is_ok());
    assert_eq!(calls, 2);
    assert_eq!(config.alpha_mode, CompositeAlphaMode::PreMultiplied);
}

struct DropLog {
    label: String,
    log: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
}

impl DropLog {
    fn new(log: &std::rc::Rc<std::cell::RefCell<Vec<String>>>, label: impl Into<String>) -> Self {
        let label = label.into();
        log.borrow_mut().push(format!("create:{label}"));
        Self { label, log: std::rc::Rc::clone(log) }
    }
}

impl Drop for DropLog {
    fn drop(&mut self) {
        self.log.borrow_mut().push(format!("drop:{}", self.label));
    }
}

#[test]
fn select_android_gpu_and_surface_uses_vulkan_without_probing_gl() {
    let probed = std::cell::RefCell::new(Vec::new());
    let (gpu, surface) = select_android_gpu_and_surface(
        &crate::gpu::backend::ANDROID_SURFACE_BACKENDS,
        |backend| {
            probed.borrow_mut().push(backend);
            backend
        },
        |_, backend| Ok(format!("surface:{backend:?}")),
        |_, _, backend| Ok((format!("gpu:{backend:?}"), rune_gpu::Backend::Vulkan, true)),
    )
    .expect("Vulkan should succeed on first attempt");

    assert_eq!(*probed.borrow(), [rune_gpu::Backends::VULKAN], "GL must not be probed when Vulkan succeeds");
    assert_eq!(gpu, "gpu:Backends(VULKAN)");
    assert_eq!(surface, "surface:Backends(VULKAN)");
}

#[test]
fn select_android_gpu_and_surface_falls_back_to_gl_after_vulkan_surface_error() {
    let probed = std::cell::RefCell::new(Vec::new());
    let (gpu, surface) = select_android_gpu_and_surface(
        &crate::gpu::backend::ANDROID_SURFACE_BACKENDS,
        |backend| {
            probed.borrow_mut().push(backend);
            backend
        },
        |_, backend| {
            if backend == rune_gpu::Backends::VULKAN {
                Err("vkCreateAndroidSurfaceKHR unavailable".into())
            } else {
                Ok("egl-surface")
            }
        },
        |_, _, backend| {
            assert_eq!(backend, rune_gpu::Backends::GL);
            Ok(("gles-gpu", rune_gpu::Backend::Gl, true))
        },
    )
    .expect("GL fallback should succeed after Vulkan surface failure");

    assert_eq!(*probed.borrow(), [rune_gpu::Backends::VULKAN, rune_gpu::Backends::GL]);
    assert_eq!(gpu, "gles-gpu");
    assert_eq!(surface, "egl-surface");
}

#[test]
fn select_android_gpu_and_surface_drops_failed_vulkan_surface_before_probing_gl() {
    let log = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let active_surfaces = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let max_concurrent_surfaces = std::cell::Cell::new(0usize);

    struct TrackedSurface {
        _drop: DropLog,
        active: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl Drop for TrackedSurface {
        fn drop(&mut self) {
            self.active.set(self.active.get() - 1);
        }
    }

    let res = select_android_gpu_and_surface(
        &crate::gpu::backend::ANDROID_SURFACE_BACKENDS,
        |backend| DropLog::new(&log, format!("instance:{backend:?}")),
        |_, backend| {
            let next = active_surfaces.get() + 1;
            active_surfaces.set(next);
            max_concurrent_surfaces.set(max_concurrent_surfaces.get().max(next));
            Ok(TrackedSurface {
                _drop: DropLog::new(&log, format!("surface:{backend:?}")),
                active: std::rc::Rc::clone(&active_surfaces),
            })
        },
        |_, _, backend| {
            if backend == rune_gpu::Backends::VULKAN {
                Err("no GPU adapter: Vulkan disabled".into())
            } else {
                Ok((DropLog::new(&log, "gpu:gl"), rune_gpu::Backend::Gl, true))
            }
        },
    );
    assert!(res.is_ok(), "GL should succeed once Vulkan surface is dropped");
    assert_eq!(max_concurrent_surfaces.get(), 1, "at most one backend surface may connect to ANativeWindow at a time");

    let events = log.borrow().clone();
    let drop_vk_surface = events.iter().position(|e| e == "drop:surface:Backends(VULKAN)").expect("Vulkan surface dropped");
    let create_gl_instance = events.iter().position(|e| e == "create:instance:Backends(GL)").expect("GL instance created");
    let create_gl_surface = events.iter().position(|e| e == "create:surface:Backends(GL)").expect("GL surface created");
    assert!(drop_vk_surface < create_gl_instance, "Vulkan surface must drop before GL instance probe: {events:?}");
    assert!(drop_vk_surface < create_gl_surface, "Vulkan surface must drop before EGL surface creation: {events:?}");
    drop(res);
}

#[test]
fn select_android_gpu_and_surface_rejects_mixed_backend_and_unsupported_surface() {
    // Mixed backend: Vulkan surface returned a GL adapter -> drop GPU then surface before trying GL.
    let log = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let res = select_android_gpu_and_surface(
        &crate::gpu::backend::ANDROID_SURFACE_BACKENDS,
        |backend| DropLog::new(&log, format!("instance:{backend:?}")),
        |_, backend| Ok(DropLog::new(&log, format!("surface:{backend:?}"))),
        |_, _, backend| {
            let gpu = DropLog::new(&log, format!("gpu:{backend:?}"));
            Ok((gpu, rune_gpu::Backend::Gl, true))
        },
    );
    assert!(res.is_ok(), "matching GL attempt must succeed after rejecting mismatched Vulkan/GL pairing");
    let events = log.borrow().clone();
    let drop_vk_gpu = events.iter().position(|e| e == "drop:gpu:Backends(VULKAN)").expect("mismatched GPU dropped");
    let drop_vk_surf = events.iter().position(|e| e == "drop:surface:Backends(VULKAN)").expect("mismatched surface dropped");
    let create_gl_surf = events.iter().position(|e| e == "create:surface:Backends(GL)").expect("GL surface created");
    assert!(drop_vk_gpu < drop_vk_surf, "failed GPU must drop before its surface: {events:?}");
    assert!(drop_vk_surf < create_gl_surf, "mismatched surface must drop before next backend: {events:?}");
    drop(res);

    // Unsupported surface on Vulkan is rejected with a clear message.
    let unsupported_err = select_android_gpu_and_surface(
        &[rune_gpu::Backends::VULKAN],
        |b| b,
        |_, _| Ok(()),
        |_, _, _| Ok(((), rune_gpu::Backend::Vulkan, false)),
    )
    .expect_err("unsupported surface must be rejected");
    assert!(unsupported_err.contains("does not support ANativeWindow surface"), "{unsupported_err}");
}

#[test]
fn select_android_gpu_and_surface_rejects_combined_or_empty_masks_and_reports_all_errors() {
    let mut created_surfaces = 0usize;
    let err = select_android_gpu_and_surface::<rune_gpu::Backends, (), ()>(
        &[rune_gpu::Backends::all(), rune_gpu::Backends::VULKAN | rune_gpu::Backends::GL, rune_gpu::Backends::empty()],
        |b| b,
        |_, _| {
            created_surfaces += 1;
            Ok(())
        },
        |_, _, _| Ok(((), rune_gpu::Backend::Vulkan, true)),
    )
    .expect_err("non-single-backend masks must be rejected");
    assert_eq!(created_surfaces, 0, "mixed backend masks must never create an ANativeWindow surface");
    assert!(err.contains("expected a single backend mask"), "{err}");

    let both_failed = select_android_gpu_and_surface::<rune_gpu::Backends, (), ()>(
        &crate::gpu::backend::ANDROID_SURFACE_BACKENDS,
        |b| b,
        |_, _| Ok(()),
        |_, _, backend| {
            if backend == rune_gpu::Backends::VULKAN {
                Err("vk-missing".into())
            } else {
                Err("egl-bad-alloc".into())
            }
        },
    )
    .expect_err("failure of both Vulkan and GL must return Err");
    assert!(both_failed.contains("vk-missing"), "{both_failed}");
    assert!(both_failed.contains("egl-bad-alloc"), "{both_failed}");
}

#[test]
fn android_backend_instance_cache_isolates_vulkan_and_gl_instances() {
    let mut cache: Vec<(rune_gpu::Backends, bool, usize)> = Vec::new();
    let mut next_id = 0usize;
    let mut fetch = |backend: rune_gpu::Backends| {
        crate::gpu::health::cached_instance(&mut cache, backend, false, |_| true, || {
            next_id += 1;
            (next_id, false)
        })
    };

    let vk_first = fetch(rune_gpu::Backends::VULKAN);
    let gl_first = fetch(rune_gpu::Backends::GL);
    let vk_second = fetch(rune_gpu::Backends::VULKAN);
    let gl_second = fetch(rune_gpu::Backends::GL);

    assert_ne!(vk_first, gl_first, "Vulkan and GL must use separate cached wgpu instances");
    assert_eq!(vk_first, vk_second, "repeat Vulkan lookup must reuse cached instance");
    assert_eq!(gl_first, gl_second, "repeat GL lookup must reuse cached instance");
    assert_eq!(next_id, 2);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn android_choreographer_pacing_prefers_mailbox_without_tearing_fallback() {
    use super::ANDROID_FRAME_CALLBACK_PACED;
    use rune_gpu::PresentMode::{AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

    assert!(ANDROID_FRAME_CALLBACK_PACED, "RuneView drives every frame from Choreographer");
    assert_eq!(crate::window::present_mode(&[Mailbox, Fifo], ANDROID_FRAME_CALLBACK_PACED), Mailbox);
    assert_eq!(crate::window::present_mode(&[Fifo, Mailbox], ANDROID_FRAME_CALLBACK_PACED), Mailbox);
    assert_eq!(
        crate::window::present_mode(&[Immediate, Mailbox, Fifo, FifoRelaxed], ANDROID_FRAME_CALLBACK_PACED),
        Mailbox,
    );
    // Without Mailbox (e.g. GLES or FIFO-only Vulkan drivers), never pick Immediate or FifoRelaxed.
    assert_eq!(crate::window::present_mode(&[Fifo], ANDROID_FRAME_CALLBACK_PACED), AutoVsync);
    assert_eq!(crate::window::present_mode(&[Fifo, Immediate], ANDROID_FRAME_CALLBACK_PACED), AutoVsync);
    assert_eq!(crate::window::present_mode(&[FifoRelaxed, Fifo], ANDROID_FRAME_CALLBACK_PACED), AutoVsync);
    assert_eq!(crate::window::present_mode(&[], ANDROID_FRAME_CALLBACK_PACED), AutoVsync);
}

#[test]
fn android_present_offload_policy_guards_vulkan_plain_healthy_frames() {
    use super::{can_offload_present, can_offload_present_with, can_offload_surface_present};

    assert!(can_offload_present(rune_gpu::Backend::Vulkan, true, false));
    assert!(can_offload_present_with(rune_gpu::Backend::Vulkan, true, false, false));
    assert!(!can_offload_present_with(rune_gpu::Backend::Vulkan, true, false, true), "RUNE_SYNC_PRESENT forces inline submit/present on Android");
    assert!(!can_offload_present(rune_gpu::Backend::Gl, true, false), "GLES stays inline to avoid EGL thread-context contention");
    assert!(!can_offload_present(rune_gpu::Backend::Vulkan, false, false), "non-plain submits with pending video waits stay inline");
    assert!(!can_offload_present(rune_gpu::Backend::Vulkan, true, true), "lost GPU devices stay inline");
    assert!(!can_offload_present(rune_gpu::Backend::Noop, true, false));

    // First frame on every newly attached surface stays inline so slow software Vulkan completes
    // submit + present before on_ready and warm_effects() run; steady-state frames still offload.
    assert!(!can_offload_surface_present(rune_gpu::Backend::Vulkan, true, false, false));
    assert!(can_offload_surface_present(rune_gpu::Backend::Vulkan, true, false, true));
    assert!(!can_offload_surface_present(rune_gpu::Backend::Gl, true, false, true));
    assert!(!can_offload_surface_present(rune_gpu::Backend::Vulkan, false, false, true));
    assert!(!can_offload_surface_present(rune_gpu::Backend::Vulkan, true, true, true));
}

#[test]
fn android_present_offload_keeps_non_plain_submit_inline_and_offloads_present() {
    use super::present::{PresentOffload, select_present_offload, select_present_offload_with};

    assert_eq!(
        select_present_offload_with(rune_gpu::Backend::Vulkan, true, false, true, false),
        PresentOffload::SubmitAndPresent,
    );
    assert_eq!(
        select_present_offload_with(rune_gpu::Backend::Vulkan, false, false, true, false),
        PresentOffload::PresentOnly,
        "imported-video frames keep submit_tracked inline and still offload vkQueuePresentKHR",
    );
    assert_eq!(
        select_present_offload_with(rune_gpu::Backend::Vulkan, false, false, false, false),
        PresentOffload::Inline,
        "first frame on a newly attached surface stays inline",
    );
    assert_eq!(
        select_present_offload_with(rune_gpu::Backend::Vulkan, false, false, true, true),
        PresentOffload::Inline,
        "RUNE_SYNC_PRESENT forces inline present",
    );
    assert_eq!(
        select_present_offload_with(rune_gpu::Backend::Vulkan, false, true, true, false),
        PresentOffload::Inline,
        "lost GPU stays inline",
    );
    assert_eq!(
        select_present_offload(rune_gpu::Backend::Gl, false, false, true),
        PresentOffload::Inline,
    );
    assert_eq!(
        select_present_offload(rune_gpu::Backend::Noop, false, false, true),
        PresentOffload::Inline,
    );
}

#[test]
fn select_android_gpu_and_surface_configured_falls_back_to_gl_after_vulkan_configure_oom() {
    let log = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let active_surfaces = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let max_concurrent_surfaces = std::cell::Cell::new(0usize);

    struct TrackedSurface {
        _drop: DropLog,
        active: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl Drop for TrackedSurface {
        fn drop(&mut self) {
            self.active.set(self.active.get() - 1);
        }
    }

    let res = super::select_android_gpu_and_surface_configured(
        &crate::gpu::backend::ANDROID_SURFACE_BACKENDS,
        |backend| DropLog::new(&log, format!("instance:{backend:?}")),
        |_, backend| {
            let next = active_surfaces.get() + 1;
            active_surfaces.set(next);
            max_concurrent_surfaces.set(max_concurrent_surfaces.get().max(next));
            Ok(TrackedSurface {
                _drop: DropLog::new(&log, format!("surface:{backend:?}")),
                active: std::rc::Rc::clone(&active_surfaces),
            })
        },
        |_, _, backend| {
            let actual = if backend == rune_gpu::Backends::VULKAN {
                rune_gpu::Backend::Vulkan
            } else {
                rune_gpu::Backend::Gl
            };
            Ok((DropLog::new(&log, format!("gpu:{backend:?}")), actual, true))
        },
        |_, _, backend| {
            if backend == rune_gpu::Backends::VULKAN {
                Err("the GPU device was lost (576x1280, Rgba8Unorm, Auto, Mailbox)".into())
            } else {
                Ok("gles-swapchain")
            }
        },
    );

    let (gpu, _surface, configured) = res.expect("GLES fallback must succeed after Vulkan configure OOM");
    assert_eq!(gpu.label, "gpu:Backends(GL)");
    assert_eq!(configured, "gles-swapchain");
    assert_eq!(
        max_concurrent_surfaces.get(),
        1,
        "Vulkan surface must be torn down before GLES creates a surface on ANativeWindow"
    );

    let events = log.borrow().clone();
    let drop_vk_surf = events.iter().position(|e| e == "drop:surface:Backends(VULKAN)").expect("Vulkan surface dropped");
    let drop_vk_gpu = events.iter().position(|e| e == "drop:gpu:Backends(VULKAN)").expect("Vulkan GPU dropped");
    let drop_vk_inst = events.iter().position(|e| e == "drop:instance:Backends(VULKAN)").expect("Vulkan instance dropped");
    let create_gl_inst = events.iter().position(|e| e == "create:instance:Backends(GL)").expect("GL instance created");
    let create_gl_surf = events.iter().position(|e| e == "create:surface:Backends(GL)").expect("GL surface created");
    assert!(drop_vk_surf < drop_vk_gpu, "failed Vulkan surface must drop before its GPU: {events:?}");
    assert!(drop_vk_gpu < drop_vk_inst, "failed Vulkan GPU must drop before its instance: {events:?}");
    assert!(drop_vk_inst < create_gl_inst, "Vulkan handles must drop before GL probe starts: {events:?}");
    assert!(drop_vk_surf < create_gl_surf, "Vulkan surface must drop before EGL attaches: {events:?}");
}

#[test]
fn select_android_gpu_and_surface_configured_keeps_healthy_vulkan_and_reports_all_failures() {
    // Healthy Vulkan configure succeeds without probing GL.
    let mut probed = Vec::new();
    let (gpu, surface, configured) = super::select_android_gpu_and_surface_configured(
        &crate::gpu::backend::ANDROID_SURFACE_BACKENDS,
        |backend| {
            probed.push(backend);
            backend
        },
        |_, backend| Ok(format!("surface:{backend:?}")),
        |_, _, backend| Ok((format!("gpu:{backend:?}"), rune_gpu::Backend::Vulkan, true)),
        |_, _, backend| Ok(format!("configured:{backend:?}")),
    )
    .expect("healthy Vulkan must succeed");
    assert_eq!(probed, [rune_gpu::Backends::VULKAN]);
    assert_eq!(gpu, "gpu:Backends(VULKAN)");
    assert_eq!(surface, "surface:Backends(VULKAN)");
    assert_eq!(configured, "configured:Backends(VULKAN)");

    // Both Vulkan and GL configure failures report both errors and leave zero active surfaces.
    let active = std::rc::Rc::new(std::cell::Cell::new(0usize));
    #[derive(Debug)]
    struct ActiveGuard(std::rc::Rc<std::cell::Cell<usize>>);
    impl Drop for ActiveGuard {
        fn drop(&mut self) {
            self.0.set(self.0.get() - 1);
        }
    }
    let err = super::select_android_gpu_and_surface_configured::<_, _, _, ()>(
        &crate::gpu::backend::ANDROID_SURFACE_BACKENDS,
        |b| b,
        |_, _| {
            active.set(active.get() + 1);
            Ok(ActiveGuard(std::rc::Rc::clone(&active)))
        },
        |_, _, backend| {
            let actual = if backend == rune_gpu::Backends::VULKAN { rune_gpu::Backend::Vulkan } else { rune_gpu::Backend::Gl };
            Ok(((), actual, true))
        },
        |_, _, backend| {
            if backend == rune_gpu::Backends::VULKAN {
                Err("vkCreateSwapchainKHR OOM".into())
            } else {
                Err("eglCreateWindowSurface failed".into())
            }
        },
    )
    .expect_err("all configure failures must return Err");
    assert_eq!(active.get(), 0, "all failed surfaces must be dropped");
    assert!(err.contains("vkCreateSwapchainKHR OOM"), "{err}");
    assert!(err.contains("eglCreateWindowSurface failed"), "{err}");
}

#[test]
fn report_android_backend_fallback_emits_degraded_gpu_adapter_fallback_diagnostic() {
    use rune_core::diagnostic::{DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, tap_diagnostics};
    use std::sync::{Arc, Mutex};

    let tid = std::thread::current().id();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _guard = tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            sink.lock().unwrap().push((
                diag.subsystem(),
                diag.severity(),
                diag.code(),
                diag.message().to_owned(),
            ));
        }
    });

    super::report_android_backend_fallback(
        rune_gpu::Backends::GL,
        "Vulkan: the GPU device was lost (576x1280, Rgba8Unorm, Auto, Mailbox)",
    );

    let list = seen.lock().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].0, DiagnosticSubsystem::Gpu);
    assert_eq!(list[0].1, DiagnosticSeverity::Degraded);
    assert_eq!(list[0].2, DiagnosticCode::GpuAdapterFallback);
    assert!(list[0].3.contains("Backends(GL)"), "{}", list[0].3);
    assert!(list[0].3.contains("the GPU device was lost"), "{}", list[0].3);
}

#[test]
fn resolve_android_prewarm_effects_defaults_hardware_vulkan_to_all_and_honors_opt_out() {
    use crate::platform::android::prewarm::resolve_android_prewarm_effects;
    use crate::PrewarmEffects;
    use rune_gpu::{Backend, DeviceType};

    // Unconfigured app defaults to primary ALL (without SECONDARY) on Android hardware Vulkan.
    let expected_android = PrewarmEffects::ALL;
    for dt in [
        DeviceType::IntegratedGpu,
        DeviceType::DiscreteGpu,
        DeviceType::Other,
        DeviceType::VirtualGpu,
    ] {
        assert_eq!(
            resolve_android_prewarm_effects(PrewarmEffects::NONE, false, Backend::Vulkan, dt),
            expected_android,
            "unconfigured Android Vulkan ({dt:?}) must default to ALL",
        );
    }

    // Explicit opt-out (`prewarm_effects(false)` / `PrewarmEffects::NONE`) is honored.
    assert_eq!(
        resolve_android_prewarm_effects(
            PrewarmEffects::NONE,
            true,
            Backend::Vulkan,
            DeviceType::IntegratedGpu,
        ),
        PrewarmEffects::NONE,
    );

    // Explicit subset is preserved on both Vulkan and GLES hardware.
    let subset = PrewarmEffects::ISOLATION | PrewarmEffects::BACKDROP_BLUR;
    assert_eq!(
        resolve_android_prewarm_effects(subset, true, Backend::Vulkan, DeviceType::IntegratedGpu),
        subset,
    );
    assert_eq!(
        resolve_android_prewarm_effects(subset, true, Backend::Gl, DeviceType::IntegratedGpu),
        subset,
    );

    // GLES fallback keeps default NONE when unconfigured to avoid single-context EGL contention.
    assert_eq!(
        resolve_android_prewarm_effects(
            PrewarmEffects::NONE,
            false,
            Backend::Gl,
            DeviceType::IntegratedGpu,
        ),
        PrewarmEffects::NONE,
    );

    // Software CPU adapters (e.g. SwiftShader) always skip speculative effect prewarm.
    for (req, explicit) in [
        (PrewarmEffects::NONE, false),
        (PrewarmEffects::ALL, true),
        (subset, true),
    ] {
        assert_eq!(
            resolve_android_prewarm_effects(req, explicit, Backend::Vulkan, DeviceType::Cpu),
            PrewarmEffects::NONE,
        );
    }
}

#[test]
fn android_page_entry_preserves_prewarm_effects_and_prewarm_shaders() {
    use crate::platform::android::page::PageEntry;
    use crate::app::shared_runtime::SharedWindowDefaults;
    use crate::runtime::SharedState;
    use crate::window::WindowHandle;
    use crate::{App, AppSpec, PrewarmEffects, ShaderSpec, SharedWindowSpec, WindowSpec, el};

    let shader_a = ShaderSpec::new(
        "@fragment fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> { return rune_sample(in.uv); }",
    );
    let shader_b = ShaderSpec::new(
        "@fragment fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> { return rune_sample(in.uv) * 0.5; }",
    );
    let mk_spec = || AppSpec::new("Test", (360.0, 800.0), || (), |_, _| el());

    // 1. Default WindowSpec: unconfigured prewarm_effects (explicit == false) and empty shaders.
    let default_entry = PageEntry::from_spec(WindowSpec::new("root", mk_spec()), None, false);
    assert_eq!(default_entry.0.prewarm_effects(), (PrewarmEffects::NONE, false));
    assert!(default_entry.0.prewarm_shaders().is_empty());

    // 2. Explicit opt-out (`prewarm_effects(false)`) preserves explicit == true.
    let opt_out = WindowSpec::new("opt-out", mk_spec()).prewarm_effects(false);
    let opt_out_entry = PageEntry::from_spec(opt_out, None, false);
    assert_eq!(opt_out_entry.0.prewarm_effects(), (PrewarmEffects::NONE, true));

    // 3. Explicit subset + custom prewarm_shaders survive PageEntry::from_spec (deduped).
    let subset = PrewarmEffects::ISOLATION | PrewarmEffects::LAYER_BLUR;
    let configured = WindowSpec::new("configured", mk_spec())
        .prewarm_effects(subset)
        .prewarm_shaders([shader_a.clone(), shader_a.clone(), shader_b.clone()]);
    let configured_entry = PageEntry::from_spec(configured, None, false);
    assert_eq!(configured_entry.0.prewarm_effects(), (subset, true));
    assert_eq!(
        configured_entry.0.prewarm_shaders(),
        &[shader_a.clone(), shader_b.clone()],
    );

    // 4. Shared secondary page inherits App defaults and honors per-window shader overrides.
    let app = App::new(mk_spec())
        .prewarm_effects(PrewarmEffects::BACKDROP_BLUR)
        .prewarm_shaders([shader_a.clone()]);
    let shared_state = SharedState::new(());
    shared_state.set_defaults_any(Box::new(SharedWindowDefaults::from_app(&app)));

    let inherited_spec =
        SharedWindowSpec::new("sec-inherit", "Sec", (360.0, 800.0), |_: &(), _| el());
    let inherited = PageEntry::from_shared_spec(
        inherited_spec,
        std::rc::Rc::clone(&shared_state),
        WindowHandle::new("sec-inherit"),
    );
    assert_eq!(inherited.0.prewarm_effects(), (PrewarmEffects::BACKDROP_BLUR, true));
    assert_eq!(inherited.0.prewarm_shaders(), &[shader_a]);

    let override_spec =
        SharedWindowSpec::new("sec-override", "Sec", (360.0, 800.0), |_: &(), _| el())
            .prewarm_shaders([shader_b.clone()]);
    let overridden = PageEntry::from_shared_spec(
        override_spec,
        shared_state,
        WindowHandle::new("sec-override"),
    );
    assert_eq!(overridden.0.prewarm_effects(), (PrewarmEffects::BACKDROP_BLUR, true));
    assert_eq!(overridden.0.prewarm_shaders(), &[shader_b]);
}

#[test]
fn can_skip_unchanged_before_acquire_requires_presented_non_compositor_healthy_surface() {
    use super::can_skip_unchanged_before_acquire;

    assert!(!can_skip_unchanged_before_acquire(false, false, false), "first frame before presented must draw");
    assert!(can_skip_unchanged_before_acquire(true, false, false), "steady-state UI surface or idle compositor may skip unchanged frames");
    assert!(!can_skip_unchanged_before_acquire(true, true, false), "active compositor must not skip");
    assert!(!can_skip_unchanged_before_acquire(true, false, true), "lost GPU must not skip");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn android_present_mode_forwards_builder_and_ignores_env_and_no_vsync() {
    use super::ANDROID_FRAME_CALLBACK_PACED;
    use crate::platform::android::page::PageEntry;
    use crate::app::shared_runtime::SharedWindowDefaults;
    use crate::runtime::SharedState;
    use crate::window::{WindowHandle, resolve_present_mode};
    use crate::{App, AppSpec, SharedWindowSpec, WindowSpec, el};
    use rune_gpu::PresentMode::{AutoNoVsync, AutoVsync, Fifo, FifoRelaxed, Immediate, Mailbox};

    let mk_spec = || AppSpec::new("Test", (360.0, 800.0), || (), |_, _| el());

    // 1. PageEntry preserves App/WindowSpec present_mode and SharedWindowSpec inheritance/clearing.
    let default_entry = PageEntry::from_spec(WindowSpec::new("root", mk_spec()), None, false);
    assert_eq!(default_entry.0.present_mode(), None);

    let fifo_entry = PageEntry::from_spec(WindowSpec::new("fifo", mk_spec()).present_mode(Fifo), None, false);
    assert_eq!(fifo_entry.0.present_mode(), Some(Fifo));

    let app = App::new(mk_spec()).present_mode(Fifo);
    let shared_state = SharedState::new(());
    shared_state.set_defaults_any(Box::new(SharedWindowDefaults::from_app(&app)));

    let inherited = PageEntry::from_shared_spec(
        SharedWindowSpec::new("s1", "S1", (360.0, 800.0), |_: &(), _| el()),
        std::rc::Rc::clone(&shared_state),
        WindowHandle::new("s1"),
    );
    assert_eq!(inherited.0.present_mode(), Some(Fifo));

    let cleared = PageEntry::from_shared_spec(
        SharedWindowSpec::new("s2", "S2", (360.0, 800.0), |_: &(), _| el()).vsync(true),
        std::rc::Rc::clone(&shared_state),
        WindowHandle::new("s2"),
    );
    assert_eq!(cleared.0.present_mode(), None);

    let overridden = PageEntry::from_shared_spec(
        SharedWindowSpec::new("s3", "S3", (360.0, 800.0), |_: &(), _| el()).present_mode(Mailbox),
        shared_state,
        WindowHandle::new("s3"),
    );
    assert_eq!(overridden.0.present_mode(), Some(Mailbox));

    // 2. Android surface policy (`ANDROID_FRAME_CALLBACK_PACED = true`, `allow_no_vsync = false`):
    //    honors supported Fifo/Mailbox/AutoVsync builder requests, ignores env overrides and
    //    Immediate/AutoNoVsync, and keeps default Mailbox when unset.
    let modes = &[Mailbox, Fifo, Immediate][..];
    assert_eq!(resolve_present_mode(modes, ANDROID_FRAME_CALLBACK_PACED, true, None, None, None, false, 2), Mailbox);
    assert_eq!(resolve_present_mode(modes, ANDROID_FRAME_CALLBACK_PACED, true, Some(Fifo), None, None, false, 2), Fifo);
    assert_eq!(resolve_present_mode(modes, ANDROID_FRAME_CALLBACK_PACED, true, Some(Mailbox), None, None, false, 2), Mailbox);
    assert_eq!(resolve_present_mode(modes, ANDROID_FRAME_CALLBACK_PACED, true, Some(AutoVsync), None, None, false, 2), AutoVsync);
    assert_eq!(resolve_present_mode(modes, ANDROID_FRAME_CALLBACK_PACED, true, Some(FifoRelaxed), None, None, false, 2), AutoVsync);
    assert_eq!(resolve_present_mode(modes, ANDROID_FRAME_CALLBACK_PACED, true, Some(Fifo), Some(Immediate), Some(false), false, 2), Fifo);
    assert_eq!(resolve_present_mode(modes, ANDROID_FRAME_CALLBACK_PACED, false, Some(Immediate), Some(Fifo), Some(false), false, 2), Mailbox);
    assert_eq!(resolve_present_mode(modes, ANDROID_FRAME_CALLBACK_PACED, false, Some(AutoNoVsync), None, None, false, 2), Mailbox);
}

#[test]
fn android_prepare_draw_reuses_cached_swapchain_view() {
    let draw = include_str!("surface/draw.rs").replace("\r\n", "\n");
    assert!(
        draw.contains(
            "#[cfg(not(feature = \"test-gpu-noop\"))]\n            let target = frame.cached_view(view_format);"
        ),
        "Android prepare_draw must reuse SurfaceTexture::cached_view on Vulkan",
    );
    assert!(
        draw.contains(
            "#[cfg(feature = \"test-gpu-noop\")]\n            let target = frame.texture.create_view("
        ),
        "Android prepare_draw must only call frame.texture.create_view under test-gpu-noop",
    );
    assert_eq!(
        draw.matches("frame.texture.create_view(").count(),
        1,
        "Android draw.rs must not create an uncached swapchain view on the Vulkan path",
    );
}

#[test]
fn android_present_wait_budget_clamps_two_refresh_intervals_and_sanitizes_invalid_hz() {
    use std::time::Duration;
    use super::present::{ACQUIRE_TIMEOUT, PRESENT_WAIT_DEFAULT, present_wait_budget};

    assert_eq!(ACQUIRE_TIMEOUT, Duration::from_millis(4));
    assert_eq!(present_wait_budget(Some(120.0)), Duration::from_millis(24));
    assert_eq!(present_wait_budget(Some(90.0)), Duration::from_millis(24));
    assert_eq!(present_wait_budget(Some(60.0)), Duration::from_millis(33));
    assert_eq!(present_wait_budget(Some(50.0)), Duration::from_millis(40));
    assert_eq!(present_wait_budget(Some(30.0)), Duration::from_millis(50));
    assert_eq!(present_wait_budget(Some(1e-300)), Duration::from_millis(50));
    for bad in [None, Some(0.0), Some(-60.0), Some(f64::NAN), Some(f64::INFINITY), Some(f64::NEG_INFINITY)] {
        assert_eq!(present_wait_budget(bad), PRESENT_WAIT_DEFAULT, "hz={bad:?}");
    }
}

#[test]
fn android_draw_bounds_present_wait_and_swapchain_acquire() {
    let draw = include_str!("surface/draw.rs").replace("\r\n", "\n");
    assert!(!draw.contains("self.wait_present()"), "draw.rs must not block unboundedly on wait_present");
    assert_eq!(draw.matches("self.wait_present_bounded(present_wait_budget(refresh_hz))").count(), 2);
    assert!(draw.contains("set_next_acquire_timeout(Some(ACQUIRE_TIMEOUT))"));
    assert!(draw.contains("set_next_acquire_timeout(None)"));
    assert!(draw.contains("if self.reblend_timed_out && missed == Missed::Unconfigured"));
}
