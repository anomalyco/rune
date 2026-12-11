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
pub const VERTEX: &[u8] = include_bytes!("../shaders/dxbc/uber.vs.dxbc");
#[cfg(target_os = "windows")]
pub const FRAGMENT: &[u8] = include_bytes!("../shaders/dxbc/uber.fs.dxbc");
/// The subpixel variant's stages (render/variant.rs `dual_wgsl`), whose fragment blends by a
/// second output. FXC takes about a minute for it, so a window drawing subpixel text froze that
/// long compiling it.
#[cfg(target_os = "windows")]
pub const VERTEX_DUAL: &[u8] = include_bytes!("../shaders/dxbc/uber.vs-dual.dxbc");
#[cfg(target_os = "windows")]
pub const FRAGMENT_DUAL: &[u8] = include_bytes!("../shaders/dxbc/uber.fs-dual.dxbc");
/// The fragment stage pinned to one kind each (render/variant.rs `DXBC_PINNED`), beside the shared
/// vertex stage: rects, shadows, Windfoil glyphs, triangles, outline-free atlas glyphs, images,
/// and isolated layer composites.
#[cfg(target_os = "windows")]
pub const FRAGMENT_PINNED: [&[u8]; super::variant::DXBC_PINNED.len()] = super::uber_wgsl::PINNED_FS_BYTES;
// `FRAGMENT_PINNED` is in `DXBC_PINNED`'s order and its files are named by tag: the two must agree.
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

// The built-in passes besides the uber shader, compiled by regen_dxbc from their WGSL as wgpu
// would, and the BLAKE3 of the WGSL each came from (`uber/pass_dxbc_hash.rs`).
#[cfg(target_os = "windows")]
include!("uber/pass_dxbc_hash.rs");
#[cfg(target_os = "windows")]
pub const ALPHA_VERTEX: &[u8] = include_bytes!("../shaders/dxbc/alpha.vs.dxbc");
#[cfg(target_os = "windows")]
pub const ALPHA_FRAGMENT: &[u8] = include_bytes!("../shaders/dxbc/alpha.fs.dxbc");
#[cfg(target_os = "windows")]
pub const LAYER_BLUR_VERTEX: &[u8] = include_bytes!("../shaders/dxbc/layer_blur.vs.dxbc");
#[cfg(target_os = "windows")]
pub const BACKDROP_BLUR: [&[u8]; 3] = [
    include_bytes!("../shaders/dxbc/backdrop_blur.vs.dxbc"),
    include_bytes!("../shaders/dxbc/backdrop_blur.fs_down.dxbc"),
    include_bytes!("../shaders/dxbc/backdrop_blur.fs_up.dxbc"),
];
#[cfg(target_os = "windows")]
pub const BACKDROP_COMPOSITE: [&[u8]; 2] = [
    include_bytes!("../shaders/dxbc/backdrop_composite.vs.dxbc"),
    include_bytes!("../shaders/dxbc/backdrop_composite.fs.dxbc"),
];
#[cfg(target_os = "windows")]
pub const LAYER_BLUR_FRAGMENTS: [&[u8]; 5] = [
    include_bytes!("../shaders/dxbc/layer_blur.fs0.dxbc"),
    include_bytes!("../shaders/dxbc/layer_blur.fs1.dxbc"),
    include_bytes!("../shaders/dxbc/layer_blur.fs2.dxbc"),
    include_bytes!("../shaders/dxbc/layer_blur.fs3.dxbc"),
    include_bytes!("../shaders/dxbc/layer_blur.fs4.dxbc"),
];
/// The 24 B compact gray-glyph pass (`shaders/glyph_compact.wgsl`): `[vs_glyph_compact, fs_glyph_compact]`,
/// empty slices until `regen_dxbc` generates `glyph_compact.vs.dxbc` / `glyph_compact.fs.dxbc`.
#[cfg(target_os = "windows")]
pub const GLYPH_COMPACT: [&[u8]; 2] = super::uber_wgsl::GLYPH_COMPACT_DXBC_BYTES;

/// Callback returned by patched `wgpu-hal` Vulkan to release captured `NagaShader` IR.
pub(crate) type IrReleaser = Box<dyn FnOnce() -> usize + Send + Sync>;

