//! Compile-time WebGPU IDL string atoms and bounded short-string `JsValue` cache.
//!
//! Eliminates repeated `TextDecoder` UTF-8 -> UTF-16 string decoding across the WASM-JS boundary
//! for constant WebGPU dictionary keys, limit keys, core enum values, and short recurring strings
//! (texture formats, entry points, debug labels) while capping cached strings at `<= 8 KiB`
//! (`128` entries x `64` bytes). Large strings (`> 64` bytes) and WGSL shader sources (`Atom::Code`)
//! bypass the cache without evicting resident entries.

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use core::cell::{OnceCell, RefCell};
use core::hash::BuildHasher;
use std::collections::hash_map::RandomState;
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
    UserAgent => "userAgent",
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

/// Power-of-two bucket count (`2 * MAX_STR_CACHE_ENTRIES`, load `<= 0.50`, no tombstones).
const STR_CACHE_BUCKETS: usize = MAX_STR_CACHE_ENTRIES * 2;
const STR_CACHE_BUCKET_MASK: usize = STR_CACHE_BUCKETS - 1;
const STR_CACHE_EMPTY: u8 = u8::MAX;
const STR_CACHE_SLAB_BYTES: usize = MAX_STR_CACHE_ENTRIES * MAX_STR_CACHE_BYTES;
const _: () = assert!(
    STR_CACHE_BUCKETS.is_power_of_two() && STR_CACHE_BUCKETS > MAX_STR_CACHE_ENTRIES
        && MAX_STR_CACHE_ENTRIES < STR_CACHE_EMPTY as usize && MAX_STR_CACHE_BYTES <= u8::MAX as usize
);

struct CacheStorage<V> {
    buckets: [u8; STR_CACHE_BUCKETS],
    key_slab: Box<[u8]>,
    key_lens: [u8; MAX_STR_CACHE_ENTRIES],
    key_hashes: [u64; MAX_STR_CACHE_ENTRIES],
    values: Vec<V>,
    next_evict: usize,
    hasher: RandomState,
}

impl<V> CacheStorage<V> {
    #[cold]
    #[inline(never)]
    fn new() -> Box<Self> {
        Box::new(Self {
            buckets: [STR_CACHE_EMPTY; STR_CACHE_BUCKETS],
            key_slab: vec![0u8; STR_CACHE_SLAB_BYTES].into_boxed_slice(),
            key_lens: [0; MAX_STR_CACHE_ENTRIES],
            key_hashes: [0; MAX_STR_CACHE_ENTRIES],
            values: Vec::with_capacity(MAX_STR_CACHE_ENTRIES),
            next_evict: 0,
            hasher: RandomState::new(),
        })
    }

    #[inline]
    fn hash_bytes(&self, bytes: &[u8]) -> u64 {
        BuildHasher::hash_one(&self.hasher, bytes)
    }

    #[inline]
    fn find_slot(&self, bytes: &[u8], hash: u64) -> Option<usize> {
        let mut idx = (hash as usize) & STR_CACHE_BUCKET_MASK;
        for _ in 0..STR_CACHE_BUCKETS {
            let entry = self.buckets[idx];
            if entry == STR_CACHE_EMPTY {
                return None;
            }
            let slot = usize::from(entry);
            let start = slot * MAX_STR_CACHE_BYTES;
            let end = start + usize::from(self.key_lens[slot]);
            if self.key_hashes[slot] == hash && &self.key_slab[start..end] == bytes {
                return Some(slot);
            }
            idx = (idx + 1) & STR_CACHE_BUCKET_MASK;
        }
        None
    }

    fn insert_bucket(&mut self, slot: usize, hash: u64) {
        let mut idx = (hash as usize) & STR_CACHE_BUCKET_MASK;
        for _ in 0..STR_CACHE_BUCKETS {
            if self.buckets[idx] == STR_CACHE_EMPTY {
                self.buckets[idx] = slot as u8;
                return;
            }
            idx = (idx + 1) & STR_CACHE_BUCKET_MASK;
        }
        debug_assert!(false, "BoundedStrCache bucket table exceeded half load factor");
    }

