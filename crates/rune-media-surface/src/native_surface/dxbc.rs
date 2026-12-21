//! Precompiled DX12 bytecode for the video pass (`video.wgsl`), which draws every native surface:
//! a browser pane's pages, a video's frames.
//!
//! wgpu's DX12 backend translates the WGSL through Naga to HLSL and compiles it with FXC each time
//! a pipeline is made: 270 ms of D3DCompile on a laptop (i7-12800H) for the first browser picture
//! of every launch, again for the punch pipeline, and on the UI thread for each other target format
//! and the additive pipeline. Rune resolves the precompiled SM 5.1 stages from the crate-local
//! `surface_dx12.dxbc` archive (`scripts/precompile-dxbc-shaders.ps1`), checked against the WGSL's
//! recorded digest in `dxbc_hash.rs`, and loads them via `Device::create_shader_dxbc`, as
//! Rune's own passes do (`rune/src/render/dxbc.rs`). Every pipeline of the pass has the one layout,
//! so the two stages serve them all. The bytecode is used only while the WGSL hashes as it did when
//! it was compiled; a pipeline the driver refuses compiles the WGSL instead. `RUNE_DISABLE_DXBC=1`
//! compiles the WGSL, as before.

include!("dxbc_hash.rs");

fn stages() -> Option<(&'static [u8], &'static [u8])> {
    crate::dxbc_archive::register_builtin_library();
    let prefix = VIDEO_DXBC_WGSL_BLAKE3.get(..32)?;
    let vs_key = format!("{prefix}:vs");
    let fs_key = format!("{prefix}:fs");
    Some((
        rune_gpu::builtin_dxbc::lookup_builtin_dxbc_key(&vs_key)?,
        rune_gpu::builtin_dxbc::lookup_builtin_dxbc_key(&fs_key)?,
    ))
}

/// `make`'s pipeline from the precompiled stages, or `None` (the caller compiles the WGSL) when this
/// isn't a DX12 device that takes bytecode, the bytecode isn't this WGSL's, or the driver refuses it.
#[inline]
pub(super) fn pipeline(
    device: &rune_gpu::Device,
    make: impl FnOnce(&rune_gpu::ShaderModule, &rune_gpu::ShaderModule) -> rune_gpu::RenderPipeline,
) -> Option<rune_gpu::RenderPipeline> {
    let mut make = Some(make);
    pipeline_inner(device, &mut |vertex: &rune_gpu::ShaderModule, fragment: &rune_gpu::ShaderModule| {
        make.take().map(|f| f(vertex, fragment))
    })
}

#[inline(never)]
fn pipeline_inner(
    device: &rune_gpu::Device,
    make: &mut dyn FnMut(&rune_gpu::ShaderModule, &rune_gpu::ShaderModule) -> Option<rune_gpu::RenderPipeline>,
) -> Option<rune_gpu::RenderPipeline> {
    if device.adapter_info().backend != rune_gpu::Backend::Dx12 {
        return None;
    }
    if rune_core::env::flag("RUNE_DISABLE_DXBC") || !fresh() {
        return None;
    }
    let (vertex, fragment) = stages()?;
    let validation = device.push_error_scope(rune_gpu::ErrorFilter::Validation);
    let internal = device.push_error_scope(rune_gpu::ErrorFilter::Internal);
    let made = make(
        &device.create_shader_dxbc(Some("video"), vertex),
        &device.create_shader_dxbc(Some("video"), fragment),
    );
    let refused = rune_core::task::block_on(internal.pop()).or(rune_core::task::block_on(validation.pop()));
    let Some(error) = refused else { return made };
    static SAID: std::sync::Once = std::sync::Once::new();
    let mut diag = None;
    SAID.call_once(|| {
        let msg = format!("the precompiled video shader was refused ({error}); compiling WGSL");
        eprintln!("rune: {msg}");
        diag = Some(msg);
    });
    if let Some(msg) = diag {
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Shader,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::ShaderPrecompiledFallback,
            None,
            &msg,
        );
    }
    None
}

/// Whether the bytecode was compiled from this build's `video.wgsl` (normalizing `\r\n` and `\r` to
/// `\n`, or decoding a pre-hashed `"b3:<64-hex>"` sentinel on lean builds); says once when it wasn't.
fn fresh() -> bool {
    static FRESH: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let mut diag = None;
    let is_fresh = *FRESH.get_or_init(|| {
        // `rune_gpu::shader_hash` is crate-private; `builtin_spv` re-exports `source_hash`
        // unconditionally without pulling SPIR-V archives or registry statics on Windows.
        let now = rune_gpu::builtin_spv::source_hash(super::pipeline::WGSL).to_hex();
        let fresh = now.as_str() == VIDEO_DXBC_WGSL_BLAKE3;
        if !fresh {
            let msg = format!("the precompiled DX12 video shader was built from other WGSL (blake3 {VIDEO_DXBC_WGSL_BLAKE3}, now {now}); compiling WGSL. Rebuild it with `cargo run -p rune --example regen_dxbc` on Windows");
            eprintln!("rune: {msg}");
            diag = Some(msg);
        }
        fresh
    });
    if let Some(msg) = diag {
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Shader,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::ShaderPrecompiledFallback,
            None,
            &msg,
        );
    }
    is_fresh
}