#[cfg(all(
    not(target_vendor = "apple"),
    not(target_arch = "wasm32"),
    not(target_os = "windows")
))]
mod vulkan_ir {
    use super::IrReleaser;

    // Unused when the vendored `wgpu-hal` inherent method takes the call.
    #[allow(unused_imports)]
    use without_patch::CaptureShaderIr as _;

    mod without_patch {
        use super::IrReleaser;

        #[allow(dead_code)]
        pub(super) trait CaptureShaderIr {
            fn capture_shader_ir<R>(f: impl FnOnce() -> R) -> (R, Option<IrReleaser>) {
                (f(), None)
            }
        }

        impl CaptureShaderIr for wgpu::hal::vulkan::Device {}
    }

    pub(crate) fn capture<R>(f: impl FnOnce() -> R) -> (R, Option<IrReleaser>) {
        wgpu::hal::vulkan::Device::capture_shader_ir(f)
    }
}

#[cfg(not(all(
    not(target_vendor = "apple"),
    not(target_arch = "wasm32"),
    not(target_os = "windows")
)))]
mod vulkan_ir {
    use super::IrReleaser;

    pub(crate) fn capture<R>(f: impl FnOnce() -> R) -> (R, Option<IrReleaser>) {
        (f(), None)
    }
}

/// RAII owner for Vulkan `ShaderModule::Intermediate` Naga IR captured while compiling WGSL.
///
/// Cloned shader handles share one `Arc<ShaderIrGuard>` so the IR stays live while any Rune
/// handle may still compile pipelines from that module, and frees immediately when the final Rune
/// handle drops — even while `wgpu-core`'s `RenderPipeline::_shader_modules` retains the module.
pub(crate) struct ShaderIrGuard {
    release: Option<IrReleaser>,
}

impl ShaderIrGuard {
    pub(crate) fn new(release: Option<IrReleaser>) -> Option<std::sync::Arc<Self>> {
        release.map(|r| std::sync::Arc::new(Self { release: Some(r) }))
    }
}

impl Drop for ShaderIrGuard {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release();
        }
    }
}

/// Captures Vulkan `ShaderModule::Intermediate` Naga IR created during `f` (test helper).
#[cfg(all(test, any(target_os = "android", target_os = "linux")))]
pub(crate) fn capture_vulkan_ir<R>(f: impl FnOnce() -> R) -> (R, Option<IrReleaser>) {
    vulkan_ir::capture(f)
}

mod private {
    pub trait Sealed {}
}

/// Sealed marker trait for return types of [`release_vulkan_ir_after`] that cannot carry a raw
/// `wgpu::ShaderModule` (whose Vulkan Naga IR is freed as soon as `f` returns).
pub(crate) trait SealedIrFreeOutput: private::Sealed {}

impl private::Sealed for wgpu::RenderPipeline {}
impl SealedIrFreeOutput for wgpu::RenderPipeline {}

impl private::Sealed for wgpu::ComputePipeline {}
impl SealedIrFreeOutput for wgpu::ComputePipeline {}

impl<T: SealedIrFreeOutput> private::Sealed for Option<T> {}
impl<T: SealedIrFreeOutput> SealedIrFreeOutput for Option<T> {}

impl<T: SealedIrFreeOutput, E: SealedIrFreeOutput> private::Sealed for Result<T, E> {}
impl<T: SealedIrFreeOutput, E: SealedIrFreeOutput> SealedIrFreeOutput for Result<T, E> {}

impl<T: SealedIrFreeOutput, const N: usize> private::Sealed for [T; N] {}
impl<T: SealedIrFreeOutput, const N: usize> SealedIrFreeOutput for [T; N] {}

impl<A: SealedIrFreeOutput, B: SealedIrFreeOutput> private::Sealed for (A, B) {}
impl<A: SealedIrFreeOutput, B: SealedIrFreeOutput> SealedIrFreeOutput for (A, B) {}

impl<A: SealedIrFreeOutput, B: SealedIrFreeOutput, C: SealedIrFreeOutput> private::Sealed
    for (A, B, C)
{
}
impl<A: SealedIrFreeOutput, B: SealedIrFreeOutput, C: SealedIrFreeOutput> SealedIrFreeOutput
    for (A, B, C)
{
}

