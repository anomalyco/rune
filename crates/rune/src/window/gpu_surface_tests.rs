use super::*;

/// A GPU-free wgpu instance.
#[cfg(all(target_os = "linux", feature = "test-gpu-noop"))]
fn noop_instance() -> rune_gpu::Instance {
    let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = rune_gpu::Backends::NOOP;
    descriptor.backend_options.noop.enable = true;
    rune_gpu::Instance::new(descriptor)
}

/// A GPU on wgpu's noop backend: its device takes anything and refuses every surface.
#[cfg(all(target_os = "linux", feature = "test-gpu-noop"))]
#[allow(unsafe_code)]
fn noop_gpu(instance: &rune_gpu::Instance) -> (Gpu, rune_gpu::Surface<'static>) {
    use std::num::NonZeroU32;
    use std::ptr::NonNull;
    use winit::raw_window_handle::{RawDisplayHandle, RawWindowHandle, XcbDisplayHandle, XcbWindowHandle};
    // SAFETY: `instance` uses only wgpu's NOOP backend, which never dereferences the raw handles.
    let surface = unsafe {
        instance.create_surface_unsafe(rune_gpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(RawDisplayHandle::Xcb(XcbDisplayHandle::new(Some(NonNull::dangling()), 0))),
            raw_window_handle: RawWindowHandle::Xcb(XcbWindowHandle::new(NonZeroU32::new(1).unwrap())),
        })
    }
    .unwrap();
    let adapter = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default())).unwrap();
    let (device, queue) = rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default())).unwrap();
    (Gpu::from_device(instance.clone(), adapter, device, queue), surface)
}

/// What the noop backend takes for a surface: the format the test configures it in.
#[cfg(all(target_os = "linux", feature = "test-gpu-noop"))]
fn noop_config() -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width: 200,
        height: 80,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::PreMultiplied,
        view_formats: vec![],
        color_space: Default::default(),
    }
}

/// A surface that refuses its configuration reports it as an error its owner can drop, not a
/// panic in wgpu's default handler that takes the app's every window with it.
#[cfg(all(target_os = "linux", feature = "test-gpu-noop"))]
#[test]
fn a_refused_surface_configuration_is_an_error_not_a_panic() {
    let instance = noop_instance();
    let (gpu, surface) = noop_gpu(&instance);
    let config = noop_config();
    let error = configure(&surface, &gpu, &config).unwrap_err();
    assert!(error.starts_with("Validation Error: In Surface::configure"), "{error}");
    assert!(error.ends_with("(200x80, Bgra8UnormSrgb, PreMultiplied, AutoVsync)"), "{error}");
}

/// A surface whose configuration failed has no presentation, and wgpu panics
/// ("Surface is not configured for presentation") on the drawable Rune would ask it for. The
/// acquire reports the miss instead, and the window makes a surface and device before its next
/// frame (a panic seen after Modern Standby).
#[cfg(all(target_os = "linux", feature = "test-gpu-noop"))]
#[test]
fn a_surface_with_no_presentation_is_never_asked_for_a_drawable() {
    let instance = noop_instance();
    let (gpu, surface) = noop_gpu(&instance);
    let config = noop_config();
    configure(&surface, &gpu, &config).expect_err("the noop surface refuses its configuration");
    let mut meter = SurfaceMeter::new("unconfigured", Arc::default());
    assert_eq!(acquire(&surface, &gpu, &config, false, 1, &mut meter), Err(Missed::Unconfigured));
    assert_eq!(meter.totals().failed(), 1, "the miss is counted");
}

/// `Device::destroy` only marks the device invalid: its lost callback runs when the device next
/// maintains itself, which `configure` does with a poll. Without that poll the surface gets no
/// presentation while `is_lost` still reads false, `configure` says Ok, and the drawable the next
/// frame asks for panics ("Surface is not configured for presentation").
#[cfg(all(target_os = "linux", feature = "test-gpu-noop"))]
#[test]
fn a_destroyed_device_that_has_not_reported_its_loss_is_not_configured() {
    let instance = noop_instance();
    let (gpu, surface) = noop_gpu(&instance);
    let config = noop_config();
    gpu.device.destroy();
    assert!(!gpu.is_lost(), "the callback waits for the device's next maintain");
    let error = configure(&surface, &gpu, &config).unwrap_err();
    assert!(error.starts_with("the GPU device was lost"), "{error}");
    assert!(gpu.is_lost());
    let mut meter = SurfaceMeter::new("destroyed", Arc::default());
    assert_eq!(acquire(&surface, &gpu, &config, true, 1, &mut meter), Err(Missed::Unconfigured));
}

