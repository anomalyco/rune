use std::time::Duration;

use std::cell::Cell;

use super::{
    MacCpuPacing, frame_interval, next_cpu_pacing, should_skip_prewarm, should_skip_prewarm_lazy,
};
use crate::gpu::fallback::Policy;
use crate::window::CpuFirst;

#[test]
fn macos_frame_interval_clamps_monitor_refresh_rate() {
    // Missing refresh defaults to 60 Hz (~16.67 ms).
    let default = frame_interval(None);
    assert!((default.as_secs_f64() - 1.0 / 60.0).abs() < 1e-6);

    // 120 Hz ProMotion (~8.33 ms).
    let pro = frame_interval(Some(120_000));
    assert!((pro.as_secs_f64() - 1.0 / 120.0).abs() < 1e-6);

    // Sub-24 Hz clamps up to 24 Hz (~41.67 ms).
    let low = frame_interval(Some(1_000));
    assert!((low.as_secs_f64() - 1.0 / 24.0).abs() < 1e-6);

    // Above-480 Hz clamps down to 480 Hz (~2.08 ms).
    let high = frame_interval(Some(1_000_000));
    assert!((high.as_secs_f64() - 1.0 / 480.0).abs() < 1e-6);
    assert!(high >= Duration::from_millis(2));
}

#[test]
fn macos_prewarm_is_skipped_when_opening_on_cpu() {
    // With a Metal device under Auto, GPU prewarm stays enabled.
    assert!(!should_skip_prewarm(CpuFirst::Auto, Policy::Automatic, true));
    assert!(!should_skip_prewarm(CpuFirst::Auto, Policy::Pinned, true));

    // Without Metal under Auto + Automatic, GPU prewarm is skipped.
    assert!(should_skip_prewarm(CpuFirst::Auto, Policy::Automatic, false));
    // Pinned adapter keeps GPU path.
    assert!(!should_skip_prewarm(CpuFirst::Auto, Policy::Pinned, false));

    // CpuFirst::Only skips GPU prewarm regardless of Metal presence.
    assert!(should_skip_prewarm(CpuFirst::Only, Policy::Automatic, true));
    assert!(should_skip_prewarm(CpuFirst::Only, Policy::Automatic, false));

    // CpuFirst::Off never skips GPU prewarm.
    assert!(!should_skip_prewarm(CpuFirst::Off, Policy::Automatic, true));
    assert!(!should_skip_prewarm(CpuFirst::Off, Policy::Automatic, false));
}

#[test]
fn macos_cpu_pacing_uses_backoff_only_while_visible_and_active() {
    assert_eq!(next_cpu_pacing(false, true, false), MacCpuPacing::Idle);
    assert_eq!(next_cpu_pacing(false, false, false), MacCpuPacing::Backoff);
    assert_eq!(next_cpu_pacing(false, true, true), MacCpuPacing::Backoff);
    assert_eq!(next_cpu_pacing(true, false, false), MacCpuPacing::Idle);
    assert_eq!(next_cpu_pacing(true, false, true), MacCpuPacing::Idle);
}

#[test]
fn macos_cpu_only_never_probes_metal_device() {
    let probes = Cell::new(0usize);
    let probe = |present: bool| {
        let p = &probes;
        move || {
            p.set(p.get() + 1);
            present
        }
    };

    // CpuFirst::Only skips both prewarm and opens on CPU with zero Metal device probes.
    assert!(should_skip_prewarm_lazy(CpuFirst::Only, Policy::Automatic, probe(true)));
    assert!(should_skip_prewarm_lazy(CpuFirst::Only, Policy::Pinned, probe(true)));
    assert!(CpuFirst::Only.macos_opens_on_cpu_lazy(Policy::Automatic, false, probe(true)));
    assert!(CpuFirst::Only.macos_opens_on_cpu_lazy(Policy::Pinned, false, probe(true)));
    assert!(!CpuFirst::Only.macos_opens_on_cpu_lazy(Policy::Automatic, true, probe(true)));

    // CpuFirst::Off, has_gpu = true, and Policy::Pinned also never probe Metal.
    assert!(!should_skip_prewarm_lazy(CpuFirst::Off, Policy::Automatic, probe(false)));
    assert!(!CpuFirst::Off.macos_opens_on_cpu_lazy(Policy::Automatic, false, probe(false)));
    assert!(!should_skip_prewarm_lazy(CpuFirst::Auto, Policy::Pinned, probe(false)));
    assert!(!CpuFirst::Auto.macos_opens_on_cpu_lazy(Policy::Automatic, true, probe(false)));
    assert_eq!(probes.get(), 0, "CpuFirst::Only/Off/Pinned/has_gpu must never call MTLCopyAllDevices");

    // Only CpuFirst::Auto + Policy::Automatic + !has_gpu probes Metal.
    assert!(!should_skip_prewarm_lazy(CpuFirst::Auto, Policy::Automatic, probe(true)));
    assert_eq!(probes.get(), 1);
    assert!(CpuFirst::Auto.macos_opens_on_cpu_lazy(Policy::Automatic, false, probe(false)));
    assert_eq!(probes.get(), 2);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_gpu_surface_mode_exposes_no_cpu_painter() {
    let mut mode = super::SurfaceMode::Gpu;
    assert!(!mode.cpu_draws());
    assert!(mode.cpu_painter_mut().is_none());
}
