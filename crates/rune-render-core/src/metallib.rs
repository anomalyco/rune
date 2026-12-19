//! Precompiled Metal library (`.metallib`) for Rune's uber shader on macOS.
//!
//! `wgpu` 30's Metal backend otherwise translates `shader.wgsl` through Naga to MSL and calls
//! `[MTLDevice newLibraryWithSource:options:error:]` on the XPC `MTLCompilerService` during
//! `Renderer::new`. Loading precompiled AIR bytecode via `Device::create_shader_module_passthrough`
//! skips WGSL parsing, validation, MSL codegen, and the Metal front-end compile on every launch.
//!
//! On wgpu's backend, other shaders stay on WGSL (Rune's own backend precompiles them too, in
//! `gpu/metal/builtin.rs`):
//! - `rune-fx` and `rune-light` bind runtime-sized `var<storage>`
//!   arrays (`_mslBufferSizes`), and `wgpu-hal` 30's `ShaderModuleSource::Passthrough` leaves
//!   `CompiledShader::sized_bindings` empty.
//! - `layer_blur` specializes WGSL `override` constants (`MODE`, `ADDITIVE`) per pipeline, which
//!   `ShaderModuleSource::Passthrough` does not evaluate.
//! - iOS (`target_os = "ios"`) uses a distinct `MTLB` platform tag (`ios` vs `ios-simulator` vs
//!   `macos`) and stays on WGSL for now.
//!
//! Note on `MTLBinaryArchive`: `wgpu-hal` 30's Metal `PipelineCache` implementation is a no-op, so
//! precompiling `.metallib` eliminates front-end MSL->AIR compilation while the final AIR->GPU ISA
//! step in `newRenderPipelineStateWithDescriptor` remains cached by the macOS Metal shader cache.
//! Supporting `MTLBinaryArchive` without forking `wgpu` would require `wgpu-hal` to wire
//! `MTLRenderPipelineDescriptor.binaryArchives` through `RenderPipelineDescriptor::cache`.
//!
//! Rune's own Metal backend (`metal-backend`) loads `uber_native.metallib` instead: the MSL that
//! backend emits (vertex descriptors rather than wgpu-hal's vertex pulling), in MSL 3.0.

include!("uber/metallib_hash.rs");

#[cfg(all(target_os = "macos", feature = "metal-backend"))]
pub const UBER_NATIVE_METALLIB: &[u8] = super::uber_wgsl::UBER_NATIVE_METALLIB_BYTES;

pub const UBER_VERTEX_ATTRS: [rune_gpu::VertexAttribute; 8] = rune_gpu::vertex_attr_array![
    0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4,
    4 => Float32x4, 5 => Float32x4, 6 => Float32x4, 7 => Uint32x4
];

#[cfg(all(any(test, feature = "test-hooks"), target_os = "macos"))]
pub const METAL_COMPILE_FLAGS: &str =
    "-std=macos-metal2.3 -mmacosx-version-min=11.0 -fpreserve-invariance -Wno-unused-const-variable -O2";

/// Rune's Metal backend picks MSL 3.0 or later, so needs macOS 13.
#[cfg(all(any(test, feature = "test-hooks"), target_os = "macos", feature = "metal-backend"))]
pub const NATIVE_METAL_COMPILE_FLAGS: &str =
    "-std=metal3.0 -mmacosx-version-min=13.0 -fpreserve-invariance -Wno-unused-const-variable -O2";
#[cfg(all(any(test, feature = "test-hooks"), target_os = "macos", feature = "metal-backend"))]
pub const NATIVE_MSL_VERSION: (u8, u8) = (3, 0);

