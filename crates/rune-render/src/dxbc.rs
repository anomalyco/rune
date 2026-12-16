//! Precompiled DX12 bytecode for Rune's uber shader on Windows.
//!
//! wgpu 30's DX12 backend translates `shader.wgsl` through Naga to HLSL and compiles it with
//! FXC each time a device makes the uber pipeline: about 250 ms on a desktop CPU, the largest
//! part of a first surface's cost, and paid again by every new device. Rune ships the bytecode
//! FXC makes from that HLSL for the Windfoil variant (render/variant.rs), the one Windows renderers
//! draw with (`uber.vs.dxbc`, `uber.fs.dxbc`), and loads it with
//! `Device::create_shader_module_passthrough`; the pipeline then takes about 2 ms, as the
//! driver caches its own compile across launches. D3D12 takes FXC's DXBC as it takes DXIL.
//!
//! The bytecode must be what wgpu itself would compile: the same HLSL, whose register
//! assignments wgpu's root signature for the uber layout expects. `uber_dxbc_is_fresh`
//! (Windows) compares the HLSL wgpu generates now with the HLSL the general and subpixel bytecode
//! came from, and `cargo run -p rune --example regen_dxbc` rewrites everything, the pinned fragments
//! (`uber.fs-k0/k1/k2/k6/k2-atlas/k7/k8.dxbc`) and the hash of the WGSL each came from included: no other path writes
//! those, and a pinned fragment is used only while the build finds that WGSL and those files (`PINNED_FRESH`). The
//! bytecode is used only while the WGSL hashes as it did when it was compiled, which the build
//! knows (`build.rs` hashes the WGSL with `\r\n` read as `\n`, so a CRLF checkout matches too, and
//! warns when it doesn't match), and while the layout hashes the same. A launch that can't use it
//! says why once; a pipeline the driver refuses falls back to WGSL.

#[cfg(target_os = "windows")]
include!("uber/dxbc_hash.rs");
#[cfg(target_os = "windows")]
include!("uber/dxbc_pinned_hash.rs");

#[cfg(target_os = "windows")]
#[inline]
fn lookup_uber_dxbc(key: &str) -> Option<&'static [u8]> {
    #[cfg(any(feature = "uber-shaders", test))]
    {
        rune_gpu::register_uber_shader_library();
        rune_gpu::builtin_dxbc::lookup_builtin_dxbc_key(key)
    }
    #[cfg(not(any(feature = "uber-shaders", test)))]
    {
        let _ = key;
        None
    }
}

/// Precompiled Windfoil uber vertex stage, resolved from `rune-gpu`'s lazy `uber_dx12.dxbc`.
#[cfg(target_os = "windows")]
pub fn vertex() -> Option<&'static [u8]> {
    lookup_uber_dxbc(super::uber_wgsl::UBER_DXBC_VS_KEY)
}

/// Precompiled Windfoil uber fragment stage, resolved from `rune-gpu`'s lazy `uber_dx12.dxbc`.
#[cfg(target_os = "windows")]
pub fn fragment() -> Option<&'static [u8]> {
    lookup_uber_dxbc(super::uber_wgsl::UBER_DXBC_FS_KEY)
}

/// The subpixel variant's vertex stage (`dual_wgsl`), resolved from `rune-gpu`'s `uber_dx12.dxbc`.
#[cfg(target_os = "windows")]
pub fn vertex_dual() -> Option<&'static [u8]> {
    lookup_uber_dxbc(super::uber_wgsl::UBER_DUAL_DXBC_VS_KEY)
}

/// The subpixel variant's dual-source fragment stage (`dual_wgsl`), resolved from `uber_dx12.dxbc`.
#[cfg(target_os = "windows")]
pub fn fragment_dual() -> Option<&'static [u8]> {
    lookup_uber_dxbc(super::uber_wgsl::UBER_DUAL_DXBC_FS_KEY)
}

/// The pinned fragment stage at `DXBC_PINNED[at]`, resolved from `rune-gpu`'s `uber_dx12.dxbc`:
/// rects, shadows, Windfoil glyphs, triangles, outline-free atlas glyphs, images, and layers.
#[cfg(target_os = "windows")]
pub fn fragment_pinned(at: usize) -> Option<&'static [u8]> {
    let key = *super::uber_wgsl::PINNED_DXBC_FS_KEYS.get(at)?;
    lookup_uber_dxbc(key)
}

