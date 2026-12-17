use super::{
    ANDROID_SURFACE_BACKENDS, DEFAULT, GpuBackend, active_wgpu_backends_for,
    default_wgpu_backends, default_wgpu_backends_for, defaulted, gate,
    linux_lazy_gl_enabled_for, non_apple_reason_for, reason_for, resolve,
    single_backend_matches, wgpu_backends_override_for,
};

#[test]
fn default_wgpu_backends_restricts_windows_to_dx12() {
    assert_eq!(default_wgpu_backends_for(true), crate::Backends::DX12);
    assert!(!default_wgpu_backends_for(true).contains(crate::Backends::VULKAN));
    assert!(!default_wgpu_backends_for(true).contains(crate::Backends::GL));
    assert_eq!(default_wgpu_backends_for(false), crate::Backends::all());
    #[cfg(target_os = "windows")]
    assert_eq!(default_wgpu_backends(), crate::Backends::DX12);
    #[cfg(not(target_os = "windows"))]
    assert_eq!(default_wgpu_backends(), crate::Backends::all());
}

#[test]
fn android_surface_backends_orders_vulkan_before_gl_as_single_backends() {
    assert_eq!(ANDROID_SURFACE_BACKENDS, [crate::Backends::VULKAN, crate::Backends::GL]);
    for backend in ANDROID_SURFACE_BACKENDS {
        assert_eq!(backend.bits().count_ones(), 1, "each Android surface probe must enable one backend: {backend:?}");
    }
}

#[test]
fn single_backend_matches_accepts_exact_and_rejects_mismatched_or_mixed() {
    assert!(single_backend_matches(crate::Backend::Vulkan, crate::Backends::VULKAN));
    assert!(single_backend_matches(crate::Backend::Gl, crate::Backends::GL));
    assert!(!single_backend_matches(crate::Backend::Gl, crate::Backends::VULKAN));
    assert!(!single_backend_matches(crate::Backend::Vulkan, crate::Backends::GL));
    assert!(!single_backend_matches(crate::Backend::Vulkan, crate::Backends::VULKAN | crate::Backends::GL));
    assert!(!single_backend_matches(crate::Backend::Gl, crate::Backends::all()));
    assert!(!single_backend_matches(crate::Backend::Vulkan, crate::Backends::empty()));
}

#[test]
fn the_native_backend_falls_back_to_wgpu_below_its_os_floor() {
    let floor = if cfg!(target_os = "ios") { 16 } else { 13 };
    assert_eq!(gate(GpuBackend::Metal, Some(floor - 2), false), GpuBackend::Wgpu, "macOS 11 / iOS 14");
    assert_eq!(gate(GpuBackend::Metal, Some(floor - 1), false), GpuBackend::Wgpu, "macOS 12 / iOS 15");
    assert_eq!(gate(GpuBackend::Metal, Some(floor), false), GpuBackend::Metal);
    assert_eq!(gate(GpuBackend::Metal, Some(26), false), GpuBackend::Metal);
    assert_eq!(gate(GpuBackend::Metal, None, false), GpuBackend::Metal, "an unknown version keeps the choice");
    assert_eq!(gate(GpuBackend::Wgpu, Some(11), false), GpuBackend::Wgpu);
}

#[test]
fn the_native_backend_falls_back_to_wgpu_when_latched_unavailable() {
    let floor = if cfg!(target_os = "ios") { 16 } else { 13 };
    assert_eq!(gate(GpuBackend::Metal, Some(floor), true), GpuBackend::Wgpu);
    assert_eq!(gate(GpuBackend::Metal, Some(26), true), GpuBackend::Wgpu);
    assert_eq!(gate(GpuBackend::Metal, None, true), GpuBackend::Wgpu);
    assert_eq!(gate(GpuBackend::Wgpu, Some(26), true), GpuBackend::Wgpu);
}