#[cfg(target_os = "macos")]
std::thread_local! {
    static FORCE_METALLIB: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static METALLIB_LOADS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// clip.wgsl and shader.wgsl, joined when Rune builds (render/uber_wgsl.rs).
pub fn uber_wgsl() -> &'static str {
    super::uber_wgsl::classic()
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn uber_wgsl_hash(wgsl: &str) -> rune_core::blake3::Hash {
    rune_core::blake3::hash(wgsl.as_bytes())
}

pub const fn uber_bind_entries() -> [rune_gpu::BindGroupLayoutEntry; 7] {
    let uniform = rune_gpu::BindingType::Buffer {
        ty: rune_gpu::BufferBindingType::Uniform,
        has_dynamic_offset: false,
        min_binding_size: None,
    };
    let spatial = rune_gpu::BindingType::Buffer {
        ty: rune_gpu::BufferBindingType::Uniform,
        has_dynamic_offset: false,
        min_binding_size: std::num::NonZeroU64::new(super::SPATIAL_TABLE_BYTES as u64),
    };
    let atlas = rune_gpu::BindingType::Texture {
        sample_type: rune_gpu::TextureSampleType::Float { filterable: false },
        view_dimension: rune_gpu::TextureViewDimension::D2,
        multisampled: false,
    };
    let images = rune_gpu::BindingType::Texture {
        sample_type: rune_gpu::TextureSampleType::Float { filterable: true },
        view_dimension: rune_gpu::TextureViewDimension::D2,
        multisampled: false,
    };
    let sampler = rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering);
    [
        rune_gpu::BindGroupLayoutEntry { binding: 0, visibility: rune_gpu::ShaderStages::VERTEX_FRAGMENT, ty: uniform, count: None },
        rune_gpu::BindGroupLayoutEntry { binding: 1, visibility: rune_gpu::ShaderStages::FRAGMENT, ty: atlas, count: None },
        rune_gpu::BindGroupLayoutEntry { binding: 2, visibility: rune_gpu::ShaderStages::FRAGMENT, ty: images, count: None },
        rune_gpu::BindGroupLayoutEntry { binding: 3, visibility: rune_gpu::ShaderStages::VERTEX_FRAGMENT, ty: uniform, count: None },
        rune_gpu::BindGroupLayoutEntry { binding: 4, visibility: rune_gpu::ShaderStages::FRAGMENT, ty: sampler, count: None },
        // The image atlas's plain `Rgba8Unorm` view (`images_plain`).
        rune_gpu::BindGroupLayoutEntry { binding: 6, visibility: rune_gpu::ShaderStages::FRAGMENT, ty: images, count: None },
        // Static 256-entry `SpatialNode` table (`12,288 B`, slot 0 = identity).
        rune_gpu::BindGroupLayoutEntry { binding: 7, visibility: rune_gpu::ShaderStages::VERTEX_FRAGMENT, ty: spatial, count: None },
    ]
}

pub fn uber_pipeline_layout<'a>(layouts: &'a [Option<&'a rune_gpu::BindGroupLayout>; 1]) -> rune_gpu::PipelineLayoutDescriptor<'a> {
    rune_gpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: layouts,
        immediate_size: 0,
    }
}

pub const fn uber_vertex_layout() -> rune_gpu::VertexBufferLayout<'static> {
    rune_gpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<super::Instance>() as u64,
        step_mode: rune_gpu::VertexStepMode::Instance,
        attributes: &UBER_VERTEX_ATTRS,
    }
}

pub const fn uber_primitive() -> rune_gpu::PrimitiveState {
    rune_gpu::PrimitiveState {
        topology: rune_gpu::PrimitiveTopology::TriangleStrip,
        strip_index_format: None,
        front_face: rune_gpu::FrontFace::Ccw,
        cull_mode: None,
        unclipped_depth: false,
        polygon_mode: rune_gpu::PolygonMode::Fill,
        conservative: false,
    }
}

// Descriptor values shared with Renderer::create, not their source spelling or labels.
// WGSL, generated MSL, and the actual Naga options have separate fingerprints below.
#[cfg(any(any(test, feature = "test-hooks"), target_os = "macos"))]
pub const fn uber_abi_hash() -> u64 {
    layout_hash(&uber_bind_entries(), &uber_vertex_layout(), uber_primitive())
}

/// [`uber_abi_hash`] for another set of uber bindings (the Windfoil variant's).
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub const fn abi_hash_of(entries: &[rune_gpu::BindGroupLayoutEntry]) -> u64 {
    layout_hash(entries, &uber_vertex_layout(), uber_primitive())
}