// `PINNED_DXBC_FS_KEYS` is in `DXBC_PINNED`'s order and its files are named by tag: the two must agree.
#[cfg(target_os = "windows")]
const _: () = assert!(
    super::variant::DXBC_PINNED[0].kind == 0
        && !super::variant::DXBC_PINNED[0].classic
        && super::variant::DXBC_PINNED[1].kind == 1
        && !super::variant::DXBC_PINNED[1].classic
        && super::variant::DXBC_PINNED[2].kind == 2
        && !super::variant::DXBC_PINNED[2].classic
        && super::variant::DXBC_PINNED[3].kind == 6
        && !super::variant::DXBC_PINNED[3].classic
        && super::variant::DXBC_PINNED[4].kind == 2
        && super::variant::DXBC_PINNED[4].classic
        && super::variant::DXBC_PINNED[5].kind == 7
        && super::variant::DXBC_PINNED[5].classic
        && super::variant::DXBC_PINNED[6].kind == 8
        && super::variant::DXBC_PINNED[6].classic,
    "render/variant.rs DXBC_PINNED changed: match build.rs DXBC_PINNED_SPECS and run regen_dxbc",
);

#[cfg(target_os = "windows")]
mod passes;
#[cfg(target_os = "windows")]
pub use passes::*;

/// Render pipeline descriptor helper for [`Shaders::create_render_pipeline`] and
/// [`create_render_pipeline_pair`].
pub(crate) struct RenderPipelineSpec<'a> {
    pub label: Option<&'a str>,
    pub layout: Option<&'a rune_gpu::PipelineLayout>,
    pub vertex_entry: Option<&'a str>,
    pub vertex_buffers: &'a [Option<rune_gpu::VertexBufferLayout<'a>>],
    pub primitive: rune_gpu::PrimitiveState,
    pub fragment_entry: Option<&'a str>,
    pub fragment_constants: &'a [(&'a str, f64)],
    pub targets: &'a [Option<rune_gpu::ColorTargetState>],
    pub cache: Option<&'a rune_gpu::PipelineCache>,
}

/// Builds a render pipeline from a vertex/fragment shader pair.
pub(crate) fn create_render_pipeline_pair(
    device: &rune_gpu::Device,
    vertex: &rune_gpu::ShaderModule,
    fragment: &rune_gpu::ShaderModule,
    precompiled: bool,
    spec: &RenderPipelineSpec<'_>,
) -> rune_gpu::RenderPipeline {
    crate::pipelines::cache::create_render_pipeline_with_meta(
        device,
        &rune_gpu::RenderPipelineDescriptor {
            label: spec.label,
            layout: spec.layout,
            vertex: rune_gpu::VertexState {
                module: vertex,
                entry_point: spec.vertex_entry,
                compilation_options: Default::default(),
                buffers: spec.vertex_buffers,
            },
            primitive: spec.primitive,
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(rune_gpu::FragmentState {
                module: fragment,
                entry_point: spec.fragment_entry,
                compilation_options: rune_gpu::PipelineCompilationOptions {
                    constants: spec.fragment_constants,
                    ..Default::default()
                },
                targets: spec.targets,
            }),
            multiview_mask: None,
            cache: spec.cache,
        },
        precompiled,
    )
}

/// Builds a render pipeline using `shader` for both vertex and fragment stages.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn create_render_pipeline_with_shader(
    device: &rune_gpu::Device,
    shader: &rune_gpu::ShaderModule,
    precompiled: bool,
    spec: &RenderPipelineSpec<'_>,
) -> rune_gpu::RenderPipeline {
    create_render_pipeline_pair(device, shader, shader, precompiled, spec)
}

/// Creates a flat-core WGSL shader module on `device` without registering `uber_*` archives,
/// letting ThinLTO/FatLTO dead-strip the full uber archive in flat-only binaries.
pub(crate) fn shader_from_flat_wgsl(
    device: &rune_gpu::Device,
    label: Option<&str>,
    wgsl: &str,
) -> rune_gpu::ShaderModule {
    device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
        label,
        source: rune_gpu::ShaderSource::Wgsl(wgsl.into()),
    })
}

/// Creates a WGSL shader module on `device`, ensuring `rune-gpu`'s lazy uber archive is
/// registered first so all built-in shaders resolve from precompiled bytecode.
pub(crate) fn shader_from_wgsl(
    device: &rune_gpu::Device,
    label: Option<&str>,
    wgsl: &str,
) -> rune_gpu::ShaderModule {
    #[cfg(any(feature = "uber-shaders", test))]
    rune_gpu::register_uber_shader_library();
    shader_from_flat_wgsl(device, label, wgsl)
}

