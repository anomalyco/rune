//! Compile-time WebGPU IDL string atoms and bounded short-string `JsValue` cache.
//!
//! Eliminates repeated `TextDecoder` UTF-8 -> UTF-16 string decoding across the WASM-JS boundary
//! for constant WebGPU dictionary keys, limit keys, core enum values, and short recurring strings
//! (texture formats, entry points, debug labels) while capping cached strings at `<= 8 KiB`
//! (`128` entries x `64` bytes). Large strings (`> 64` bytes) and WGSL shader sources (`Atom::Code`)
//! bypass the cache without evicting resident entries.

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use core::cell::{OnceCell, RefCell};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use wasm_bindgen::JsValue;

use crate::types::{ErrorFilter, IndexFormat, StoreOp, TextureAspect};

/// Maximum number of short dynamic strings retained in the bounded `JsValue` string cache.
pub(crate) const MAX_STR_CACHE_ENTRIES: usize = 128;

/// Maximum UTF-8 byte length eligible for the bounded `JsValue` string cache (`128 * 64 = 8 KiB`).
/// Strings strictly longer than this bypass the cache without evicting resident entries.
pub(crate) const MAX_STR_CACHE_BYTES: usize = 64;

macro_rules! define_atoms {
    ($($variant:ident => $idl:literal),* $(,)?) => {
        /// Compile-time table of constant WebGPU IDL dictionary keys, limit names, and core enum
        /// strings backed by per-thread lazily initialized `JsValue` slots on `wasm32`.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[repr(u16)]
        pub(crate) enum Atom {
            $($variant),*
        }

        impl Atom {
            /// Total number of atoms in the table.
            pub(crate) const COUNT: usize = 0 $(+ { let _ = Atom::$variant; 1 })*;

            /// Exhaustive list of all atoms for native bijectivity and spec-parity tests.
            #[cfg(test)]
            pub(crate) const ALL: &'static [Atom] = &[$(Atom::$variant),*];

            /// Exact WebGPU IDL string corresponding to this atom.
            #[inline]
            pub(crate) const fn as_str(self) -> &'static str {
                match self {
                    $(Atom::$variant => $idl),*
                }
            }
        }
    };
}