#[cfg(any(any(test, feature = "test-hooks"), target_os = "macos", target_os = "windows"))]
pub const fn layout_hash(entries: &[rune_gpu::BindGroupLayoutEntry], vertex: &rune_gpu::VertexBufferLayout<'_>, primitive: rune_gpu::PrimitiveState) -> u64 {
    // The uber pipeline has one bind group and no immediates.
    descriptor_hash(entries, vertex, primitive, 1, 0)
}

#[cfg(any(any(test, feature = "test-hooks"), target_os = "macos", target_os = "windows"))]
const fn hash_bind_entries(mut h: Fnv, entries: &[rune_gpu::BindGroupLayoutEntry]) -> Fnv {
    h = h.word(entries.len() as u64);
    let mut i = 0;
    while i < entries.len() {
        let rune_gpu::BindGroupLayoutEntry { binding, visibility, ty, count } = entries[i];
        h = h.word(binding as u64).word(visibility.bits() as u64).word(match count { Some(n) => n.get() as u64, None => 0 });
        h = match ty {
            rune_gpu::BindingType::Buffer { ty, has_dynamic_offset, min_binding_size } => h.word(1)
                .word(match ty { rune_gpu::BufferBindingType::Uniform => 0, rune_gpu::BufferBindingType::Storage { read_only } => 1 + read_only as u64 })
                .word(has_dynamic_offset as u64).word(match min_binding_size { Some(n) => n.get(), None => 0 }),
            rune_gpu::BindingType::Texture { sample_type, view_dimension, multisampled } => h.word(2)
                .word(match sample_type {
                    rune_gpu::TextureSampleType::Float { filterable } => filterable as u64,
                    rune_gpu::TextureSampleType::Depth => 2,
                    rune_gpu::TextureSampleType::Sint => 3,
                    rune_gpu::TextureSampleType::Uint => 4,
                })
                .word(view_dimension as u64).word(multisampled as u64),
            rune_gpu::BindingType::Sampler(ty) => h.word(3).word(match ty {
                rune_gpu::SamplerBindingType::Filtering => 0,
                rune_gpu::SamplerBindingType::NonFiltering => 1,
                rune_gpu::SamplerBindingType::Comparison => 2,
            }),
            _ => panic!("audit a new uber binding type before precompiling a shader for it"),
        };
        i += 1;
    }
    h
}

#[cfg(any(any(test, feature = "test-hooks"), target_os = "macos", target_os = "windows"))]
const fn hash_vertex_and_primitive(
    mut h: Fnv,
    vertex: &rune_gpu::VertexBufferLayout<'_>,
    primitive: rune_gpu::PrimitiveState,
    groups: usize,
    immediate_size: u32,
) -> u64 {
    let rune_gpu::VertexBufferLayout { array_stride, step_mode, attributes } = *vertex;
    h = h.word(array_stride).word(step_mode as u64).word(attributes.len() as u64);
    let mut i = 0;
    while i < attributes.len() {
        let rune_gpu::VertexAttribute { format, offset, shader_location } = attributes[i];
        h = h.word(format as u64).word(offset).word(shader_location as u64);
        i += 1;
    }
    let rune_gpu::PrimitiveState { topology, strip_index_format, front_face, cull_mode, unclipped_depth, polygon_mode, conservative } = primitive;
    h.word(topology as u64).word(match strip_index_format { Some(f) => 1 + f as u64, None => 0 }).word(front_face as u64)
        .word(match cull_mode { Some(f) => 1 + f as u64, None => 0 }).word(unclipped_depth as u64).word(polygon_mode as u64)
        .word(conservative as u64).word(groups as u64).word(immediate_size as u64).0
}