/// Repeated losses within 5 minutes fall back from hardware to software after `SURFACE_TRIES`
/// losses and give up after `SURFACE_TRIES` software losses; one loss is forgiven per 5 minutes
/// elapsed, and a pinned adapter (`WGPU_ADAPTER_NAME`) never switches to software.
#[test]
fn surface_replacements_give_up_after_a_bounded_number_of_tries() {
    use std::time::Duration;
    use crate::gpu::fallback::{FORGIVE_LOSS, GpuMode, Policy};
    use super::surface::win::{SurfaceStep, SURFACE_TRIES};

    // 1. Automatic + software available: 3 hardware losses 10 s apart switch to Software, then
    // 3 software losses give up, with growing backoff waits across consecutive failures.
    let mut now = crate::time::now();
    let mut retries = SurfaceRetries::default();
    assert_eq!(retries.attempt(now, Policy::Automatic, true), SurfaceStep::Replace { mode: GpuMode::Hardware, switched_to_software: false });
    let w1 = retries.retry(now, Policy::Automatic, true).expect("wait after 1st hardware loss") - now;
    now += Duration::from_secs(10);
    assert_eq!(retries.attempt(now, Policy::Automatic, true), SurfaceStep::Replace { mode: GpuMode::Hardware, switched_to_software: false });
    let w2 = retries.retry(now, Policy::Automatic, true).expect("wait after 2nd hardware loss") - now;
    assert!(w2 > w1, "backoff must grow across consecutive losses: {w1:?} -> {w2:?}");
    now += Duration::from_secs(10);
    assert_eq!(retries.attempt(now, Policy::Automatic, true), SurfaceStep::Replace { mode: GpuMode::Software, switched_to_software: true });
    assert_eq!(retries.failures(now), 0);
    assert_eq!(retries.mode(), Some(GpuMode::Software));

    for expected in 1..SURFACE_TRIES {
        now += Duration::from_secs(10);
        assert_eq!(retries.attempt(now, Policy::Automatic, true), SurfaceStep::Replace { mode: GpuMode::Software, switched_to_software: false });
        assert_eq!(retries.failures(now), expected);
    }
    now += Duration::from_secs(10);
    assert_eq!(retries.attempt(now, Policy::Automatic, true), SurfaceStep::GiveUp);
    assert_eq!(retries.retry(now, Policy::Automatic, true), None);

    // 2. Forgiveness: 1 loss + >5 min healthy forgives that loss and stays on Hardware.
    let mut t = crate::time::now();
    let mut forgiven = SurfaceRetries::default();
    assert_eq!(forgiven.attempt(t, Policy::Automatic, true), SurfaceStep::Replace { mode: GpuMode::Hardware, switched_to_software: false });
    assert_eq!(forgiven.failures(t), 1);
    t += FORGIVE_LOSS + Duration::from_secs(1);
    assert_eq!(forgiven.failures(t), 0);
    assert_eq!(forgiven.attempt(t, Policy::Automatic, true), SurfaceStep::Replace { mode: GpuMode::Hardware, switched_to_software: false });
    assert_eq!(forgiven.failures(t), 1);
    assert_eq!(forgiven.mode(), Some(GpuMode::Hardware));
}

/// A pinned adapter (`WGPU_ADAPTER_NAME`) or a platform without a software adapter never switches
/// to software and gives up on the 3rd loss within the forgiveness window.
#[test]
fn a_surface_lost_after_every_replacement_gives_up_after_the_tries() {
    use std::time::Duration;
    use crate::gpu::fallback::{GpuMode, Policy};
    use super::surface::win::{SurfaceStep, SURFACE_TRIES};

    for (policy, software_available) in [(Policy::Pinned, true), (Policy::Automatic, false)] {
        let mut now = crate::time::now();
        let mut retries = SurfaceRetries::default();
        let mut replaced = 0u8;
        while let SurfaceStep::Replace { mode, switched_to_software } = retries.attempt(now, policy, software_available) {
            assert_eq!(mode, GpuMode::Hardware, "must never switch to software for policy={policy:?}, software_available={software_available}");
            assert!(!switched_to_software);
            replaced += 1;
            now += Duration::from_secs(10);
            assert!(replaced < 10, "must give up after a bounded number of losses");
        }
        assert_eq!(replaced, SURFACE_TRIES - 1, "two hardware replacements before the 3rd loss gives up");
        assert_eq!(retries.attempt(now, policy, software_available), SurfaceStep::GiveUp);
    }
}