    fn remove_bucket(&mut self, slot: usize, old_hash: u64) {
        let target = slot as u8;
        let mut hole = (old_hash as usize) & STR_CACHE_BUCKET_MASK;
        for _ in 0..STR_CACHE_BUCKETS {
            let entry = self.buckets[hole];
            if entry == target || entry == STR_CACHE_EMPTY {
                break;
            }
            hole = (hole + 1) & STR_CACHE_BUCKET_MASK;
        }
        if self.buckets[hole] != target {
            debug_assert!(false, "BoundedStrCache evicted slot missing from bucket table");
            return;
        }
        // Backward-shift deletion keeps probe chains contiguous without tombstones.
        let mut cur = (hole + 1) & STR_CACHE_BUCKET_MASK;
        for _ in 0..STR_CACHE_BUCKETS {
            let entry = self.buckets[cur];
            if entry == STR_CACHE_EMPTY {
                break;
            }
            let ideal = (self.key_hashes[usize::from(entry)] as usize) & STR_CACHE_BUCKET_MASK;
            if (cur.wrapping_sub(ideal) & STR_CACHE_BUCKET_MASK)
                >= (cur.wrapping_sub(hole) & STR_CACHE_BUCKET_MASK)
            {
                self.buckets[hole] = entry;
                hole = cur;
            }
            cur = (cur + 1) & STR_CACHE_BUCKET_MASK;
        }
        self.buckets[hole] = STR_CACHE_EMPTY;
    }

    fn insert_with_hash(&mut self, bytes: &[u8], hash: u64, val: V) -> usize {
        let growing = self.values.len() < MAX_STR_CACHE_ENTRIES;
        let slot = if growing {
            self.values.len()
        } else {
            let slot = self.next_evict;
            self.next_evict = (slot + 1) % MAX_STR_CACHE_ENTRIES;
            let old_hash = self.key_hashes[slot];
            self.remove_bucket(slot, old_hash);
            slot
        };
        let start = slot * MAX_STR_CACHE_BYTES;
        self.key_slab[start..start + bytes.len()].copy_from_slice(bytes);
        self.key_lens[slot] = bytes.len() as u8;
        self.key_hashes[slot] = hash;
        if growing {
            self.values.push(val);
            self.insert_bucket(slot, hash);
        } else {
            self.insert_bucket(slot, hash);
            self.values[slot] = val;
        }
        slot
    }
}

/// Fixed-capacity FIFO cache for short strings (`<= MAX_STR_CACHE_BYTES` bytes, `<= 8 KiB` total).
/// Lazily allocates a flat 8 KiB key slab and a 256-bucket SipHash-1-3 (`RandomState`) table with
/// tombstone-free backward-shift deletion on first eligible insert (`const fn new()` holds `None`).
/// Longer strings bypass the cache without evicting resident entries; generic over `V` for tests.
pub(crate) struct BoundedStrCache<V> {
    storage: Option<Box<CacheStorage<V>>>,
}

impl<V> BoundedStrCache<V> {
    pub(crate) const fn new() -> Self {
        Self { storage: None }
    }

    pub(crate) fn with_or_insert<R>(
        &mut self,
        s: &str,
        make: impl FnOnce(&str) -> V,
        f: impl FnOnce(&V) -> R,
    ) -> R {
        let bytes = s.as_bytes();
        if bytes.len() > MAX_STR_CACHE_BYTES {
            let transient = make(s);
            return f(&transient);
        }
        if let Some(storage) = self.storage.as_mut() {
            let hash = storage.hash_bytes(bytes);
            if let Some(slot) = storage.find_slot(bytes, hash) {
                return f(&storage.values[slot]);
            }
            let val = make(s);
            let slot = storage.insert_with_hash(bytes, hash, val);
            return f(&storage.values[slot]);
        }
        let val = make(s);
        let storage = self.storage.insert(CacheStorage::new());
        let hash = storage.hash_bytes(bytes);
        let slot = storage.insert_with_hash(bytes, hash, val);
        f(&storage.values[slot])
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.storage.as_ref().map_or(0, |storage| storage.values.len())
    }

    #[cfg(test)]
    pub(crate) fn total_key_bytes(&self) -> usize {
        self.storage.as_ref().map_or(0, |s| {
            s.key_lens[..s.values.len()].iter().map(|&len| usize::from(len)).sum()
        })
    }

    #[cfg(test)]
    pub(crate) fn contains(&self, s: &str) -> bool {
        let bytes = s.as_bytes();
        if bytes.len() > MAX_STR_CACHE_BYTES {
            return false;
        }
        self.storage.as_ref().is_some_and(|storage| {
            let hash = storage.hash_bytes(bytes);
            storage.find_slot(bytes, hash).is_some()
        })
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

#[cfg(test)]
#[path = "cache_fast_tests.rs"]
mod fast_tests;