/// The uber shader's modules: one WGSL (or metallib) module for both stages, or one
/// precompiled module per stage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shaders {
    pub vertex: rune_gpu::ShaderModule,
    pub fragment: rune_gpu::ShaderModule,
    pub(crate) precompiled: bool,
}

impl Shaders {
    pub fn one(module: rune_gpu::ShaderModule) -> Self {
        Self { vertex: module.clone(), fragment: module, precompiled: true }
    }

    /// Creates a single WGSL `ShaderModule` for both stages, registering `uber_*` archives.
    pub fn from_wgsl(device: &rune_gpu::Device, label: Option<&str>, wgsl: &str) -> Self {
        let module = shader_from_wgsl(device, label, wgsl);
        Self { vertex: module.clone(), fragment: module, precompiled: false }
    }

    /// Creates a single flat-core WGSL `ShaderModule` for both stages without registering
    /// `uber_*` archives, so flat-only callers let ThinLTO/FatLTO dead-strip `UBER_ARCHIVE`.
    pub fn from_flat_wgsl(device: &rune_gpu::Device, label: Option<&str>, wgsl: &str) -> Self {
        let module = shader_from_flat_wgsl(device, label, wgsl);
        Self { vertex: module.clone(), fragment: module, precompiled: false }
    }

    /// Creates a single WGSL `ShaderModule` for both stages of a built-in `effects_*` shader,
    /// registering the lazy effects archive without pulling `uber_*` archives into callers.
    #[inline]
    #[cfg_attr(not(any(feature = "layer-effects", test)), allow(dead_code))]
    pub(crate) fn from_effect_wgsl(
        device: &rune_gpu::Device,
        label: Option<&str>,
        wgsl: &str,
    ) -> Self {
        #[cfg(any(feature = "layer-effects", test))]
        rune_gpu::register_effects_metallib();
        Self::from_flat_wgsl(device, label, wgsl)
    }

    /// Builds a render pipeline using `self.vertex` and `self.fragment`.
    pub(crate) fn create_render_pipeline(
        &self,
        device: &rune_gpu::Device,
        spec: &RenderPipelineSpec<'_>,
    ) -> rune_gpu::RenderPipeline {
        create_render_pipeline_pair(device, &self.vertex, &self.fragment, self.precompiled, spec)
    }
}

/// What a caller does when its precompiled shader is refused: makes it from WGSL.
#[cfg(target_os = "windows")]
pub const WGSL: &str = "compiling WGSL";

/// Whether the bytecode matches the checked-in `uber_wgsl_gen.rs.inc` Windfoil WGSL digest.
/// Runtime callers (`uber_fresh`, `stale`) compare against the live `uber_wgsl::windfoil_blake3()`
/// so editing a `.wgsl` file invalidates stale bytecode immediately without regenerating first.
#[cfg(target_os = "windows")]
pub const WGSL_MATCHES: bool = super::uber_wgsl::same(super::uber_wgsl::WINDFOIL_BLAKE3, UBER_DXBC_WGSL_BLAKE3);

/// Whether it was compiled for Windfoil's pipeline layout as this build has it.
#[cfg(target_os = "windows")]
pub const ABI_MATCHES: bool = super::variant::windfoil_abi_hash() == UBER_DXBC_ABI_FNV64;

// A build whose layout isn't the bytecode's warns, as uber_wgsl_gen_tests does for the WGSL.
#[cfg(target_os = "windows")]
const _: () = Layout::<ABI_MATCHES>::check();
#[cfg(target_os = "windows")]
const _: () = if super::uber_wgsl::REQUIRE_PRECOMPILED_SHADERS {
    assert!(
        ABI_MATCHES,
        "RUNE_REQUIRE_PRECOMPILED_SHADERS is set, and the precompiled DX12 uber shader was compiled for another pipeline layout: run `cargo run -p rune --example regen_dxbc` on Windows"
    );
    assert!(
        WGSL_MATCHES,
        "RUNE_REQUIRE_PRECOMPILED_SHADERS is set, and the precompiled DX12 uber shader was compiled from other WGSL: run `cargo run -p rune --example regen_dxbc` on Windows"
    );
    let mut at = 0;
    while at < PINNED_FRESH.len() {
        assert!(
            PINNED_FRESH[at],
            "RUNE_REQUIRE_PRECOMPILED_SHADERS is set, and a pinned precompiled DX12 uber fragment is stale: run `cargo run -p rune --example regen_dxbc` on Windows"
        );
        at += 1;
    }
};