/// Runs a one-shot WGSL shader + pipeline build and immediately releases any captured Vulkan
/// `NagaShader` IR once `f` returns. The [`SealedIrFreeOutput`] bound prevents returning a raw
/// `wgpu::ShaderModule` at compile time so the local module must be dropped inside `f`.
pub(crate) fn release_vulkan_ir_after<R: SealedIrFreeOutput>(f: impl FnOnce() -> R) -> R {
    let (out, releaser) = vulkan_ir::capture(f);
    if let Some(release) = releaser {
        release();
    }
    out
}

/// Shader-free render pipeline descriptor for [`TrackedShader::create_render_pipeline`],
/// [`Shaders::create_render_pipeline`], and [`create_render_pipeline_pair`].
///
/// Taking concrete descriptor data instead of passing `&wgpu::ShaderModule` to a caller closure
/// guarantees no caller can clone or smuggle a detached `wgpu::ShaderModule` without its
/// `Arc<ShaderIrGuard>`.
pub(crate) struct RenderPipelineSpec<'a> {
    pub label: Option<&'a str>,
    pub layout: Option<&'a wgpu::PipelineLayout>,
    pub vertex_entry: Option<&'a str>,
    pub vertex_buffers: &'a [Option<wgpu::VertexBufferLayout<'a>>],
    pub primitive: wgpu::PrimitiveState,
    pub fragment_entry: Option<&'a str>,
    pub fragment_constants: &'a [(&'a str, f64)],
    pub targets: &'a [Option<wgpu::ColorTargetState>],
    pub cache: Option<&'a wgpu::PipelineCache>,
}

/// Builds a render pipeline from a tracked vertex/fragment shader pair without exposing either
/// underlying `wgpu::ShaderModule` outside this module.
pub(crate) fn create_render_pipeline_pair(
    device: &wgpu::Device,
    vertex: &TrackedShader,
    fragment: &TrackedShader,
    spec: &RenderPipelineSpec<'_>,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: spec.label,
        layout: spec.layout,
        vertex: wgpu::VertexState {
            module: &vertex.module,
            entry_point: spec.vertex_entry,
            compilation_options: Default::default(),
            buffers: spec.vertex_buffers,
        },
        primitive: spec.primitive,
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &fragment.module,
            entry_point: spec.fragment_entry,
            compilation_options: wgpu::PipelineCompilationOptions {
                constants: spec.fragment_constants,
                ..Default::default()
            },
            targets: spec.targets,
        }),
        multiview_mask: None,
        cache: spec.cache,
    })
}

/// Single `wgpu::ShaderModule` paired with an optional Vulkan Naga IR release guard.
///
/// Cloning keeps the shared `Arc<ShaderIrGuard>` alive so no surviving handle can outlive its
/// Vulkan Naga IR and fail a later pipeline build. The inner `wgpu::ShaderModule` stays private
/// (no `Deref`, raw getter, or borrowing closure) so callers can only build pipelines directly
/// and never detach or clone a bare `wgpu::ShaderModule`.
#[derive(Clone)]
pub struct TrackedShader {
    module: wgpu::ShaderModule,
    ir_guard: Option<std::sync::Arc<ShaderIrGuard>>,
}

impl TrackedShader {
    /// Wraps an already-built `wgpu::ShaderModule` (such as precompiled bytecode or test shaders)
    /// without a Vulkan Naga IR guard.
    pub fn untracked(module: wgpu::ShaderModule) -> Self {
        Self { module, ir_guard: None }
    }

    /// Creates a WGSL `wgpu::ShaderModule` and binds any captured Vulkan Naga IR to the lifetime
    /// of this [`TrackedShader`] and its clones.
    pub fn from_wgsl(device: &wgpu::Device, label: Option<&str>, wgsl: &str) -> Self {
        let (module, releaser) = vulkan_ir::capture(|| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label,
                source: wgpu::ShaderSource::Wgsl(wgsl.into()),
            })
        });
        Self { module, ir_guard: ShaderIrGuard::new(releaser) }
    }

    /// Builds a render pipeline using this shader for both vertex and fragment stages without
    /// exposing the underlying `wgpu::ShaderModule`.
    pub(crate) fn create_render_pipeline(
        &self,
        device: &wgpu::Device,
        spec: &RenderPipelineSpec<'_>,
    ) -> wgpu::RenderPipeline {
        create_render_pipeline_pair(device, self, self, spec)
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn with_test_guard(
        module: wgpu::ShaderModule,
        ir_guard: Option<std::sync::Arc<ShaderIrGuard>>,
    ) -> Self {
        Self { module, ir_guard }
    }

    #[cfg(all(test, any(target_os = "android", target_os = "linux")))]
    pub(crate) fn has_ir_guard(&self) -> bool {
        self.ir_guard.is_some()
    }
}