define_atoms!(
    // Descriptor, attachment, error, and DOM discovery keys.
    Access => "access",
    AddressModeU => "addressModeU",
    AddressModeV => "addressModeV",
    AddressModeW => "addressModeW",
    Alpha => "alpha",
    AlphaMode => "alphaMode",
    AlphaToCoverageEnabled => "alphaToCoverageEnabled",
    ArrayLayerCount => "arrayLayerCount",
    ArrayStride => "arrayStride",
    Aspect => "aspect",
    Attributes => "attributes",
    BaseArrayLayer => "baseArrayLayer",
    BaseMipLevel => "baseMipLevel",
    BeginningOfPassWriteIndex => "beginningOfPassWriteIndex",
    BindGroupLayouts => "bindGroupLayouts",
    Binding => "binding",
    Blend => "blend",
    Buffer => "buffer",
    Buffers => "buffers",
    ClearValue => "clearValue",
    Code => "code",
    Color => "color",
    ColorAttachments => "colorAttachments",
    ColorFormats => "colorFormats",
    ColorSpace => "colorSpace",
    Compare => "compare",
    Compute => "compute",
    Constants => "constants",
    Constructor => "constructor",
    Count => "count",
    CullMode => "cullMode",
    DepthBias => "depthBias",
    DepthBiasClamp => "depthBiasClamp",
    DepthBiasSlopeScale => "depthBiasSlopeScale",
    DepthClearValue => "depthClearValue",
    DepthCompare => "depthCompare",
    DepthFailOp => "depthFailOp",
    DepthLoadOp => "depthLoadOp",
    DepthOrArrayLayers => "depthOrArrayLayers",
    DepthReadOnly => "depthReadOnly",
    DepthSlice => "depthSlice",
    DepthStencil => "depthStencil",
    DepthStencilAttachment => "depthStencilAttachment",
    DepthStencilFormat => "depthStencilFormat",
    DepthStoreOp => "depthStoreOp",
    DepthWriteEnabled => "depthWriteEnabled",
    Device => "device",
    Dimension => "dimension",
    DstFactor => "dstFactor",
    EndOfPassWriteIndex => "endOfPassWriteIndex",
    Entries => "entries",
    EntryPoint => "entryPoint",
    ExternalTexture => "externalTexture",
    FailOp => "failOp",
    FlipY => "flipY",
    ForceFallbackAdapter => "forceFallbackAdapter",
    Format => "format",
    Fragment => "fragment",
    FrontFace => "frontFace",
    Gpu => "gpu",
    HasDynamicOffset => "hasDynamicOffset",
    Height => "height",
    IsFallbackAdapter => "isFallbackAdapter",
    Label => "label",
    Layout => "layout",
    LoadOp => "loadOp",
    LodMaxClamp => "lodMaxClamp",
    LodMinClamp => "lodMinClamp",
    MagFilter => "magFilter",
    MappedAtCreation => "mappedAtCreation",
    Mask => "mask",
    MaxAnisotropy => "maxAnisotropy",
    Message => "message",
    MinBindingSize => "minBindingSize",
    MinFilter => "minFilter",
    MipLevel => "mipLevel",
    MipLevelCount => "mipLevelCount",
    MipmapFilter => "mipmapFilter",
    Mode => "mode",
    Module => "module",
    Multisample => "multisample",
    Multisampled => "multisampled",
    Name => "name",
    Navigator => "navigator",
    OcclusionQuerySet => "occlusionQuerySet",
    Offset => "offset",
    Operation => "operation",
    Origin => "origin",
    PassOp => "passOp",
    PowerPreference => "powerPreference",
    PremultipliedAlpha => "premultipliedAlpha",
    Primitive => "primitive",
    QuerySet => "querySet",
    Reason => "reason",
    RequiredFeatures => "requiredFeatures",
    RequiredLimits => "requiredLimits",
    ResolveTarget => "resolveTarget",
    SampleCount => "sampleCount",
    SampleType => "sampleType",
    Sampler => "sampler",
    ShaderLocation => "shaderLocation",
    Size => "size",
    Source => "source",
    SrcFactor => "srcFactor",
    StencilBack => "stencilBack",
    StencilClearValue => "stencilClearValue",
    StencilFront => "stencilFront",
    StencilLoadOp => "stencilLoadOp",
    StencilReadMask => "stencilReadMask",
    StencilReadOnly => "stencilReadOnly",
    StencilStoreOp => "stencilStoreOp",
    StencilWriteMask => "stencilWriteMask",
    StepMode => "stepMode",
    StorageTexture => "storageTexture",
    StoreOp => "storeOp",
    StripIndexFormat => "stripIndexFormat",
    SubgroupMaxSize => "subgroupMaxSize",
    SubgroupMinSize => "subgroupMinSize",
    Targets => "targets",
    Texture => "texture",
    TimestampWrites => "timestampWrites",
    ToneMapping => "toneMapping",
    Topology => "topology",
    Type => "type",
    UnclippedDepth => "unclippedDepth",
    Usage => "usage",
    Vertex => "vertex",
    View => "view",
    ViewDimension => "viewDimension",
    ViewFormats => "viewFormats",
    Visibility => "visibility",
    Width => "width",
    WriteMask => "writeMask",
    X => "x",
    Y => "y",
    Z => "z",
    // GPUSupportedLimits keys.
    MaxTextureDimension1D => "maxTextureDimension1D",
    MaxTextureDimension2D => "maxTextureDimension2D",
    MaxTextureDimension3D => "maxTextureDimension3D",
    MaxTextureArrayLayers => "maxTextureArrayLayers",
    MaxBindGroups => "maxBindGroups",
    MaxBindGroupsPlusVertexBuffers => "maxBindGroupsPlusVertexBuffers",
    MaxBindingsPerBindGroup => "maxBindingsPerBindGroup",
    MaxDynamicUniformBuffersPerPipelineLayout => "maxDynamicUniformBuffersPerPipelineLayout",
    MaxDynamicStorageBuffersPerPipelineLayout => "maxDynamicStorageBuffersPerPipelineLayout",
    MaxSampledTexturesPerShaderStage => "maxSampledTexturesPerShaderStage",
    MaxSamplersPerShaderStage => "maxSamplersPerShaderStage",
    MaxStorageBuffersPerShaderStage => "maxStorageBuffersPerShaderStage",
    MaxStorageTexturesPerShaderStage => "maxStorageTexturesPerShaderStage",
    MaxUniformBuffersPerShaderStage => "maxUniformBuffersPerShaderStage",
    MaxUniformBufferBindingSize => "maxUniformBufferBindingSize",
    MaxStorageBufferBindingSize => "maxStorageBufferBindingSize",
    MinUniformBufferOffsetAlignment => "minUniformBufferOffsetAlignment",
    MinStorageBufferOffsetAlignment => "minStorageBufferOffsetAlignment",
    MaxVertexBuffers => "maxVertexBuffers",
    MaxBufferSize => "maxBufferSize",
    MaxVertexAttributes => "maxVertexAttributes",
    MaxVertexBufferArrayStride => "maxVertexBufferArrayStride",
    MaxInterStageShaderVariables => "maxInterStageShaderVariables",
    MaxColorAttachments => "maxColorAttachments",
    MaxColorAttachmentBytesPerSample => "maxColorAttachmentBytesPerSample",
    MaxComputeWorkgroupStorageSize => "maxComputeWorkgroupStorageSize",
    MaxComputeInvocationsPerWorkgroup => "maxComputeInvocationsPerWorkgroup",
    MaxComputeWorkgroupSizeX => "maxComputeWorkgroupSizeX",
    MaxComputeWorkgroupSizeY => "maxComputeWorkgroupSizeY",
    MaxComputeWorkgroupSizeZ => "maxComputeWorkgroupSizeZ",
    MaxComputeWorkgroupsPerDimension => "maxComputeWorkgroupsPerDimension",
    // Core WebGPU enum value atoms.
    Store => "store",
    Discard => "discard",
    Clear => "clear",
    Load => "load",
    Uint16 => "uint16",
    Uint32 => "uint32",
    All => "all",
    DepthOnly => "depth-only",
    StencilOnly => "stencil-only",
    Validation => "validation",
    OutOfMemory => "out-of-memory",
    Internal => "internal",
    Auto => "auto",
    Extended => "extended",
);