#[cfg(target_os = "windows")]
struct Layout<const MATCHES: bool>;

#[cfg(target_os = "windows")]
#[allow(dead_code)]
impl Layout<true> {
    const fn check() {}
}

#[cfg(target_os = "windows")]
#[allow(dead_code)]
impl Layout<false> {
    #[deprecated(
        note = "the precompiled DX12 uber shader was compiled for another pipeline layout, so it isn't used: \
        run `cargo run -p rune --example regen_dxbc` on Windows"
    )]
    const fn check() {}
}

/// The precompiled Windfoil uber shader and its pipeline on a DX12 device, when the bytecode
/// matches Windfoil's WGSL and layout and the driver takes it.
#[cfg(target_os = "windows")]
pub fn uber<T>(device: &rune_gpu::Device, make_pipeline: impl FnOnce(&Shaders) -> T) -> Option<(Shaders, T)> {
    if !enabled() {
        return None;
    }
    load(device, (vertex()?, fragment()?), "uber", uber_fresh, WGSL, make_pipeline)
}

/// [`uber`] for the subpixel variant.
#[cfg(target_os = "windows")]
pub fn uber_dual<T>(device: &rune_gpu::Device, make_pipeline: impl FnOnce(&Shaders) -> T) -> Option<(Shaders, T)> {
    if !enabled() {
        return None;
    }
    load(device, (vertex_dual()?, fragment_dual()?), "subpixel uber", uber_fresh, WGSL, make_pipeline)
}

/// Maps a runtime pinned pipeline slot (`variant::PINNED_SLOT_*`) to its index in `DXBC_PINNED`,
/// returning `None` for non-DX12 slots (and keeping slot 6 `Layer` distinct from `Kind::Triangle` 6).
#[cfg(any(target_os = "windows", all(test, not(target_arch = "wasm32"))))]
pub fn pinned_spec_index(slot: usize) -> Option<usize> {
    super::variant::DXBC_PINNED.iter().position(|spec| spec.slot == slot)
}

/// [`uber`] pinned to runtime `slot` (render/variant.rs `DXBC_PINNED`): the shared vertex stage and
/// that slot's fragment, only while that fragment was compiled from the WGSL `pinned_wgsl(spec.kind)`
/// gives now (`pinned_fresh`). Keyed by runtime slot (never raw kind discriminant). A cold or stale
/// fragment isn't used: the general shader draws that kind.
#[cfg(target_os = "windows")]
pub fn uber_pinned_slot<T>(
    device: &rune_gpu::Device,
    slot: usize,
    make_pipeline: impl FnOnce(&Shaders) -> T,
) -> Option<(Shaders, T)> {
    if !enabled() {
        return None;
    }
    let at = pinned_spec_index(slot)?;
    let spec = super::variant::DXBC_PINNED[at];
    let vs = vertex()?;
    let fragment = fragment_pinned(at).filter(|f| !f.is_empty())?;
    load(
        device,
        (vs, fragment),
        "pinned uber",
        || uber_fresh() && pinned_fresh(at, spec),
        "the general shader draws that kind",
        make_pipeline,
    )
}

/// Pure freshness predicate for pinned fragment slot `at`: requires a non-empty fragment hash,
/// matching WGSL and fragment BLAKE3 against `regen_dxbc`'s recorded hashes, and matching vertex
/// stage BLAKE3.
#[cfg(target_os = "windows")]
pub const fn pinned_fresh_at(
    at: usize,
    wgsl_now: &[&str],
    fs_now: &[&str],
    vs_now: &str,
    wgsl_rec: &[&str],
    fs_rec: &[&str],
    vs_rec: &str,
) -> bool {
    use super::uber_wgsl::same;
    if at >= wgsl_now.len() || at >= fs_now.len() || at >= wgsl_rec.len() || at >= fs_rec.len() {
        return false;
    }
    !fs_now[at].is_empty() && same(wgsl_now[at], wgsl_rec[at]) && same(fs_now[at], fs_rec[at]) && same(vs_now, vs_rec)
}