/// FNV-1a of every value of the bindings, vertex layout, primitive state, group count and
/// immediate size that decides what a precompiled uber shader binds. A `const fn`: the build
/// knows the layout's hash, so a launch compares nothing. Destructured whole, so a field wgpu
/// adds doesn't compile until it's hashed too.
#[cfg(any(any(test, feature = "test-hooks"), target_os = "macos", target_os = "windows"))]
pub const fn descriptor_hash(entries: &[rune_gpu::BindGroupLayoutEntry], vertex: &rune_gpu::VertexBufferLayout<'_>, primitive: rune_gpu::PrimitiveState, groups: usize, immediate_size: u32) -> u64 {
    hash_vertex_and_primitive(hash_bind_entries(Fnv(0xcbf29ce484222325), entries), vertex, primitive, groups, immediate_size)
}

/// FNV-1a of a multi-group pipeline layout (all bind groups in order), vertex buffer layout,
/// primitive state, group count, and immediate size.
#[cfg(any(any(test, feature = "test-hooks"), target_os = "macos", target_os = "windows"))]
pub const fn multi_group_descriptor_hash(
    group_entries: &[&[rune_gpu::BindGroupLayoutEntry]],
    vertex: &rune_gpu::VertexBufferLayout<'_>,
    primitive: rune_gpu::PrimitiveState,
    immediate_size: u32,
) -> u64 {
    let mut h = Fnv(0xcbf29ce484222325).word(group_entries.len() as u64);
    let mut group = 0;
    while group < group_entries.len() {
        h = hash_bind_entries(h.word(group as u64), group_entries[group]);
        group += 1;
    }
    hash_vertex_and_primitive(h, vertex, primitive, group_entries.len(), immediate_size)
}

/// FNV-1a, a word at a time, for constants.
#[cfg(any(any(test, feature = "test-hooks"), target_os = "macos", target_os = "windows"))]
struct Fnv(u64);

#[cfg(any(any(test, feature = "test-hooks"), target_os = "macos", target_os = "windows"))]
impl Fnv {
    const fn word(self, value: u64) -> Fnv {
        let (mut h, mut i) = (self.0, 0);
        while i < 8 {
            h = (h ^ ((value >> (8 * i)) & 0xff)).wrapping_mul(0x100000001b3);
            i += 1;
        }
        Fnv(h)
    }
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x100000001b3);
    }
    h
}

#[cfg(target_os = "macos")]
pub fn try_classic_uber<T>(
    device: &rune_gpu::Device,
    mut make_pipeline: impl FnMut(&super::dxbc::Shaders) -> T,
) -> Option<(super::dxbc::Shaders, T)> {
    if metallib_enabled()
        && let Some((shader, pipeline)) = try_uber_metallib(device, uber_metallib(device), UBER_WGSL_BLAKE3, |shader| make_pipeline(&super::dxbc::Shaders::one(shader.clone())))
    {
        METALLIB_LOADS.with(|n| n.set(n.get() + 1));
        return Some((super::dxbc::Shaders::one(shader), pipeline));
    }
    None
}

pub fn uber_shader_and_pipeline(
    device: &rune_gpu::Device,
    #[cfg_attr(not(any(feature = "uber-shaders", test)), allow(unused_mut))]
    mut make_pipeline: impl FnMut(&super::dxbc::Shaders) -> rune_gpu::RenderPipeline,
) -> Result<(super::dxbc::Shaders, rune_gpu::RenderPipeline), super::shader_check::ShaderError> {
    #[cfg(not(any(feature = "uber-shaders", test)))]
    {
        let _ = (device, &mut make_pipeline);
        Err(super::shader_check::ShaderError {
            kind: super::shader_check::ShaderErrorKind::Rejected,
            message: "uber shaders disabled; enable `uber-shaders`".into(),
        })
    }
    #[cfg(any(feature = "uber-shaders", test))]
    {
        #[cfg(any(test, feature = "test-hooks"))]
        let refuse_classic = super::shader_check::refuse_classic();
        #[cfg(all(not(any(test, feature = "test-hooks")), target_os = "macos"))]
        let refuse_classic = false;
        #[cfg(target_os = "macos")]
        if !refuse_classic
            && let Some(pair) = try_classic_uber(device, &mut make_pipeline)
        {
            return Ok(pair);
        }
        #[cfg(any(test, feature = "test-hooks"))]
        let wgsl = if refuse_classic { super::shader_check::INVALID_WGSL } else { uber_wgsl() };
        #[cfg(not(any(test, feature = "test-hooks")))]
        let wgsl = uber_wgsl();
        // Windows ships bytecode for Windfoil alone (render/dxbc.rs): Classic compiles its WGSL there.
        super::shader_check::checked_sync(device, || {
            let shaders = super::dxbc::Shaders::from_wgsl(device, Some("uber"), wgsl);
            let pipeline = make_pipeline(&shaders);
            (shaders, pipeline)
        })
    }
}