/// A device that went away (a driver reset, a GPU removed, Windows' Modern Standby) configures
/// nothing, and wgpu drops the `DeviceLost` that would say so: `configure` reports the lost
/// device itself, and no drawable is ever asked of it.
#[cfg(all(target_os = "linux", feature = "test-gpu-noop"))]
#[test]
fn a_lost_device_is_reported_and_never_drawn_with() {
    let instance = noop_instance();
    let (gpu, surface) = noop_gpu(&instance);
    let config = noop_config();
    assert!(!gpu.is_lost());
    gpu.device.destroy();
    // wgpu loses a destroyed device once its queues drain, when the device next maintains itself.
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).ok();
    assert!(gpu.is_lost(), "the device's lost callback marks it");
    let error = configure(&surface, &gpu, &config).unwrap_err();
    assert!(error.starts_with("the GPU device was lost"), "{error}");
    let mut meter = SurfaceMeter::new("lost", Arc::default());
    assert_eq!(acquire(&surface, &gpu, &config, true, 1, &mut meter), Err(Missed::Unconfigured));
    assert_eq!(meter.totals().failed(), 1, "a lost device is a miss, not a panic");
}

/// Each Rune GPU has its own wgpu instance, and wgpu compares devices by an id each instance
/// numbers from the start, so a new GPU's device equals the old one's. A renderer's device key
/// tells them apart, so a compositor keeping resources by it remakes them.
#[cfg(all(target_os = "linux", feature = "test-gpu-noop"))]
#[test]
fn a_new_gpus_device_equals_the_old_one_but_its_key_differs() {
    let device = || {
        let adapter = rune_core::task::block_on(noop_instance().request_adapter(&rune_gpu::RequestAdapterOptions::default())).unwrap();
        rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default())).unwrap().0
    };
    let (old, new) = (device(), device());
    assert_ne!(old, new, "direct rune-gpu devices carry distinct monotonic DeviceKeys");
    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    let (old, new) = (crate::render::Renderer::new(&old, format), crate::render::Renderer::new(&new, format));
    assert_ne!(old.device_key(), new.device_key());
}

/// The surface alpha mode is the one a window had before the frame existed, unless only a frame's
/// corner pixels need it: then it takes premultiplied alpha alone, or stays opaque.
#[test]
fn the_surface_alpha_mode_follows_what_the_window_asked_for() {
    use crate::window::host::create::alpha_mode;
    use rune_gpu::CompositeAlphaMode::{Inherit, Opaque, PostMultiplied, PreMultiplied};

    // An app that asked for a translucent window keeps every mode it always had, straight alpha
    // included — Metal offers only `PostMultiplied` — and a surface with none draws it opaque.
    for (supports, want) in [
        (Some(PreMultiplied), PreMultiplied),
        (Some(PostMultiplied), PostMultiplied),
        (Some(Inherit), Inherit),
        (None, Opaque),
    ] {
        assert_eq!(alpha_mode(true, false, supports), want, "transparent, {supports:?}");
        assert_eq!(alpha_mode(true, true, supports), want, "transparent with a frame, {supports:?}");
    }

    // A window that only needs its frame's corner pixels transparent takes premultiplied alpha,
    // and is square rather than straight-alpha when the surface has nothing else.
    assert_eq!(alpha_mode(false, true, Some(PreMultiplied)), PreMultiplied);
    for supports in [Some(PostMultiplied), Some(Inherit), Some(Opaque), None] {
        assert_eq!(alpha_mode(false, true, supports), Opaque, "corners only, {supports:?}");
    }

    // No frame and no transparency: nothing to keep alpha for.
    for supports in [Some(PreMultiplied), Some(PostMultiplied), None] {
        assert_eq!(alpha_mode(false, false, supports), Opaque, "opaque window, {supports:?}");
    }
}

/// A square window (maximized, tiled or fullscreen) never asks the corner pass to draw, whatever
/// state the pass is in.
#[test]
fn a_square_window_never_fades_its_corners() {
    use crate::render::{Gpu, Offscreen, OFFSCREEN_FORMAT};
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (8, 8);
    let target = Offscreen::new(&gpu.device, size.0, size.1);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    {
        let _clear = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::RED), store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    let mut pass = crate::render::csd_corners::CsdCorners::new(&gpu.device, OFFSCREEN_FORMAT);
    pass.prepare(&gpu.queue, size, 0.);
    surface::corners::draw(Some(&pass), &mut enc, &target.view, 0.);
    target.copy(&mut enc);
    gpu.queue.submit([enc.finish()]);
    let pixels = target.read(&gpu.device);
    for (i, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
        assert_eq!(pixel[3], 255, "pixel {i} faded with no radius");
    }
}