#[test]
fn describe_reason_reports_unavailable_native_metal_even_when_app_or_env_chose_metal() {
    let floor = if cfg!(target_os = "ios") { 16 } else { 13 };
    let why = Some("Metal device does not support MTLSharedEvent");
    let empty = crate::Features::empty();
    assert_eq!(
        reason_for(false, None, Some(GpuBackend::Metal), GpuBackend::Metal, Some(floor + 1), why, empty),
        "Rune's Metal backend unavailable: Metal device does not support MTLSharedEvent",
    );
    assert_eq!(
        reason_for(false, None, None, GpuBackend::Metal, Some(floor + 1), why, empty),
        "Rune's Metal backend unavailable: Metal device does not support MTLSharedEvent",
    );
    assert_eq!(
        reason_for(false, Some("metal"), None, GpuBackend::Wgpu, Some(floor + 1), why, empty),
        "Rune's Metal backend unavailable: Metal device does not support MTLSharedEvent",
    );
    // Explicit wgpu opt-out keeps its own reason even if Metal was latched unavailable.
    assert_eq!(
        reason_for(false, Some("wgpu"), Some(GpuBackend::Metal), GpuBackend::Metal, Some(floor + 1), why, empty),
        "RUNE_GPU_BACKEND=wgpu",
    );
    assert_eq!(
        reason_for(false, None, Some(GpuBackend::Wgpu), GpuBackend::Metal, Some(floor + 1), why, empty),
        "App::gpu_backend chose it",
    );
}

#[test]
fn the_environment_overrides_the_app() {
    assert_eq!(resolve(None, Some(GpuBackend::Metal)), GpuBackend::Metal);
    assert_eq!(resolve(Some("wgpu"), Some(GpuBackend::Metal)), GpuBackend::Wgpu);
    assert_eq!(resolve(Some("metal"), Some(GpuBackend::Wgpu)), GpuBackend::Metal);
    assert_eq!(resolve(Some(""), Some(GpuBackend::Metal)), GpuBackend::Metal);
}

#[test]
fn an_app_that_chooses_wgpu_keeps_it_over_the_default() {
    assert_eq!(resolve(None, Some(GpuBackend::Wgpu)), GpuBackend::Wgpu);
    assert_eq!(resolve(None, None), DEFAULT);
    assert_eq!(resolve(Some("bogus"), None), DEFAULT);
    assert!(defaulted(None, None));
    assert!(!defaulted(None, Some(GpuBackend::Metal)));
    assert!(!defaulted(Some("metal"), None));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_draws_with_the_native_backend_by_default_with_the_feature() {
    let expected = if cfg!(feature = "metal-backend") { GpuBackend::Metal } else { GpuBackend::Wgpu };
    assert_eq!(DEFAULT, expected);
}

#[test]
fn backend_fallback_sites_emit_structured_degraded_diagnostics() {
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
                diag.window().map(str::to_owned),
                diag.message().to_owned(),
            ));
        }
    });

    super::report_metal_feature_missing();
    super::report_metal_unavailable("no MTLSharedEvent");
    super::report_metal_os_unsupported();
    super::report_metal_feature_fallback(crate::Features::POLYGON_MODE_LINE);

    let list = seen.lock().unwrap();
    assert_eq!(list.len(), 4);
    assert_eq!(list[0].2, DiagnosticCode::GpuBackendFeatureMissing);
    assert!(list[0].4.contains("metal-backend"));
    assert_eq!(list[1].2, DiagnosticCode::GpuBackendUnavailable);
    assert!(list[1].4.contains("no MTLSharedEvent"));
    assert!(!list[1].4.contains("wgpu"), "got {}", list[1].4);
    assert_eq!(list[2].2, DiagnosticCode::GpuBackendOsUnsupported);
    assert!(list[2].4.contains("macOS 13"));
    assert!(!list[2].4.contains("wgpu"), "got {}", list[2].4);
    assert_eq!(list[3].2, DiagnosticCode::GpuBackendFeatureFallback);
    assert!(list[3].4.contains("POLYGON_MODE_LINE"));
    for item in list.iter() {
        assert_eq!(item.0, DiagnosticSubsystem::Gpu);
        assert_eq!(item.1, DiagnosticSeverity::Degraded);
        assert_eq!(item.3, None);
    }
}

