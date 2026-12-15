//! Tests for process-wide startup GPU power preference (`set_gpu_power_preference` /
//! `App::gpu_power_preference`) and prewarmed/parked device invalidation.
#![cfg(not(target_arch = "wasm32"))]

use super::Gpu;

#[test]
fn apply_gpu_power_preference_chooses_before_invalidating_and_skips_when_unchanged() {
    let log = std::cell::RefCell::new(Vec::new());
    super::apply_gpu_power_preference(
        rune_gpu::PowerPreference::HighPerformance,
        |pref| {
            log.borrow_mut().push(format!("choose {pref:?}"));
            true
        },
        || log.borrow_mut().push("invalidate".into()),
    );
    assert_eq!(*log.borrow(), ["choose HighPerformance", "invalidate"]);

    log.borrow_mut().clear();
    super::apply_gpu_power_preference(
        rune_gpu::PowerPreference::HighPerformance,
        |pref| {
            log.borrow_mut().push(format!("choose {pref:?}"));
            false
        },
        || log.borrow_mut().push("invalidate".into()),
    );
    assert_eq!(*log.borrow(), ["choose HighPerformance"]);
}

#[test]
#[ignore]
fn gpu_power_preference_child() {
    let mode = crate::env::var("RUNE_TEST_GPU_POWER_PREF").expect("power preference test mode");
    match mode.as_str() {
        "default" => {
            assert_eq!(crate::gpu::power::current(), rune_gpu::PowerPreference::None);
            assert_eq!(crate::gpu::power::preferred(), None);
            assert_eq!(
                crate::platform::web_math::adapter_options(None).power_preference,
                rune_gpu::PowerPreference::None,
            );
            let Some(gpu) = Gpu::test_headless_or_noop() else { return };
            assert!(!gpu.is_lost());
        }
        "setter-high-performance" => {
            crate::set_gpu_power_preference(rune_gpu::PowerPreference::HighPerformance);
            assert_eq!(
                crate::gpu::power::current(),
                rune_gpu::PowerPreference::HighPerformance,
            );
            assert_eq!(
                crate::gpu::power::preferred(),
                Some(rune_gpu::PowerPreference::HighPerformance),
            );
            assert_eq!(
                crate::platform::web_math::adapter_options(None).power_preference,
                rune_gpu::PowerPreference::HighPerformance,
            );
            let Some(gpu) = Gpu::test_headless_or_noop() else { return };
            assert!(!gpu.is_lost());

            crate::set_gpu_power_preference(rune_gpu::PowerPreference::None);
            assert_eq!(crate::gpu::power::current(), rune_gpu::PowerPreference::None);
            assert_eq!(crate::gpu::power::preferred(), None);
            assert_eq!(
                crate::platform::web_math::adapter_options(None).power_preference,
                rune_gpu::PowerPreference::None,
            );
        }
        "app-builder-low-power" => {
            let _app = crate::App::new(crate::AppSpec::new("test", (40.0, 30.0), || (), |_, _| crate::el()))
                .gpu_power_preference(rune_gpu::PowerPreference::LowPower);
            assert_eq!(crate::gpu::power::current(), rune_gpu::PowerPreference::LowPower);
            assert_eq!(
                crate::gpu::power::preferred(),
                Some(rune_gpu::PowerPreference::LowPower),
            );
            assert_eq!(
                crate::platform::web_math::adapter_options(None).power_preference,
                rune_gpu::PowerPreference::LowPower,
            );
            let Some(gpu) = Gpu::test_headless_or_noop() else { return };
            assert!(!gpu.is_lost());
        }
        "parked-invalidation" => {
            #[cfg(not(target_os = "macos"))]
            {
                let _prewarm = crate::render::lock_prewarm_for_test();
                let Some(gpu) = Gpu::test_headless_or_noop() else { return };
                let renderer = super::super::Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
                super::super::prewarm::park(gpu, renderer, super::super::prewarm::PARKED);

                // Repeating the active default (`None`) keeps the parked device.
                crate::set_gpu_power_preference(rune_gpu::PowerPreference::None);
                let (gpu, renderer) = super::super::prewarm::take()
                    .expect("unchanged power preference keeps parked GPU");
                super::super::prewarm::park(gpu, renderer, super::super::prewarm::PARKED);

                // Changing to `HighPerformance` discards the parked device.
                crate::set_gpu_power_preference(rune_gpu::PowerPreference::HighPerformance);
                assert!(
                    super::super::prewarm::take().is_none(),
                    "changing power preference must discard parked GPU",
                );

                // Repeating `HighPerformance` keeps a newly parked device.
                let Some(gpu) = Gpu::test_headless_or_noop() else { return };
                let renderer = super::super::Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);
                super::super::prewarm::park(gpu, renderer, super::super::prewarm::PARKED);
                crate::set_gpu_power_preference(rune_gpu::PowerPreference::HighPerformance);
                let (gpu, renderer) = super::super::prewarm::take()
                    .expect("repeating active HighPerformance keeps parked GPU");
                super::super::prewarm::park(gpu, renderer, super::super::prewarm::PARKED);

                // Resetting back to `None` discards the parked device again.
                crate::set_gpu_power_preference(rune_gpu::PowerPreference::None);
                assert!(
                    super::super::prewarm::take().is_none(),
                    "resetting power preference to None must discard parked GPU",
                );
            }
        }
        other => panic!("unexpected RUNE_TEST_GPU_POWER_PREF: {other}"),
    }
}

/// Verifies `set_gpu_power_preference` and `App::gpu_power_preference` end-to-end in isolated
/// child processes so parallel tests never race on process-wide preference state or the parked
/// warm-up slot.
#[test]
fn gpu_power_preference_updates_state_web_options_and_invalidates_parked_gpu() {
    let exe = std::env::current_exe().expect("test binary path");
    for mode in [
        "default",
        "setter-high-performance",
        "app-builder-low-power",
        "parked-invalidation",
    ] {
        let output = std::process::Command::new(&exe)
            .args([
                "--exact",
                "render::device::power_tests::gpu_power_preference_child",
                "--ignored",
                "--nocapture",
            ])
            .env("RUNE_TEST_GPU_POWER_PREF", mode)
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