/// Windows can transiently report a negative client height wrapped to `u16` (e.g. `65527` for `-9`
/// in `WM_SIZE`) or `u32` (from `GetClientRect`). A resize exceeding `max_texture_dimension_2d` or
/// with a zero edge keeps the previous drawable size until a valid size arrives, and initial
/// surface creation clamps each edge to `1..=max_dim`.
#[test]
fn a_drawable_never_takes_a_size_exceeding_the_texture_limit() {
    use super::surface::{CPU_MAX_SURFACE_DIM, drawable_size, max_surface_dim};

    let limit = 16_384;
    let prev = Some((1156, 777));

    // Normal resizes up to the device limit pass through unchanged.
    assert_eq!(drawable_size(prev, (1172, 777), limit), (1172, 777));
    assert_eq!(drawable_size(prev, (limit, limit), limit), (limit, limit));

    // Wrapped negative extents and zero dimensions keep the previous valid drawable.
    assert_eq!(drawable_size(prev, (1156, 65527), limit), (1156, 777));
    assert_eq!(drawable_size(prev, (1156, u32::MAX - 8), limit), (1156, 777));
    assert_eq!(drawable_size(prev, (65527, 777), limit), (1156, 777));
    assert_eq!(drawable_size(prev, (limit + 1, 777), limit), (1156, 777));
    assert_eq!(drawable_size(prev, (1156, 0), limit), (1156, 777));
    assert_eq!(drawable_size(prev, (0, 0), limit), (1156, 777));

    // Reattaching on a device with a smaller limit clamps the fallback previous size too.
    assert_eq!(drawable_size(Some((10_000, 600)), (1156, 65527), 8192), (8192, 600));

    // Initial surface creation has no previous size: clamp into 1..=max_dim.
    assert_eq!(drawable_size(None, (1156, 65527), limit), (1156, limit));
    assert_eq!(drawable_size(None, (0, 0), limit), (1, 1));
    assert_eq!(drawable_size(None, (829, 550), limit), (829, 550));

    // Without a GPU attached yet (Windows CPU boot), the fallback cap still rejects wrapped u16.
    assert_eq!(max_surface_dim(None), CPU_MAX_SURFACE_DIM);
    assert_eq!(drawable_size(prev, (1156, 65527), max_surface_dim(None)), (1156, 777));
}

#[test]
fn a_failed_first_window_ends_the_loop_with_its_error_unless_another_window_stays_alive() {
    struct MockHost {
        keeps_loop: bool,
        shown: bool,
        finished: bool,
        startup_error: Option<String>,
    }
    impl AnyHost for MockHost {
        fn resumed(&mut self, _: &ActiveEventLoop) {}
        fn user_event(&mut self, _: &ActiveEventLoop, _: WakeEvent) {}
        fn owns(&self, _: WindowId) -> bool { false }
        fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
        fn finished(&self) -> bool { self.finished }
        fn has_shown(&self) -> bool { self.shown }
        fn take_startup_error(&mut self) -> Option<String> { self.startup_error.take() }
        fn keeps_loop(&self) -> bool { self.keeps_loop }
    }
    let host = |keeps_loop, shown, finished, err: Option<&str>| -> Option<Box<dyn AnyHost>> {
        Some(Box::new(MockHost { keeps_loop, shown, finished, startup_error: err.map(str::to_owned) }))
    };

    // Single ordinary window fails at launch, even with an overlay beside it: ends with its error.
    let (mut any_shown, mut startup_error) = (false, None);
    let mut hosts = vec![
        host(true, false, true, Some("could not create the window main: no GPU adapter")),
        host(false, false, false, None),
    ];
    assert!(!collect_startup_errors(&mut hosts, &mut any_shown, &mut startup_error));
    assert!(!any_shown);
    assert_eq!(startup_error.as_deref(), Some("could not create the window main: no GPU adapter"));

    // Multi-window: when both fail, the first window's error is returned.
    let (mut any_shown, mut startup_error) = (false, None);
    let mut hosts = vec![
        host(true, false, true, Some("could not create the window a: no GPU adapter")),
        host(true, false, true, Some("could not create the window b: no GPU adapter")),
    ];
    assert!(!collect_startup_errors(&mut hosts, &mut any_shown, &mut startup_error));
    assert_eq!(startup_error.as_deref(), Some("could not create the window a: no GPU adapter"));

    // Multi-window: when one window succeeds and another fails, the app stays running and later
    // closing the open window exits cleanly without returning the earlier failure.
    let (mut any_shown, mut startup_error) = (false, None);
    let mut hosts = vec![
        host(true, true, false, None),
        host(true, false, true, Some("could not create the window b: no GPU adapter")),
    ];
    assert!(collect_startup_errors(&mut hosts, &mut any_shown, &mut startup_error));
    assert!(any_shown);
    assert_eq!(startup_error, None);
    hosts[1] = None;
    hosts[0] = host(true, true, true, None);
    assert!(!collect_startup_errors(&mut hosts, &mut any_shown, &mut startup_error));
    assert_eq!(startup_error, None);

    // keep_running / windowless: a host that stays alive after creation fails keeps the loop running.
    let (mut any_shown, mut startup_error) = (false, None);
    let mut hosts = vec![host(true, false, false, None)];
    assert!(collect_startup_errors(&mut hosts, &mut any_shown, &mut startup_error));
    assert_eq!(startup_error, None);
}