#[cfg(target_os = "macos")]
pub fn metallib_enabled() -> bool {
    if let Some(forced) = FORCE_METALLIB.with(std::cell::Cell::get) {
        return forced;
    }
    !rune_core::env::flag("RUNE_DISABLE_METALLIB")
}

#[cfg(all(any(test, feature = "test-hooks"), target_os = "macos"))]
pub fn thread_loads() -> usize {
    METALLIB_LOADS.with(std::cell::Cell::get)
}

/// Whether `device` is Rune's own Metal backend's.
#[cfg(target_os = "macos")]
pub fn native(device: &rune_gpu::Device) -> bool {
    #[cfg(feature = "metal-backend")]
    { rune_gpu::metal::raw_device(device).is_some() }
    #[cfg(not(feature = "metal-backend"))]
    { let _ = device; false }
}

/// The library built for `device`'s backend.
#[cfg(target_os = "macos")]
fn uber_metallib(device: &rune_gpu::Device) -> &'static [u8] {
    #[cfg(feature = "metal-backend")]
    if native(device) {
        return UBER_NATIVE_METALLIB;
    }
    let _ = device;
    &[]
}

/// Whether the libraries were built for this build's uber layout.
#[cfg(target_os = "macos")]
const ABI_MATCHES: bool = uber_abi_hash() == UBER_ABI_FNV64;
#[cfg(all(
    target_os = "macos",
    any(feature = "metal-backend", feature = "wgpu-metal-fallback"),
))]
const _: () = if super::uber_wgsl::REQUIRE_PRECOMPILED_SHADERS {
    assert!(
        ABI_MATCHES,
        "RUNE_REQUIRE_PRECOMPILED_SHADERS is set, and uber.metallib was compiled for another pipeline layout: run scripts/precompile-metal-shaders.sh on a Mac"
    );
    assert!(
        super::uber_wgsl::same(super::uber_wgsl::CLASSIC_BLAKE3, UBER_WGSL_BLAKE3),
        "RUNE_REQUIRE_PRECOMPILED_SHADERS is set, and uber.metallib was compiled from other WGSL: run scripts/precompile-metal-shaders.sh on a Mac"
    );
};