/// Maps [`StoreOp`] directly to its cached [`Atom`].
#[inline]
pub(crate) const fn store_op_atom(op: StoreOp) -> Atom {
    match op {
        StoreOp::Store => Atom::Store,
        StoreOp::Discard => Atom::Discard,
    }
}

/// Maps [`IndexFormat`] directly to its cached [`Atom`].
#[inline]
pub(crate) const fn index_format_atom(fmt: IndexFormat) -> Atom {
    match fmt {
        IndexFormat::Uint16 => Atom::Uint16,
        IndexFormat::Uint32 => Atom::Uint32,
    }
}

/// Maps [`TextureAspect`] directly to its cached [`Atom`].
#[inline]
pub(crate) const fn texture_aspect_atom(aspect: TextureAspect) -> Atom {
    match aspect {
        TextureAspect::StencilOnly => Atom::StencilOnly,
        TextureAspect::DepthOnly => Atom::DepthOnly,
        _ => Atom::All,
    }
}

/// Maps [`ErrorFilter`] directly to its cached [`Atom`].
#[inline]
pub(crate) const fn error_filter_atom(filter: ErrorFilter) -> Atom {
    match filter {
        ErrorFilter::Validation => Atom::Validation,
        ErrorFilter::OutOfMemory => Atom::OutOfMemory,
        ErrorFilter::Internal => Atom::Internal,
    }
}

/// Fixed-capacity FIFO cache for short strings (`<= MAX_STR_CACHE_BYTES` bytes, `<= 8 KiB` total).
///
/// Strings longer than [`MAX_STR_CACHE_BYTES`] bypass the cache entirely without evicting any
/// resident entry. Generic over `V` so the eviction and size-cap policy is unit-tested natively.
pub(crate) struct BoundedStrCache<V> {
    entries: Vec<(Box<str>, V)>,
    next_evict: usize,
}

impl<V> BoundedStrCache<V> {
    pub(crate) const fn new() -> Self {
        Self { entries: Vec::new(), next_evict: 0 }
    }

    pub(crate) fn with_or_insert<R>(
        &mut self,
        s: &str,
        make: impl FnOnce(&str) -> V,
        f: impl FnOnce(&V) -> R,
    ) -> R {
        if s.len() > MAX_STR_CACHE_BYTES {
            let transient = make(s);
            return f(&transient);
        }
        if let Some(pos) = self.entries.iter().position(|(k, _)| k.as_ref() == s) {
            return f(&self.entries[pos].1);
        }
        let val = make(s);
        let idx = if self.entries.len() < MAX_STR_CACHE_ENTRIES {
            self.entries.push((s.into(), val));
            self.entries.len() - 1
        } else {
            let slot = self.next_evict;
            self.next_evict = (slot + 1) % MAX_STR_CACHE_ENTRIES;
            self.entries[slot] = (s.into(), val);
            slot
        };
        f(&self.entries[idx].1)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn total_key_bytes(&self) -> usize {
        self.entries.iter().map(|(k, _)| k.len()).sum()
    }

    #[cfg(test)]
    pub(crate) fn contains(&self, s: &str) -> bool {
        self.entries.iter().any(|(k, _)| k.as_ref() == s)
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
thread_local! {
    static ATOMS: [OnceCell<JsValue>; Atom::COUNT] = const { [const { OnceCell::new() }; Atom::COUNT] };
    static STR_CACHE: RefCell<BoundedStrCache<JsValue>> = const { RefCell::new(BoundedStrCache::new()) };
}

/// Borrows the cached JS string for `atom` without cloning or dropping a `JsValue` handle.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[inline]
pub(crate) fn with_atom<R>(atom: Atom, f: impl FnOnce(&JsValue) -> R) -> R {
    ATOMS.with(|table| {
        let val = table[atom as usize].get_or_init(|| JsValue::from_str(atom.as_str()));
        f(val)
    })
}

/// Borrows a cached JS string for `s` when `s.len() <= MAX_STR_CACHE_BYTES`, or passes a transient
/// decoded `JsValue` for longer strings without evicting resident cache entries.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[inline]
pub(crate) fn with_cached_str<R>(s: &str, f: impl FnOnce(&JsValue) -> R) -> R {
    if s.len() > MAX_STR_CACHE_BYTES {
        let transient = JsValue::from_str(s);
        return f(&transient);
    }
    STR_CACHE.with(|cache| cache.borrow_mut().with_or_insert(s, JsValue::from_str, f))
}

/// Decodes `s` into a transient JS string without caching (used exclusively for WGSL `Atom::Code`).
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[inline]
pub(crate) fn with_fresh_str<R>(s: &str, f: impl FnOnce(&JsValue) -> R) -> R {
    let val = JsValue::from_str(s);
    f(&val)
}