impl PartialEq for TrackedShader {
    fn eq(&self, other: &Self) -> bool {
        self.module == other.module
    }
}

impl Eq for TrackedShader {}

impl std::fmt::Debug for TrackedShader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrackedShader")
            .field("module", &self.module)
            .field("tracked", &self.ir_guard.is_some())
            .finish()
    }
}

/// The uber shader's modules: one WGSL (or metallib) module for both stages, or one
/// precompiled module per stage.
///
/// Both stages are [`TrackedShader`] handles carrying the shared `Arc<ShaderIrGuard>`, so cloning
/// `vertex` or `fragment` preserves the Vulkan Naga IR lifetime and never exposes a detached raw
/// `wgpu::ShaderModule`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shaders {
    pub vertex: TrackedShader,
    pub fragment: TrackedShader,
}

impl Shaders {
    pub fn one(module: wgpu::ShaderModule) -> Self {
        let tracked = TrackedShader::untracked(module);
        Self { vertex: tracked.clone(), fragment: tracked }
    }

    /// Creates a single WGSL `wgpu::ShaderModule` for both stages and binds any captured Vulkan
    /// Naga IR to the lifetime of both [`TrackedShader`] fields and all their clones.
    pub fn from_wgsl(device: &wgpu::Device, label: Option<&str>, wgsl: &str) -> Self {
        let tracked = TrackedShader::from_wgsl(device, label, wgsl);
        Self { vertex: tracked.clone(), fragment: tracked }
    }

    /// Builds a render pipeline using `self.vertex` and `self.fragment` without exposing
    /// detached raw `wgpu::ShaderModule` handles.
    pub(crate) fn create_render_pipeline(
        &self,
        device: &wgpu::Device,
        spec: &RenderPipelineSpec<'_>,
    ) -> wgpu::RenderPipeline {
        create_render_pipeline_pair(device, &self.vertex, &self.fragment, spec)
    }

    #[cfg(all(test, any(target_os = "android", target_os = "linux")))]
    pub(crate) fn has_ir_guard(&self) -> bool {
        self.vertex.has_ir_guard() && self.fragment.has_ir_guard()
    }
}

/// What a caller does when its precompiled shader is refused: makes it from WGSL.
#[cfg(target_os = "windows")]
pub const WGSL: &str = "compiling WGSL";

/// Whether the bytecode was compiled from the WGSL this build joined (render/uber_wgsl.rs).
#[cfg(target_os = "windows")]
pub const WGSL_MATCHES: bool = super::uber_wgsl::same(super::uber_wgsl::WINDFOIL_BLAKE3, UBER_DXBC_WGSL_BLAKE3);

/// Whether it was compiled for Windfoil's pipeline layout as this build has it.
#[cfg(target_os = "windows")]
pub const ABI_MATCHES: bool = super::variant::windfoil_abi_hash() == UBER_DXBC_ABI_FNV64;

// A build whose layout isn't the bytecode's warns, as build.rs does for the WGSL.
#[cfg(target_os = "windows")]
const _: () = Layout::<ABI_MATCHES>::check();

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
    #[deprecated(note = "the precompiled DX12 uber shader was compiled for another pipeline layout, so it isn't used: \
        run `cargo run -p rune --example regen_dxbc` on Windows")]
    const fn check() {}
}

/// The precompiled Windfoil uber shader and its pipeline on a DX12 device, when the bytecode
/// matches Windfoil's WGSL and layout and the driver takes it.
#[cfg(target_os = "windows")]
pub fn uber<T>(device: &wgpu::Device, make_pipeline: impl FnOnce(&Shaders) -> T) -> Option<(Shaders, T)> {
    load(device, (VERTEX, FRAGMENT), "uber", uber_fresh, WGSL, make_pipeline)
}