fn is_rust_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

fn raw_string_start(b: &[u8], i: usize) -> Option<(usize, usize)> {
    if i > 0 && is_rust_ident_byte(b[i - 1]) {
        return None;
    }
    let r_pos = if b[i] == b'r' {
        i
    } else if matches!(b[i], b'b' | b'c') && b.get(i + 1) == Some(&b'r') {
        i + 1
    } else {
        return None;
    };
    let mut j = r_pos + 1;
    while b.get(j) == Some(&b'#') {
        j += 1;
    }
    (b.get(j) == Some(&b'"')).then_some((j + 1, j - (r_pos + 1)))
}

fn char_literal_end(src: &str, i: usize) -> Option<usize> {
    let b = src.as_bytes();
    if b.get(i) != Some(&b'\'') {
        return None;
    }
    if b.get(i + 1) == Some(&b'\\') {
        if b.get(i + 2).is_some_and(|&c| c != b'\n') {
            let mut j = i + 3;
            while j < b.len() && b[j] != b'\n' {
                if b[j] == b'\'' {
                    return Some(j + 1);
                }
                j += 1;
            }
        }
        return None;
    }
    let ch = src[i + 1..].chars().next()?;
    if matches!(ch, '\'' | '\n' | '\r') {
        return None;
    }
    let close = i + 1 + ch.len_utf8();
    (b.get(close) == Some(&b'\'')).then_some(close + 1)
}

