//! Tests for process-wide startup wgpu experimental feature opt-in
//! (`set_gpu_experimental_features` / `App::gpu_experimental_features`) and prewarmed/parked
//! device invalidation.
#![cfg(not(target_arch = "wasm32"))]

use super::super::Gpu;

#[allow(unsafe_code)]
fn enabled_token() -> rune_gpu::ExperimentalFeatures {
    // SAFETY: Test verifies Rune's opt-in forwarding and device creation with
    // `EXPERIMENTAL_MESH_SHADER`; no experimental GPU commands are recorded.
    unsafe { rune_gpu::ExperimentalFeatures::enabled() }
}

#[test]
fn apply_gpu_experimental_features_chooses_before_invalidating_and_skips_when_unchanged() {
    let log = std::cell::RefCell::new(Vec::new());
    super::apply_gpu_experimental_features(
        enabled_token(),
        |feat| {
            log.borrow_mut().push(format!("choose {}", feat.is_enabled()));
            true
        },
        || log.borrow_mut().push("invalidate".into()),
    );
    assert_eq!(*log.borrow(), ["choose true", "invalidate"]);

    log.borrow_mut().clear();
    super::apply_gpu_experimental_features(
        enabled_token(),
        |feat| {
            log.borrow_mut().push(format!("choose {}", feat.is_enabled()));
            false
        },
        || log.borrow_mut().push("invalidate".into()),
    );
    assert_eq!(*log.borrow(), ["choose true"]);
}

fn try_headless_with_ray_query() -> Option<Gpu> {
    let wanted = rune_gpu::Features::EXPERIMENTAL_MESH_SHADER;
    let instance = Gpu::instance_for(wanted);
    match Gpu::try_with_features(instance, None, wanted) {
        Ok(gpu) => Some(gpu),
        Err(error) => {
            crate::gpu::skip_test_without_gpu(&error);
            None
        }
    }
}

#[test]
#[ignore]
fn gpu_experimental_features_child() {
    let mode = crate::env::var("RUNE_TEST_GPU_EXPERIMENTAL")
        .expect("experimental features test mode");
    let ray = rune_gpu::Features::EXPERIMENTAL_MESH_SHADER;
    match mode.as_str() {
        "default" => {
            assert!(!crate::gpu::experimental::is_enabled());
            assert!(!crate::gpu::experimental::current().is_enabled());
            let Some(gpu) = try_headless_with_ray_query() else { return };
            assert!(!gpu.is_lost());
            assert!(
                !gpu.device.features().contains(ray),
                "without opt-in, experimental bits must be stripped instead of failing device init",
            );
        }
        "setter-enabled" => {
            crate::set_gpu_experimental_features(enabled_token());
            assert!(crate::gpu::experimental::is_enabled());
            if let Some(gpu) = try_headless_with_ray_query() {
                assert!(!gpu.is_lost());
                assert_eq!(
                    gpu.device.features().contains(ray),
                    gpu.adapter.features().contains(ray),
                    "with opt-in, device gets EXPERIMENTAL_MESH_SHADER iff the adapter advertises it",
                );
            }
            crate::set_gpu_experimental_features(rune_gpu::ExperimentalFeatures::disabled());
            assert!(!crate::gpu::experimental::is_enabled());
        }
        "app-builder-enabled" => {
            let _app = crate::App::new(crate::AppSpec::new(
                "test",
                (40.0, 30.0),
                || (),
                |_, _| crate::el(),
            ))
            .gpu_experimental_features(enabled_token());
            assert!(crate::gpu::experimental::is_enabled());
        }
        "parked-invalidation" => {
            #[cfg(not(target_os = "macos"))]
            {
                let _prewarm = crate::render::lock_prewarm_for_test();
                let Some(gpu) = Gpu::test_headless_or_noop() else { return };
                let renderer =
                    super::super::super::Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
                super::super::super::prewarm::park(
                    gpu,
                    renderer,
                    super::super::super::prewarm::PARKED,
                );

                // Repeating the active default (`disabled`) keeps the parked device.
                crate::set_gpu_experimental_features(rune_gpu::ExperimentalFeatures::disabled());
                let (gpu, renderer) = super::super::super::prewarm::take()
                    .expect("unchanged disabled state keeps parked GPU");
                super::super::super::prewarm::park(
                    gpu,
                    renderer,
                    super::super::super::prewarm::PARKED,
                );

                // Opting into experimental features discards the parked device.
                crate::set_gpu_experimental_features(enabled_token());
                assert!(
                    super::super::super::prewarm::take().is_none(),
                    "enabling experimental features must discard parked GPU",
                );

                // Repeating `enabled` keeps a newly parked device.
                let Some(gpu) = Gpu::test_headless_or_noop() else { return };
                let renderer =
                    super::super::super::Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
                super::super::super::prewarm::park(
                    gpu,
                    renderer,
                    super::super::super::prewarm::PARKED,
                );
                crate::set_gpu_experimental_features(enabled_token());
                let (gpu, renderer) = super::super::super::prewarm::take()
                    .expect("repeating active enabled state keeps parked GPU");
                super::super::super::prewarm::park(
                    gpu,
                    renderer,
                    super::super::super::prewarm::PARKED,
                );

                // Resetting back to `disabled` discards the parked device again.
                crate::set_gpu_experimental_features(rune_gpu::ExperimentalFeatures::disabled());
                assert!(
                    super::super::super::prewarm::take().is_none(),
                    "resetting experimental features to disabled must discard parked GPU",
                );
            }
        }
        other => panic!("unexpected RUNE_TEST_GPU_EXPERIMENTAL: {other}"),
    }
}

/// Verifies `set_gpu_experimental_features` and `App::gpu_experimental_features` end-to-end in
/// isolated child processes so parallel tests never race on process-wide state or the parked
/// warm-up slot.
#[test]
fn gpu_experimental_features_updates_state_device_creation_and_invalidates_parked_gpu() {
    let exe = std::env::current_exe().expect("test binary path");
    for mode in [
        "default",
        "setter-enabled",
        "app-builder-enabled",
        "parked-invalidation",
    ] {
        let output = std::process::Command::new(&exe)
            .args([
                "--exact",
                "render::device::policy::experimental_tests::gpu_experimental_features_child",
                "--ignored",
                "--nocapture",
            ])
            .env("RUNE_TEST_GPU_EXPERIMENTAL", mode)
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