/// Whether each pinned fragment (`DXBC_PINNED` order) is the one `regen_dxbc` compiled from this build's WGSL beside
/// this build's vertex stage: the WGSL hash and both files' BLAKE3 that build.rs takes (render/uber_wgsl.rs) against
/// what `regen_dxbc` recorded with them (`uber/dxbc_pinned_hash.rs`). Settled at compile time, so nothing is hashed
/// at run time. A missing fragment, a fragment left by another shader or beside a regenerated vertex stage (which is
/// how a wgpu or Naga upgrade shows), a hand-edited hash or a swapped file all fail it, and the general shader draws
/// that kind.
#[cfg(target_os = "windows")]
pub const PINNED_FRESH: [bool; super::variant::DXBC_PINNED.len()] = {
    let mut fresh = [false; super::variant::DXBC_PINNED.len()];
    let mut at = 0;
    while at < fresh.len() {
        fresh[at] = super::uber_wgsl::same(
            super::uber_wgsl::PINNED_WGSL_BLAKE3[at],
            UBER_DXBC_PINNED_WGSL_BLAKE3[at],
        );
        at += 1;
    }
    fresh
};

#[cfg(target_os = "windows")]
pub(super) fn emit_precompiled_fallback(message: &str) {
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Shader,
        rune_core::diagnostic::DiagnosticSeverity::Degraded,
        rune_core::diagnostic::DiagnosticCode::ShaderPrecompiledFallback,
        None,
        message,
    );
}

/// Live [`PINNED_FRESH`] combining the checked-in snapshot with `variant::pinned_spec_wgsl_blake3`
/// once via `OnceLock`, so editing a `.wgsl` file falls back to the general uber shader without
/// requiring a prior `uber_wgsl_gen.rs.inc` regeneration.
#[cfg(target_os = "windows")]
fn pinned_fresh_live() -> &'static [bool; super::variant::DXBC_PINNED.len()] {
    static FRESH: std::sync::OnceLock<[bool; super::variant::DXBC_PINNED.len()]> =
        std::sync::OnceLock::new();
    FRESH.get_or_init(|| {
        let mut out = PINNED_FRESH;
        for (at, slot) in out.iter_mut().enumerate() {
            if *slot {
                let spec = super::variant::DXBC_PINNED[at];
                *slot = super::variant::pinned_spec_wgsl_blake3(spec).as_deref()
                    == Some(UBER_DXBC_PINNED_WGSL_BLAKE3[at]);
            }
        }
        out
    })
}

/// Live pinned-fragment freshness for slot `at`; says once for each stale slot.
#[cfg(target_os = "windows")]
fn pinned_fresh(at: usize, spec: super::variant::DxbcPinnedSpec) -> bool {
    let is_fresh = pinned_fresh_live()[at];
    if !is_fresh {
        static STALE: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
        let first = {
            let mut said = STALE.lock().unwrap_or_else(|e| e.into_inner());
            if !said.contains(&at) {
                said.push(at);
                true
            } else {
                false
            }
        };
        if first {
            let tag = spec.tag;
            let msg = format!(
                "the precompiled DX12 fragment pinned to {tag} (uber.fs-{tag}.dxbc) wasn't compiled from this shader beside this vertex stage, so the general shader draws that kind (scrolling on the slow path); rebuild it with `cargo run -p rune --example regen_dxbc` on Windows"
            );
            eprintln!("rune: {msg}");
            emit_precompiled_fallback(&msg);
        }
    }
    is_fresh
}
#[cfg(target_os = "windows")]
pub(super) fn load<T>(
    device: &rune_gpu::Device,
    (vertex, fragment): (&'static [u8], &'static [u8]),
    what: &str,
    fresh: impl FnOnce() -> bool,
    otherwise: &str,
    make_pipeline: impl FnOnce(&Shaders) -> T,
) -> Option<(Shaders, T)> {
    load_modules(device, &[(vertex, "vs"), (fragment, "fs")], what, fresh, otherwise, |modules| {
        let shaders = Shaders {
            vertex: modules[0].clone(),
            fragment: modules[1].clone(),
            precompiled: true,
        };
        let pipeline = make_pipeline(&shaders);
        (shaders, pipeline)
    })
}