/// Strips Rust line (`//`, `///`, `//!`) and nested block (`/* ... */`, `/** ... */`,
/// `/*! ... */`) comments while preserving newlines (so 1-based line numbers stay intact)
/// and respecting string, raw string, and char literals so `//` or `/*` inside literals
/// cannot open a comment.
fn strip_rust_comments(src: &str) -> String {
    let b = src.as_bytes();
    let n = b.len();
    let mut out = Vec::with_capacity(n);
    let mut i = 0;

    while i < n {
        if b[i] == b'/' && b.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < n && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
            let mut depth = 1usize;
            i += 2;
            while i < n && depth > 0 {
                if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    i += 2;
                } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    if b[i] == b'\n' {
                        out.push(b'\n');
                    }
                    i += 1;
                }
            }
            continue;
        }
        if let Some((prefix_end, hashes)) = raw_string_start(b, i) {
            out.extend_from_slice(&b[i..prefix_end]);
            i = prefix_end;
            while i < n {
                out.push(b[i]);
                if b[i] == b'"'
                    && i + 1 + hashes <= n
                    && b[i + 1..i + 1 + hashes].iter().all(|&c| c == b'#')
                {
                    out.extend_from_slice(&b[i + 1..i + 1 + hashes]);
                    i += 1 + hashes;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if b[i] == b'"' {
            out.push(b[i]);
            i += 1;
            while i < n {
                out.push(b[i]);
                if b[i] == b'\\' && i + 1 < n {
                    out.push(b[i + 1]);
                    i += 2;
                } else if b[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if let Some(end) = char_literal_end(src, i) {
            out.extend_from_slice(&b[i..end]);
            i = end;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }

    String::from_utf8(out).expect("comment stripping preserves valid UTF-8")
}

fn direct_surface_configure_calls(rel: &str, src: &str) -> Vec<String> {
    let stripped = strip_rust_comments(src);
    src.split('\n')
        .zip(stripped.split('\n'))
        .enumerate()
        .filter(|(_, (_, code))| code.contains("surface.configure("))
        .map(|(idx, (orig, _))| format!("{rel}:{}: {}", idx + 1, orig.trim()))
        .collect()
}

#[test]
fn no_direct_surface_configure_outside_helper() {
    fn walk(dir: &std::path::Path, bad: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n == "tests") { continue; }
                walk(&path, bad);
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
            if !name.ends_with(".rs") || name == "tests.rs" || name.ends_with("_tests.rs") { continue; }
            let rel = path.to_string_lossy().replace('\\', "/");
            // `flat_core` excludes `crate::window`, so it cannot call `window::surface::configure`.
            if rel.ends_with("window/surface/configure.rs")
                || rel.ends_with("/flat_core/gpu_pass.rs")
            {
                continue;
            }
            let src = std::fs::read_to_string(&path).unwrap();
            bad.extend(direct_surface_configure_calls(&rel, &src));
        }
    }
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut bad = Vec::new();
    walk(&manifest.join("src"), &mut bad);
    walk(&manifest.join("../rune-host/src"), &mut bad);
    assert!(bad.is_empty(), "direct surface.configure calls bypass window::configure:\n{}", bad.join("\n"));
}

#[test]
fn direct_surface_configure_guard_ignores_comments_and_flags_code() {
    let comments_only = r#"
//! Module doc mentioning `surface.configure(&gpu.device, config)`.
/// Acknowledges `xdg_surface.configure(serial)`, applies geometry — Wayland.
// surface.configure(&gpu.device, config);
/* surface.configure(&gpu.device, config); */
/**
 * surface.configure(&gpu.device, config);
 */
/*! surface.configure(&gpu.device, config); */
/* outer /* inner */ surface.configure(&gpu.device, config); */
fn f<'a>(_s: &'a str) -> char {
    let _quote = '"'; // surface.configure(&gpu.device, config);
    let _slash = '/'; // xdg_surface.configure(serial)
    '\''
}
"#;
    assert_eq!(
        direct_surface_configure_calls("sample.rs", comments_only),
        Vec::<String>::new(),
        "line, doc, and nested block comments must not be flagged",
    );

    let real_calls = r###"
fn bypass() {
    surface.configure(&gpu.device, config);
    self.surface.configure(&gpu.device, config); // inline comment
    /* leading block comment */ gpu_surface.configure(&gpu.device, config);
    surface/* split */.configure(&gpu.device, config);
    let _url = "https://example.com"; surface.configure(&gpu.device, config);
    let _open = "/*";
    surface.configure(&gpu.device, config);
    let _raw = r##"/*"##;
    surface.configure(&gpu.device, config);
}
"###;
    assert_eq!(
        direct_surface_configure_calls("bypass.rs", real_calls),
        vec![
            "bypass.rs:3: surface.configure(&gpu.device, config);",
            "bypass.rs:4: self.surface.configure(&gpu.device, config); // inline comment",
            "bypass.rs:5: /* leading block comment */ gpu_surface.configure(&gpu.device, config);",
            "bypass.rs:6: surface/* split */.configure(&gpu.device, config);",
            "bypass.rs:7: let _url = \"https://example.com\"; surface.configure(&gpu.device, config);",
            "bypass.rs:9: surface.configure(&gpu.device, config);",
            "bypass.rs:11: surface.configure(&gpu.device, config);",
        ],
    );
}

/// A failed Windows hand-over drops a renderer whose hand-over frame took the atlases' dirty rows.
/// The next try's renderer starts with empty textures: `cpu_takes_atlases_back` sends it every
/// placed glyph again, so it draws the text the first one drew.
#[test]
fn a_renderer_after_a_failed_hand_over_draws_the_text_the_first_one_did() {
    use crate::render::cpu_boot::{CpuPainter, attach_text};
    use crate::render::{Offscreen, Renderer};
    use crate::runtime::{Cx, Env, Runtime};
    fn view(_: &(), _: &mut Cx<()>) -> crate::El {
        crate::el::text("Hand over").color(crate::Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 })
    }
    let (w, h) = (96u32, 32u32);
    let mut rt = Runtime::new((), view, (w as f32, h as f32), Env::new(true, 1.0));
    // A window that opens on the CPU: its glyphs queue for the CPU fill, and its frames fill them.
    attach_text(&mut rt.core_mut().text.atlas);
    rt.frame(0.0);
    let painter = CpuPainter::new(1);
    painter.fill_masks(&mut rt.core_mut().text.atlas);
    let Some(gpu) = Gpu::test_headless() else { return };
    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    // One try's renderer: its GPU thread draws a warm frame on an empty atlas (`warm_frame`, which
    // builds only for Windows and Linux), then `gpu_ready` takes it and it draws the hand-over frame.
    let draw = |rt: &mut RuntimeCore| {
        let mut renderer = Renderer::new(&gpu.device, format);
        let warm = Offscreen::with_format(&gpu.device, w, h, format);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut crate::text::Atlas::new(), &[], (w, h));
        renderer.draw(&mut enc, &warm.view, [0.0; 4]);
        renderer.submit(&gpu.queue, enc);
        rebuild_renderer_core(&gpu.device, &mut renderer, format, rt);
        renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (w, h));
        let target = Offscreen::with_format(&gpu.device, w, h, format);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &target.view, [0.0; 4]);
        target.copy(&mut enc);
        renderer.submit(&gpu.queue, enc);
        target.read(&gpu.device)
    };
    let lit = |px: &[u8]| px.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
    let first = draw(rt.core_mut());
    assert!(lit(&first) > 20, "the hand-over frame draws the text");
    // Try 1 failed after its frame (`fail_gpu`): its renderer is gone and the CPU draws on.
    cpu_takes_atlases_back(rt.core_mut());
    painter.fill_masks(&mut rt.core_mut().text.atlas);
    let second = draw(rt.core_mut());
    assert!(second == first, "try 2's renderer draws {} lit pixels, try 1's {}", lit(&second), lit(&first));
}