/// [`uber`] for the subpixel variant.
#[cfg(target_os = "windows")]
pub fn uber_dual<T>(device: &wgpu::Device, make_pipeline: impl FnOnce(&Shaders) -> T) -> Option<(Shaders, T)> {
    load(device, (VERTEX_DUAL, FRAGMENT_DUAL), "subpixel uber", uber_fresh, WGSL, make_pipeline)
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
pub fn uber_pinned_slot<T>(device: &wgpu::Device, slot: usize, make_pipeline: impl FnOnce(&Shaders) -> T) -> Option<(Shaders, T)> {
    let at = pinned_spec_index(slot)?;
    let spec = super::variant::DXBC_PINNED[at];
    let fragment = Some(FRAGMENT_PINNED[at]).filter(|f| !f.is_empty())?;
    load(device, (VERTEX, fragment), "pinned uber", || uber_fresh() && pinned_fresh(at, spec), "the general shader draws that kind", make_pipeline)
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
    !fs_now[at].is_empty()
        && same(wgsl_now[at], wgsl_rec[at])
        && same(fs_now[at], fs_rec[at])
        && same(vs_now, vs_rec)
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
        fresh[at] = pinned_fresh_at(
            at,
            &super::uber_wgsl::PINNED_WGSL_BLAKE3,
            &super::uber_wgsl::PINNED_FS_BLAKE3,
            super::uber_wgsl::PINNED_VS_BLAKE3,
            &UBER_DXBC_PINNED_WGSL_BLAKE3,
            &UBER_DXBC_PINNED_FS_BLAKE3,
            UBER_DXBC_PINNED_VS_BLAKE3,
        );
        at += 1;
    }
    fresh
};

#[cfg(target_os = "windows")]
fn emit_precompiled_fallback(message: &str) {
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Shader,
        rune_core::diagnostic::DiagnosticSeverity::Degraded,
        rune_core::diagnostic::DiagnosticCode::ShaderPrecompiledFallback,
        None,
        message,
    );
}

/// [`PINNED_FRESH`] for the fragment at `at`; says once for each stale slot (build.rs warns too).
#[cfg(target_os = "windows")]
fn pinned_fresh(at: usize, spec: super::variant::DxbcPinnedSpec) -> bool {
    if !PINNED_FRESH[at] {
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
            let msg = format!("the precompiled DX12 fragment pinned to {tag} (uber.fs-{tag}.dxbc) wasn't compiled from this shader beside this vertex stage, so the general shader draws that kind (scrolling on the slow path); rebuild it with `cargo run -p rune --example regen_dxbc` on Windows");
            eprintln!("rune: {msg}");
            emit_precompiled_fallback(&msg);
        }
    }
    PINNED_FRESH[at]
}
/// The straight-alpha pass (render/surface_alpha.rs) from its precompiled stages, when they were
/// compiled from `wgsl` and the driver takes them.
#[cfg(target_os = "windows")]
pub fn surface_alpha<T>(device: &wgpu::Device, wgsl: &str, make_pipeline: impl FnOnce(&Shaders) -> T) -> Option<(Shaders, T)> {
    load(device, (ALPHA_VERTEX, ALPHA_FRAGMENT), "straight alpha", || compiled_from(wgsl, ALPHA_DXBC_WGSL_BLAKE3, "straight alpha"), WGSL, make_pipeline)
}

/// Whether a pass's bytecode came from `wgsl` (its `\r\n` read as `\n`, as build.rs reads the
/// uber shader's); says so when it didn't.
#[cfg(target_os = "windows")]
fn compiled_from(wgsl: &str, recorded: &str, what: &str) -> bool {
    // Copy the source only when it has a `\r` to normalize; LF-only WGSL hashes as it is.
    let lf: std::borrow::Cow<'_, str> = if wgsl.contains('\r') { wgsl.replace("\r\n", "\n").into() } else { wgsl.into() };
    let now = blake3::hash(lf.as_bytes()).to_hex();
    if now.as_str() == recorded { return true; }
    let msg = format!("the precompiled DX12 {what} shader was built from other WGSL (blake3 {recorded}, now {now}); compiling WGSL. Rebuild it with `cargo run -p rune --example regen_dxbc` on Windows");
    eprintln!("rune: {msg}");
    emit_precompiled_fallback(&msg);
    false
}

