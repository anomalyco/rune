//! macOS: the Windfoil uber shader's precompiled libraries (render/variant.rs), which
//! `scripts/precompile-metal-shaders.sh` builds beside Classic's: `uber_windfoil.metallib` for
//! wgpu's Metal backend and `uber_windfoil_native.metallib` for Rune's. Only a Windfoil renderer
//! loads them, so they never touch Classic, the Mac's default. One that's missing or stale (its
//! WGSL or layout hash differs) is skipped with a log line, and Windfoil compiles from WGSL.

include!("uber/windfoil_hash.rs");

#[cfg(feature = "wgpu-metal-fallback")]
const LIBRARY: &[u8] = super::uber_wgsl::UBER_WINDFOIL_METALLIB_BYTES;
#[cfg(feature = "metal-backend")]
const NATIVE_LIBRARY: &[u8] = super::uber_wgsl::UBER_WINDFOIL_NATIVE_METALLIB_BYTES;

/// Whether the libraries were built from the WGSL this build joined (render/uber_wgsl.rs).
const WGSL_MATCHES: bool = super::uber_wgsl::same(super::uber_wgsl::WINDFOIL_BLAKE3, WINDFOIL_WGSL_BLAKE3);
/// Whether they were built for Windfoil's layout as this build has it.
const ABI_MATCHES: bool = super::variant::windfoil_abi_hash() == WINDFOIL_ABI_FNV64;
#[cfg(all(
    any(feature = "metal-backend", feature = "wgpu-metal-fallback"),
    rune_require_precompiled_shaders
))]
const _: () = assert!(
    ABI_MATCHES,
    "RUNE_REQUIRE_PRECOMPILED_SHADERS is set, and uber_windfoil.metallib was compiled for another pipeline layout: run scripts/precompile-metal-shaders.sh on a Mac"
);

/// The Windfoil shader from the library for `device`'s backend and its pipeline, when the
/// library matches Windfoil's WGSL and layout and the device takes it.
#[allow(unsafe_code)]
pub fn load<T>(device: &rune_gpu::Device, make_pipeline: impl FnOnce(&super::dxbc::Shaders) -> T) -> Option<(rune_gpu::ShaderModule, T)> {
    #[cfg(feature = "metal-backend")]
    let native = rune_gpu::metal::raw_device(device).is_some();
    #[cfg(not(feature = "metal-backend"))]
    let native = false;
    #[cfg(feature = "wgpu-metal-fallback")]
    let fallback_library = LIBRARY;
    #[cfg(not(feature = "wgpu-metal-fallback"))]
    let fallback_library: &[u8] = &[];
    #[cfg(feature = "metal-backend")]
    let library = if native { NATIVE_LIBRARY } else { fallback_library };
    #[cfg(not(feature = "metal-backend"))]
    let library = fallback_library;
    if !super::metallib::metallib_enabled() {
        return None;
    }
    if library.is_empty() || !WGSL_MATCHES || !ABI_MATCHES {
        static STALE: std::sync::Once = std::sync::Once::new();
        let mut first = false;
        STALE.call_once(|| {
            eprintln!("rune: uber_windfoil.metallib is missing or stale, so Windfoil text compiles its shader from WGSL; \
                run scripts/precompile-metal-shaders.sh on a Mac to rebuild it");
            first = true;
        });
        if first {
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Shader,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::ShaderPrecompiledFallback,
                None,
                "uber_windfoil.metallib is missing or stale; Windfoil text compiles its shader from WGSL",
            );
        }
        return None;
    }
    // Rune's backend takes a library without the feature, which promises arbitrary passthrough.
    if !native && !device.features().contains(rune_gpu::Features::PASSTHROUGH_SHADERS) {
        return None;
    }
    let validation = device.push_error_scope(rune_gpu::ErrorFilter::Validation);
    let internal = device.push_error_scope(rune_gpu::ErrorFilter::Internal);
    // SAFETY: only the embedded library is loaded, built by the script from Windfoil's WGSL
    // (checked by its hash) with the bindings its layout hash covers, as Classic's `uber.metallib` is.
    let Ok(shader) = device.create_shader_metallib(
        Some("uber"),
        library,
        &[("vs", [0; 3]), ("fs", [0; 3])],
    ) else {
        let _ = (rune_core::task::block_on(internal.pop()), rune_core::task::block_on(validation.pop()));
        let msg = "uber_windfoil_native.metallib didn't load; Windfoil text compiles its shader from WGSL";
        eprintln!("rune: {msg}");
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Shader,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::ShaderPrecompiledFallback,
            None,
            msg,
        );
        return None;
    };
    // Rune's backend reports no errors to scopes, so check it loaded and has both functions.
    #[cfg(feature = "metal-backend")]
    if native && !rune_gpu::metal::module_ready(&shader) {
        let _ = (rune_core::task::block_on(internal.pop()), rune_core::task::block_on(validation.pop()));
        let msg = "uber_windfoil_native.metallib didn't load; Windfoil text compiles its shader from WGSL";
        eprintln!("rune: {msg}");
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Shader,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::ShaderPrecompiledFallback,
            None,
            msg,
        );
        return None;
    }
    let pipeline = make_pipeline(&super::dxbc::Shaders::one(shader.clone()));
    if let Some(error) = rune_core::task::block_on(internal.pop()).or(rune_core::task::block_on(validation.pop())) {
        let msg = format!("uber_windfoil.metallib was refused ({error}); Windfoil text compiles its shader from WGSL");
        eprintln!("rune: {msg}");
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Shader,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::ShaderPrecompiledFallback,
            None,
            &msg,
        );
        return None;
    }
    Some((shader, pipeline))
}