/// Web previously performed only 2 of `cpu_takes_atlases_back`'s 4 steps (`attach_text` +
/// `refill_gpu_masks`), leaving `images.invalidate()` unset and `renderer_kind` / `images.backing`
/// stuck on GPU. Verify that `cpu_takes_atlases_back` + `set_renderer_kind(Cpu)` invalidates
/// both atlases and restores CPU image backing, while switching back to `RendererKind::Gpu`
/// releases CPU image copies.
#[test]
fn cpu_takes_atlases_back_invalidates_images_and_text_with_renderer_kind_round_trip() {
    use crate::RendererKind;
    use crate::pixels::{Backing, Pixels};
    use crate::runtime::{Cx, Env, Runtime};

    let px = Pixels::new();
    px.set(16, 16, [40, 180, 90, 255].repeat(16 * 16));
    let mut rt = Runtime::new(
        px,
        |img: &Pixels, cx: &mut Cx<Pixels>| {
            let label = if cx.renderer_kind().is_cpu() { "cpu" } else { "gpu" };
            crate::el::col()
                .size(64.0, 64.0)
                .child(crate::el::text(label))
                .child(crate::el::el().key("pic").size(16.0, 16.0).pixels(img))
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );

    // Simulate a GPU frame having uploaded every image page and cleared dirty flags.
    rt.set_renderer_kind(RendererKind::Gpu);
    rt.frame(0.0);
    assert_eq!(rt.core().renderer_kind(), RendererKind::Gpu);
    assert_eq!(rt.core().images.backing(), Backing::Gpu);
    assert_eq!(rt.core().images.cpu_bytes(), 0);
    let page_count = rt.core().images.pages.len();
    assert!(page_count > 0);
    for i in 0..page_count {
        rt.core_mut().images.clear_page_uploads(i);
    }

    // Old 2-of-4 web sequence (`attach_text` + `refill_gpu_masks`) left `images` un-invalidated.
    crate::render::cpu_boot::attach_text(&mut rt.core_mut().text.atlas);
    rt.core_mut().text.atlas.refill_gpu_masks();
    let mut old_uploads = 0usize;
    for i in 0..page_count {
        rt.core_mut().images.drain_page_uploads(i, false, |_, _, _, _, _| { old_uploads += 1; });
    }
    assert_eq!(
        old_uploads, 0,
        "2-of-4 sequence alone does not schedule image re-uploads for the next GPU renderer",
    );

    // Unified 4-step helper + `set_renderer_kind(Cpu)` invalidates both atlases and restores CPU backing.
    cpu_takes_atlases_back(rt.core_mut());
    rt.set_renderer_kind(RendererKind::Cpu);
    assert_eq!(rt.core().renderer_kind(), RendererKind::Cpu);
    assert_eq!(rt.core().images.backing(), Backing::Cpu);
    assert!(rt.core().images.cpu_bytes() > 0, "CPU fallback must restore image page CPU copies");
    let mut new_uploads = 0usize;
    for i in 0..page_count {
        rt.core_mut().images.drain_page_uploads(i, false, |_, _, _, _, _| { new_uploads += 1; });
    }
    assert!(
        new_uploads > 0,
        "cpu_takes_atlases_back must mark image pages for re-upload to the next GPU renderer",
    );
    assert!(rt.core().stale(), "changing renderer_kind must mark the view dirty");

    // Switching back to GPU updates `Cx::renderer_kind()` and releases CPU backing copies.
    rt.frame(0.0);
    rt.set_renderer_kind(RendererKind::Gpu);
    assert_eq!(rt.core().renderer_kind(), RendererKind::Gpu);
    assert_eq!(rt.core().images.backing(), Backing::Gpu);
    assert_eq!(rt.core().images.cpu_bytes(), 0);
    assert!(rt.core().stale());
}

/// Terminal GPU loss on web runs the same runtime input/IME/pointer/timer/dialog teardown as
/// native `Host::enter_terminal_gpu_loss`: held modifiers, pointer capture, IME composition,
/// timer frames, and pending file dialogs are cleared immediately.
#[test]
fn terminal_loss_input_teardown_clears_modifiers_pointer_ime_and_keys() {
    use crate::runtime::{Cx, Env, Runtime};
    use winit::keyboard::ModifiersState;

    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| crate::el::el().key("box").size(64.0, 64.0),
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.pointer_move(10.0, 10.0);
    rt.pointer_down(10.0, 10.0);
    let mut mods = ModifiersState::SHIFT | ModifiersState::CONTROL;
    let mut control_click = true;

    crate::input::host_events::hide_reset(rt.core_mut(), &mut mods, &mut control_click);
    rt.core_mut().cancel_timer_frame();
    rt.core_mut().refuse_file_dialog("the GPU device was lost");
    let _ = rt.core_mut().pointer_lock_lost();
    rt.cancel_popups();

    assert_eq!(mods, ModifiersState::empty());
    assert!(!control_click);
    assert!(!rt.core().pointer_captured(), "active pointer capture must be cancelled");
    assert!(rt.core().edit.ime_reset, "IME composition must be marked for reset");
    assert!(rt.core().keys_queued(), "keys_lost must queue FocusLost release");
}

#[cfg(feature = "test-gpu-noop")]
#[test]
fn configure_and_acquire_checked_skip_zero_sized_surface_without_calling_wgpu() {
    use std::num::NonZeroU32;
    use std::ptr::NonNull;
    use winit::raw_window_handle::{RawDisplayHandle, RawWindowHandle, XcbDisplayHandle, XcbWindowHandle};
    use crate::frame::surface_stats::SurfaceMeter;
    use crate::window::surface::configure::{ConfigureErrorKind, configure_checked, generation};
    use crate::window::surface::pacing::acquire_checked;

    let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = rune_gpu::Backends::NOOP;
    descriptor.backend_options.noop.enable = true;
    let instance = rune_gpu::Instance::new(descriptor);
    #[allow(unsafe_code)]
    // SAFETY: NOOP backend never dereferences raw handles on any platform.
    let surface = unsafe {
        instance.create_surface_unsafe(rune_gpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(RawDisplayHandle::Xcb(XcbDisplayHandle::new(Some(NonNull::dangling()), 0))),
            raw_window_handle: RawWindowHandle::Xcb(XcbWindowHandle::new(NonZeroU32::new(1).unwrap())),
        })
    }
    .unwrap();
    let adapter = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default())).unwrap();
    let (device, queue) = rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default())).unwrap();
    let gpu = Gpu::from_device(instance, adapter, device, queue);

    let mut meter = SurfaceMeter::new("zero-noop", Arc::default());
    for (width, height) in [(0, 0), (0, 120), (200, 0)] {
        let config = rune_gpu::SurfaceConfiguration {
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
            format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
            width,
            height,
            present_mode: rune_gpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 1,
            alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
            view_formats: vec![],
            color_space: Default::default(),
        };
        let err = configure_checked(&surface, &gpu, &config).unwrap_err();
        assert_eq!(err.kind, ConfigureErrorKind::Refused);
        assert!(err.message.contains("zero width or height"), "must reject before wgpu: {}", err.message);
        assert!(!err.message.contains("Validation Error: In Surface::configure"), "must never invoke wgpu configure: {}", err.message);
        assert_eq!(generation(&surface), 0, "rejected 0x0 configure must not advance surface generation");
        assert_eq!(acquire_checked(&surface, &gpu, &config, true, 1, &mut meter, true), Err(Missed::Occluded));
    }
    assert_eq!(meter.totals().occluded, 3);
    assert_eq!(meter.totals().outdated, 0);
}