#[cfg(target_os = "windows")]
fn load<T>(device: &wgpu::Device, (vertex, fragment): (&'static [u8], &'static [u8]), what: &str, fresh: impl FnOnce() -> bool, otherwise: &str,
    make_pipeline: impl FnOnce(&Shaders) -> T) -> Option<(Shaders, T)> {
    load_modules(device, &[(vertex, "vs"), (fragment, "fs")], what, fresh, otherwise, |modules| {
        let shaders = Shaders {
            vertex: TrackedShader::untracked(modules[0].clone()),
            fragment: TrackedShader::untracked(modules[1].clone()),
        };
        let pipeline = make_pipeline(&shaders);
        (shaders, pipeline)
    })
}

/// Makes a passthrough module from each `(bytecode, entry point)` and hands them to
/// `make_pipelines`, when this is a DX12 device that takes bytecode and `fresh` says it's this
/// build's; `None` (so the caller does `otherwise`, which a refusal names) when not, or when the driver refuses it.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn load_modules<T>(device: &wgpu::Device, blobs: &[(&'static [u8], &'static str)], what: &str, fresh: impl FnOnce() -> bool, otherwise: &str,
    make_pipelines: impl FnOnce(&[wgpu::ShaderModule]) -> T) -> Option<T> {
    if device.adapter_info().backend != wgpu::Backend::Dx12 || !device.features().contains(wgpu::Features::PASSTHROUGH_SHADERS) || !enabled() {
        return None;
    }
    if !fresh() { return None; }
    let module = |blob: &'static [u8], entry: &'static str| {
        // SAFETY: the bytecode is FXC's compile of the HLSL wgpu generates for this pass's WGSL with
        // its layout (regen_dxbc; `fresh` checked it's that WGSL), so it binds what the layout declares.
        unsafe {
            device.create_shader_module_passthrough(wgpu::ShaderModuleDescriptorPassthrough {
                label: Some(what),
                entry_points: std::borrow::Cow::Owned(vec![wgpu::PassthroughShaderEntryPoint { name: entry.into(), workgroup_size: (0, 0, 0) }]),
                dxil: Some(std::borrow::Cow::Borrowed(blob)),
                ..Default::default()
            })
        }
    };
    let modules: Vec<wgpu::ShaderModule> = blobs.iter().map(|&(blob, entry)| module(blob, entry)).collect();
    checked(device, what, otherwise, || make_pipelines(&modules))
}