/// Makes a passthrough module from each `(bytecode, entry point)` and hands them to
/// `make_pipelines`, when this is a DX12 device that takes bytecode and `fresh` says it's this
/// build's; `None` (so the caller does `otherwise`, which a refusal names) when not, or when the driver refuses it.
#[cfg(target_os = "windows")]
pub(super) fn load_modules<T>(
    device: &rune_gpu::Device,
    blobs: &[(&'static [u8], &'static str)],
    what: &str,
    fresh: impl FnOnce() -> bool,
    otherwise: &str,
    make_pipelines: impl FnOnce(&[rune_gpu::ShaderModule]) -> T,
) -> Option<T> {
    if device.adapter_info().backend != rune_gpu::Backend::Dx12
        || !enabled()
        || blobs.iter().any(|&(blob, _)| blob.is_empty())
    {
        return None;
    }
    if !fresh() {
        return None;
    }
    let modules: Vec<rune_gpu::ShaderModule> = blobs
        .iter()
        .map(|&(blob, _entry)| device.create_shader_dxbc(Some(what), blob))
        .collect();
    checked(device, what, otherwise, || make_pipelines(&modules))
}

/// `make`'s pipelines from precompiled modules, or `None` (said once on stderr, with what the
/// caller does `otherwise`) when the driver refuses them.
#[cfg(target_os = "windows")]
pub fn checked<T>(device: &rune_gpu::Device, what: &str, otherwise: &str, make: impl FnOnce() -> T) -> Option<T> {
    let validation = device.push_error_scope(rune_gpu::ErrorFilter::Validation);
    let internal = device.push_error_scope(rune_gpu::ErrorFilter::Internal);
    let made = make();
    let refused = rune_core::task::block_on(internal.pop()).or(rune_core::task::block_on(validation.pop()));
    match refused {
        None => Some(made),
        Some(error) => {
            let msg = format!("the precompiled {what} shader was refused ({error}); {otherwise}");
            eprintln!("rune: {msg}");
            emit_precompiled_fallback(&msg);
            None
        }
    }
}
/// Whether the uber bytecode matches this build's Windfoil WGSL and layout; says why once when not.
#[cfg(target_os = "windows")]
fn uber_fresh() -> bool {
    let wgsl_ok = super::uber_wgsl::windfoil_blake3() == UBER_DXBC_WGSL_BLAKE3;
    if !wgsl_ok || !ABI_MATCHES {
        stale();
    }
    wgsl_ok && ABI_MATCHES
}

/// Says once why the shipped bytecode can't be used, and how to rebuild it.
#[cfg(target_os = "windows")]
pub fn stale() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    let mut diag = None;
    ONCE.call_once(|| {
        let live_wgsl = super::uber_wgsl::windfoil_blake3();
        let why = if live_wgsl == UBER_DXBC_WGSL_BLAKE3 {
            format!("the uber pipeline layout changed (it hashes {:#018x}; the bytecode's was {UBER_DXBC_ABI_FNV64:#018x})", super::variant::windfoil_abi_hash())
        } else {
            format!("the WGSL changed (blake3 {live_wgsl}; the bytecode's was {UBER_DXBC_WGSL_BLAKE3})")
        };
        let msg = format!("the precompiled DX12 uber shader doesn't match this build: {why}. FXC compiles the WGSL instead, \
            which takes seconds on every launch; rebuild the bytecode with `cargo run -p rune --example regen_dxbc` on Windows");
        eprintln!("rune: {msg}");
        diag = Some(msg);
    });
    if let Some(msg) = diag {
        emit_precompiled_fallback(&msg);
    }
}

#[cfg(target_os = "windows")]
std::thread_local! {
    static FORCE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// `RUNE_DISABLE_DXBC=1` compiles the WGSL instead, as before.
#[cfg(target_os = "windows")]
pub fn enabled() -> bool {
    FORCE.with(std::cell::Cell::get).unwrap_or_else(|| !rune_core::env::flag("RUNE_DISABLE_DXBC"))
}

/// True inside `with_dxbc_enabled(false, ...)` so tests that capture Naga HLSL always compile
/// WGSL fresh instead of hitting the per-device pipeline cache.
#[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
pub fn is_forced_off() -> bool {
    FORCE.with(std::cell::Cell::get) == Some(false)
}

/// Current thread-local override from [`with_dxbc_enabled`], propagated into `variant::beside`
/// scoped worker threads on Windows so tests disabling DXBC never observe it enabled off-thread.
#[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
pub(crate) fn forced_override() -> Option<bool> {
    FORCE.with(std::cell::Cell::get)
}

#[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
pub fn with_dxbc_enabled<R>(enabled: bool, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<bool>);
    impl Drop for Restore {
        fn drop(&mut self) {
            FORCE.with(|c| c.set(self.0));
        }
    }
    let _restore = Restore(FORCE.with(|c| c.replace(Some(enabled))));
    f()
}