#[test]
#[allow(unsafe_code)]
fn missing_for_native_ignores_experimental_bits_unless_opted_in() {
    let native = crate::Features::TIMESTAMP_QUERY | crate::Features::IMMEDIATES;
    let ray = crate::Features::EXPERIMENTAL_MESH_SHADER;
    let line = crate::Features::POLYGON_MODE_LINE;
    let disabled = crate::ExperimentalFeatures::disabled();
    // SAFETY: Pure bitmask test; no GPU device or experimental operation is invoked.
    let enabled = unsafe { crate::ExperimentalFeatures::enabled() };

    assert_eq!(super::missing_for_native(ray, native, disabled), crate::Features::empty());
    assert_eq!(super::missing_for_native(ray | line, native, disabled), line);
    assert_eq!(super::missing_for_native(ray, native, enabled), ray);
    assert_eq!(super::missing_for_native(ray | line, native, enabled), ray | line);
}

#[test]
fn rune_gpu_backend_gl_and_gles_select_gl_and_linux_default_is_vulkan_only() {
    for value in ["gl", "gles", "GL", "GLES", " gl ", " Gles "] {
        assert_eq!(wgpu_backends_override_for(Some(value)), Some(crate::Backends::GL), "{value:?}");
        // Linux (linux = true, gles_enabled = true): forces Backends::GL and disables lazy fallback.
        assert_eq!(active_wgpu_backends_for(false, true, true, Some(value)), crate::Backends::GL, "{value:?}");
        assert!(!linux_lazy_gl_enabled_for(true, Some(value)), "{value:?}");
        // Android (linux = false, gles_enabled = true): forces Backends::GL.
        assert_eq!(active_wgpu_backends_for(false, false, true, Some(value)), crate::Backends::GL, "{value:?}");
        // Windows (windows = true, linux = false, gles_enabled = false): stays strictly DX12.
        assert_eq!(active_wgpu_backends_for(true, false, false, Some(value)), crate::Backends::DX12, "{value:?}");
        // Apple / non-GLES targets: stays Backends::all().
        assert_eq!(active_wgpu_backends_for(false, false, false, Some(value)), crate::Backends::all(), "{value:?}");
        // Never routes to native Metal and does not count as defaulted.
        assert_eq!(resolve(Some(value), Some(GpuBackend::Metal)), GpuBackend::Wgpu, "{value:?}");
        assert!(!defaulted(Some(value), None), "{value:?}");
    }
    for value in [None, Some(""), Some("wgpu"), Some("metal"), Some("vulkan"), Some("bogus")] {
        assert_eq!(wgpu_backends_override_for(value), None, "{value:?}");
        // Default Linux initial backend set is strictly Backends::VULKAN (never includes GL!).
        let linux_default = active_wgpu_backends_for(false, true, true, value);
        assert_eq!(linux_default, crate::Backends::VULKAN, "{value:?}");
        assert!(!linux_default.contains(crate::Backends::GL), "{value:?}");
        assert!(linux_lazy_gl_enabled_for(true, value), "{value:?}");
        assert!(!linux_lazy_gl_enabled_for(false, value), "{value:?}");
        // Android without override stays Backends::all(); Windows stays strictly DX12.
        assert_eq!(active_wgpu_backends_for(false, false, true, value), crate::Backends::all(), "{value:?}");
        assert_eq!(active_wgpu_backends_for(true, false, false, value), crate::Backends::DX12, "{value:?}");
    }
    #[cfg(target_os = "linux")]
    if wgpu_backends_override_for(super::env().as_deref()).is_none() {
        assert_eq!(super::active_wgpu_backends(), crate::Backends::VULKAN);
        assert!(!super::active_wgpu_backends().contains(crate::Backends::GL));
    }
    assert_eq!(non_apple_reason_for(true, Some("gl")), "RUNE_GPU_BACKEND=gl");
    assert_eq!(non_apple_reason_for(true, Some(" GLES ")), "RUNE_GPU_BACKEND=gles");
    assert_eq!(non_apple_reason_for(false, Some("gl")), "");
    assert_eq!(non_apple_reason_for(true, Some("wgpu")), "");
    assert_eq!(non_apple_reason_for(true, None), "");
}