/// `make`'s pipelines from precompiled modules, or `None` (said once on stderr, with what the
/// caller does `otherwise`) when the driver refuses them.
#[cfg(target_os = "windows")]
pub fn checked<T>(device: &wgpu::Device, what: &str, otherwise: &str, make: impl FnOnce() -> T) -> Option<T> {
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let made = make();
    let refused = pollster::block_on(internal.pop()).or(pollster::block_on(validation.pop()));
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

/// The backdrop blur's down and up passes (render/backdrop_blur.rs): its vertex stage and its
/// `fs_down` and `fs_up` fragment stages, when they were compiled from `wgsl`.
#[cfg(target_os = "windows")]
pub fn backdrop_blur<T>(device: &wgpu::Device, wgsl: &str, make_pipelines: impl FnOnce(&[wgpu::ShaderModule]) -> T) -> Option<T> {
    let blobs = [(BACKDROP_BLUR[0], "vs"), (BACKDROP_BLUR[1], "fs_down"), (BACKDROP_BLUR[2], "fs_up")];
    load_modules(device, &blobs, "backdrop blur", || compiled_from(wgsl, BACKDROP_BLUR_DXBC_WGSL_BLAKE3, "backdrop blur"), WGSL, make_pipelines)
}

/// The backdrop blur's composite stages, which bind the uber shader's group 0: when they were
/// compiled from `wgsl` and for this build's uber layout. Its pipelines are made per target format
/// later, each through [`checked`].
#[cfg(target_os = "windows")]
pub fn backdrop_composite(device: &wgpu::Device, wgsl: &str) -> Option<Shaders> {
    let fresh = || ABI_MATCHES && compiled_from(wgsl, BACKDROP_COMPOSITE_DXBC_WGSL_BLAKE3, "backdrop blur composite");
    load_modules(device, &[(BACKDROP_COMPOSITE[0], "vs"), (BACKDROP_COMPOSITE[1], "fs")], "backdrop blur composite", fresh, WGSL,
        |m| Shaders {
            vertex: TrackedShader::untracked(m[0].clone()),
            fragment: TrackedShader::untracked(m[1].clone()),
        })
}

/// The layer blur's vertex stage and its five fragment variants (render/layer_blur.rs `MODES`, the
/// WGSL's `MODE` and `ADDITIVE` overrides each compiled in), when they were compiled from `wgsl`.
#[cfg(target_os = "windows")]
pub fn layer_blur<T>(device: &wgpu::Device, wgsl: &str, make_pipelines: impl FnOnce(&[wgpu::ShaderModule]) -> T) -> Option<T> {
    let blobs = [(LAYER_BLUR_VERTEX, "vs"), (LAYER_BLUR_FRAGMENTS[0], "fs"), (LAYER_BLUR_FRAGMENTS[1], "fs"), (LAYER_BLUR_FRAGMENTS[2], "fs"),
        (LAYER_BLUR_FRAGMENTS[3], "fs"), (LAYER_BLUR_FRAGMENTS[4], "fs")];
    load_modules(device, &blobs, "layer gaussian", || compiled_from(wgsl, LAYER_BLUR_DXBC_WGSL_BLAKE3, "layer gaussian"), WGSL, make_pipelines)
}

/// Whether the shipped `glyph_compact` DXBC matches compact-glyph's own pipeline ABI
/// (Windfoil group 0 + dynamic 4 KiB style group 1 + 24 B `CompactGlyphInstance` vertex layout).
#[cfg(target_os = "windows")]
pub const GLYPH_COMPACT_ABI_MATCHES: bool =
    super::draw::compact_glyph::glyph_compact_abi_hash() == GLYPH_COMPACT_DXBC_ABI_FNV64;

/// Compile-time freshness of `glyph_compact.{vs,fs}.dxbc` against WGSL, stage hashes, and ABI.
#[cfg(target_os = "windows")]
pub const GLYPH_COMPACT_FRESH: bool = {
    use super::uber_wgsl::same;
    glyph_compact_ready(GLYPH_COMPACT[0], GLYPH_COMPACT[1], GLYPH_COMPACT_DXBC_WGSL_BLAKE3, GLYPH_COMPACT_DXBC_VS_BLAKE3, GLYPH_COMPACT_DXBC_FS_BLAKE3, GLYPH_COMPACT_DXBC_ABI_FNV64)
        && GLYPH_COMPACT_ABI_MATCHES
        && same(super::uber_wgsl::GLYPH_COMPACT_WGSL_BLAKE3, GLYPH_COMPACT_DXBC_WGSL_BLAKE3)
        && same(super::uber_wgsl::GLYPH_COMPACT_VS_BLAKE3, GLYPH_COMPACT_DXBC_VS_BLAKE3)
        && same(super::uber_wgsl::GLYPH_COMPACT_FS_BLAKE3, GLYPH_COMPACT_DXBC_FS_BLAKE3)
};

/// Pure presence predicate for precompiled `glyph_compact.wgsl` DXBC blobs and recorded metadata.
#[cfg(target_os = "windows")]
pub const fn glyph_compact_ready(vs: &[u8], fs: &[u8], recorded_wgsl: &str, recorded_vs: &str, recorded_fs: &str, recorded_abi: u64) -> bool {
    !vs.is_empty() && !fs.is_empty() && !recorded_wgsl.is_empty() && !recorded_vs.is_empty() && !recorded_fs.is_empty() && recorded_abi != 0
}

/// Pure freshness predicate verifying non-empty blobs/metadata, compact ABI, WGSL, and both stage hashes.
#[cfg(target_os = "windows")]
#[allow(clippy::too_many_arguments)]
pub fn glyph_compact_fresh_for(vs: &[u8], fs: &[u8], wgsl: &str, abi_now: u64, recorded_wgsl: &str, recorded_vs: &str, recorded_fs: &str, recorded_abi: u64) -> bool {
    if !glyph_compact_ready(vs, fs, recorded_wgsl, recorded_vs, recorded_fs, recorded_abi) || abi_now != recorded_abi { return false; }
    let lf: std::borrow::Cow<'_, str> = if wgsl.contains('\r') { wgsl.replace("\r\n", "\n").into() } else { wgsl.into() };
    blake3::hash(lf.as_bytes()).to_hex().as_str() == recorded_wgsl
        && blake3::hash(vs).to_hex().as_str() == recorded_vs
        && blake3::hash(fs).to_hex().as_str() == recorded_fs
}

#[cfg(target_os = "windows")]
fn stage_matches(blob: &[u8], recorded: &str, what: &str) -> bool {
    let now = blake3::hash(blob).to_hex();
    if now.as_str() == recorded { return true; }
    let msg = format!("the precompiled DX12 {what} bytecode doesn't match its recorded hash (blake3 {recorded}, now {now}); compiling WGSL. Rebuild it with `cargo run -p rune --example regen_dxbc` on Windows");
    eprintln!("rune: {msg}");
    emit_precompiled_fallback(&msg);
    false
}

/// The 24 B compact gray-glyph pass (`shaders/glyph_compact.wgsl`): from precompiled DXBC when
/// present, matching both stage hashes, `wgsl`, and compact-glyph's own ABI, and accepted by the driver.
#[cfg(target_os = "windows")]
pub fn glyph_compact<T>(device: &wgpu::Device, wgsl: &str, make_pipeline: impl FnOnce(&Shaders) -> T) -> Option<(Shaders, T)> {
    let [vs, fs] = GLYPH_COMPACT;
    if !glyph_compact_ready(vs, fs, GLYPH_COMPACT_DXBC_WGSL_BLAKE3, GLYPH_COMPACT_DXBC_VS_BLAKE3, GLYPH_COMPACT_DXBC_FS_BLAKE3, GLYPH_COMPACT_DXBC_ABI_FNV64) {
        return None;
    }
    let fresh = || {
        if !GLYPH_COMPACT_ABI_MATCHES {
            let msg = format!("the precompiled DX12 compact glyph shader was built for another pipeline layout (abi {GLYPH_COMPACT_DXBC_ABI_FNV64:#018x}, now {:#018x}); compiling WGSL. Rebuild it with `cargo run -p rune --example regen_dxbc` on Windows", super::draw::compact_glyph::glyph_compact_abi_hash());
            eprintln!("rune: {msg}");
            emit_precompiled_fallback(&msg);
            return false;
        }
        compiled_from(wgsl, GLYPH_COMPACT_DXBC_WGSL_BLAKE3, "compact glyph")
            && stage_matches(vs, GLYPH_COMPACT_DXBC_VS_BLAKE3, "compact glyph vertex")
            && stage_matches(fs, GLYPH_COMPACT_DXBC_FS_BLAKE3, "compact glyph fragment")
    };
    load_modules(device, &[(vs, "vs_glyph_compact"), (fs, "fs_glyph_compact")], "compact glyph", fresh, WGSL, |m| {
        let shaders = Shaders { vertex: TrackedShader::untracked(m[0].clone()), fragment: TrackedShader::untracked(m[1].clone()) };
        let pipeline = make_pipeline(&shaders);
        (shaders, pipeline)
    })
}
/// Whether the uber bytecode matches this build's Windfoil WGSL and layout; says why once when not.
#[cfg(target_os = "windows")]
fn uber_fresh() -> bool {
    if !WGSL_MATCHES || !ABI_MATCHES { stale(); }
    WGSL_MATCHES && ABI_MATCHES
}

/// Says once why the shipped bytecode can't be used, and how to rebuild it.
#[cfg(target_os = "windows")]
pub fn stale() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    let mut diag = None;
    ONCE.call_once(|| {
        let why = if WGSL_MATCHES {
            format!("the uber pipeline layout changed (it hashes {:#018x}; the bytecode's was {UBER_DXBC_ABI_FNV64:#018x})", super::variant::windfoil_abi_hash())
        } else {
            format!("the WGSL changed (blake3 {}; the bytecode's was {UBER_DXBC_WGSL_BLAKE3})", super::uber_wgsl::WINDFOIL_BLAKE3)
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
        fn drop(&mut self) { FORCE.with(|c| c.set(self.0)); }
    }
    let _restore = Restore(FORCE.with(|c| c.replace(Some(enabled))));
    f()
}