#[cfg(target_os = "macos")]
fn emit_metallib_fallback(message: &str) {
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Shader,
        rune_core::diagnostic::DiagnosticSeverity::Degraded,
        rune_core::diagnostic::DiagnosticCode::ShaderPrecompiledFallback,
        None,
        message,
    );
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub fn try_uber_metallib<T>(
    device: &rune_gpu::Device,
    metallib: &[u8],
    expected_wgsl_hash: &str,
    make_pipeline: impl FnOnce(&rune_gpu::ShaderModule) -> T,
) -> Option<(rune_gpu::ShaderModule, T)> {
    if !native(device) {
        return None;
    }
    if metallib.is_empty() || metallib != uber_metallib(device) || !ABI_MATCHES {
        emit_metallib_fallback("uber.metallib does not match this build's layout; compiling uber shader from WGSL");
        return None;
    }
    // Compare against the lazily cached live BLAKE3 of the embedded WGSL sources.
    if super::uber_wgsl::classic_blake3() != expected_wgsl_hash {
        emit_metallib_fallback("uber.metallib WGSL hash is stale; compiling uber shader from WGSL");
        return None;
    }
    let validation_scope = device.push_error_scope(rune_gpu::ErrorFilter::Validation);
    let memory_scope = device.push_error_scope(rune_gpu::ErrorFilter::OutOfMemory);
    let internal_scope = device.push_error_scope(rune_gpu::ErrorFilter::Internal);
    // SAFETY: only our embedded macOS library is accepted, never caller-provided shader code.
    // Its validated Naga MSL retains bounds checks and loop bounding; the ABI fingerprint above
    // covers the renderer's bindings, immediates and vertex/primitive layout. Freshness tests
    // cover the generator's actual MSL/options; pixel equivalence guards backend patch updates.
    // Vertex pulling uses buffer(30), and Metal supplies its sizes even for passthrough.
    // No storage/workgroup arrays or specialization constants are used (HAL cannot reflect those
    // from passthrough). Unsupported OS/GPU libraries and pipeline linkage failures are caught
    // before any draw. Pixel equivalence and regeneration tests check the committed artifact.
    let Ok(shader) = device.create_shader_metallib(
        Some("uber"),
        metallib,
        &[("vs", [0; 3]), ("fs", [0; 3])],
    ) else {
        let _ = (
            rune_core::task::block_on(internal_scope.pop()),
            rune_core::task::block_on(memory_scope.pop()),
            rune_core::task::block_on(validation_scope.pop()),
        );
        emit_metallib_fallback("uber_native.metallib didn't load; compiling uber shader from WGSL");
        return None;
    };
    // Rune's backend keeps passthrough library load status on the module, so check it has both functions.
    #[cfg(feature = "metal-backend")]
    if native(device) && !rune_gpu::metal::module_ready(&shader) {
        let _ = (
            rune_core::task::block_on(internal_scope.pop()),
            rune_core::task::block_on(memory_scope.pop()),
            rune_core::task::block_on(validation_scope.pop()),
        );
        emit_metallib_fallback("uber_native.metallib didn't load; compiling uber shader from WGSL");
        return None;
    }
    // Metal may load the library but reject an entry point or its AIR at pipeline creation.
    // Keep all scopes active through that operation, before retaining the shader for later use.
    let pipeline = make_pipeline(&shader);
    let internal_err = rune_core::task::block_on(internal_scope.pop());
    let memory_err = rune_core::task::block_on(memory_scope.pop());
    let validation_err = rune_core::task::block_on(validation_scope.pop());
    if let Some(error) = internal_err.or(memory_err).or(validation_err) {
        emit_metallib_fallback(&format!(
            "uber.metallib was refused ({error}); compiling uber shader from WGSL"
        ));
        return None;
    }
    Some((shader, pipeline))
}

#[cfg(all(any(test, feature = "test-hooks"), target_os = "macos"))]
pub fn with_metallib_enabled<R>(enabled: bool, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<bool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            FORCE_METALLIB.with(|c| c.set(self.0));
        }
    }
    let prev = FORCE_METALLIB.with(|c| c.replace(Some(enabled)));
    let _guard = Guard(prev);
    f()
}

/// The MSL Rune's Metal backend compiles the uber shader to, which `uber_native.metallib` holds.
#[cfg(all(
    any(test, feature = "test-hooks"),
    target_os = "macos",
    feature = "metal-backend",
    feature = "metal-wgsl-compiler",
))]
pub fn native_uber_msl(wgsl: &str) -> [String; 2] {
    crate::register_wgsl_compiler();
    let (vs, fs) = rune_gpu::metal::render_msl(wgsl, &[&uber_bind_entries()], NATIVE_MSL_VERSION).expect("render_msl");
    [vs, fs]
}

#[cfg(all(any(test, feature = "test-hooks"), target_os = "macos", feature = "metal-backend"))]
pub fn native_uber_msl_hash([vs, fs]: &[String; 2]) -> rune_core::blake3::Hash {
    let mut hasher = rune_core::blake3::Hasher::new();
    for part in [NATIVE_METAL_COMPILE_FLAGS, vs, fs] {
        hasher.update(part.as_bytes());
        hasher.update(&[0]);
    }
    hasher.finalize()
}
