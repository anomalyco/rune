//! Integer enums and bitflags for `Metal` (excluding pixel and vertex formats).

#![allow(non_upper_case_globals)]

use crate::runtime::{NSInteger, NSUInteger};

use super::types::{MTLResourceHazardTrackingModeShift, MTLResourceStorageModeShift};

define_enum! {
    /// Index buffer element type (`MTLIndexType`).
    pub struct MTLIndexType(NSUInteger) {
        const UInt16 = 0;
        const UInt32 = 1;
    }
}

define_bitflags! {
    /// Blit copy options (`MTLBlitOption`).
    pub struct MTLBlitOption(NSUInteger) {
        const None = 0;
        const DepthFromDepthStencil = 1;
        const StencilFromDepthStencil = 1 << 1;
        const RowLinearPVRTC = 1 << 2;
    }
}

define_enum! {
    /// Execution status of a command buffer (`MTLCommandBufferStatus`).
    pub struct MTLCommandBufferStatus(NSUInteger) {
        const NotEnqueued = 0;
        const Enqueued = 1;
        const Committed = 2;
        const Scheduled = 3;
        const Completed = 4;
        const Error = 5;
    }
}

define_enum! {
    /// Error codes for `MTLCounterSampleBuffer` creation (`MTLCounterSampleBufferError`).
    pub struct MTLCounterSampleBufferError(NSInteger) {
        const OutOfMemory = 0;
        const Invalid = 1;
        const Internal = 2;
    }
}

define_enum! {
    /// Depth, stencil, and sampler comparison function (`MTLCompareFunction`).
    pub struct MTLCompareFunction(NSUInteger) {
        const Never = 0;
        const Less = 1;
        const Equal = 2;
        const LessEqual = 3;
        const Greater = 4;
        const NotEqual = 5;
        const GreaterEqual = 6;
        const Always = 7;
    }
}

define_enum! {
    /// Stencil update operation (`MTLStencilOperation`).
    pub struct MTLStencilOperation(NSUInteger) {
        const Keep = 0;
        const Zero = 1;
        const Replace = 2;
        const IncrementClamp = 3;
        const DecrementClamp = 4;
        const Invert = 5;
        const IncrementWrap = 6;
        const DecrementWrap = 7;
    }
}

define_enum! {
    /// GPU feature family identifier (`MTLGPUFamily`).
    pub struct MTLGPUFamily(NSInteger) {
        const Apple1 = 1001;
        const Apple2 = 1002;
        const Apple3 = 1003;
        const Apple4 = 1004;
        const Apple5 = 1005;
        const Apple6 = 1006;
        const Apple7 = 1007;
        const Apple8 = 1008;
        const Apple9 = 1009;
        const Apple10 = 1010;
        const Mac1 = 2001;
        const Mac2 = 2002;
        const Common1 = 3001;
        const Common2 = 3002;
        const Common3 = 3003;
        const MacCatalyst1 = 4001;
        const MacCatalyst2 = 4002;
        const Metal3 = 5001;
        const Metal4 = 5002;
    }
}

define_bitflags! {
    /// Pipeline state compilation options (`MTLPipelineOption`).
    pub struct MTLPipelineOption(NSUInteger) {
        const None = 0;
        const ArgumentInfo = 1;
        const BindingInfo = 1;
        const BufferTypeInfo = 1 << 1;
        const FailOnBinaryArchiveMiss = 1 << 2;
    }
}

define_enum! {
    /// Supported argument buffer tier (`MTLArgumentBuffersTier`).
    pub struct MTLArgumentBuffersTier(NSUInteger) {
        const Tier1 = 0;
        const Tier2 = 1;
    }
}

define_enum! {
    /// Counter sampling boundary capability (`MTLCounterSamplingPoint`).
    pub struct MTLCounterSamplingPoint(NSUInteger) {
        const AtStageBoundary = 0;
        const AtDrawBoundary = 1;
        const AtDispatchBoundary = 2;
        const AtTileDispatchBoundary = 3;
        const AtBlitBoundary = 4;
    }
}

define_enum! {
    /// Metal Shading Language version (`MTLLanguageVersion`).
    pub struct MTLLanguageVersion(NSUInteger) {
        const Version1_0 = 1 << 16;
        const Version1_1 = (1 << 16) + 1;
        const Version1_2 = (1 << 16) + 2;
        const Version2_0 = 2 << 16;
        const Version2_1 = (2 << 16) + 1;
        const Version2_2 = (2 << 16) + 2;
        const Version2_3 = (2 << 16) + 3;
        const Version2_4 = (2 << 16) + 4;
        const Version3_0 = 3 << 16;
        const Version3_1 = (3 << 16) + 1;
        const Version3_2 = (3 << 16) + 2;
        const Version4_0 = 4 << 16;
    }
}

define_enum! {
    /// Draw call primitive topology (`MTLPrimitiveType`).
    pub struct MTLPrimitiveType(NSUInteger) {
        const Point = 0;
        const Line = 1;
        const LineStrip = 2;
        const Triangle = 3;
        const TriangleStrip = 4;
    }
}

define_enum! {
    /// Visibility query recording mode (`MTLVisibilityResultMode`).
    pub struct MTLVisibilityResultMode(NSUInteger) {
        const Disabled = 0;
        const Boolean = 1;
        const Counting = 2;
    }
}

define_enum! {
    /// Face culling mode (`MTLCullMode`).
    pub struct MTLCullMode(NSUInteger) {
        const None = 0;
        const Front = 1;
        const Back = 2;
    }
}

define_enum! {
    /// Front-facing triangle winding order (`MTLWinding`).
    pub struct MTLWinding(NSUInteger) {
        const Clockwise = 0;
        const CounterClockwise = 1;
    }
}

define_enum! {
    /// Depth clip/clamp mode (`MTLDepthClipMode`).
    pub struct MTLDepthClipMode(NSUInteger) {
        const Clip = 0;
        const Clamp = 1;
    }
}

define_enum! {
    /// Polygon rasterization mode (`MTLTriangleFillMode`).
    pub struct MTLTriangleFillMode(NSUInteger) {
        const Fill = 0;
        const Lines = 1;
    }
}

define_enum! {
    /// Render pass attachment load action (`MTLLoadAction`).
    pub struct MTLLoadAction(NSUInteger) {
        const DontCare = 0;
        const Load = 1;
        const Clear = 2;
    }
}

define_enum! {
    /// Render pass attachment store action (`MTLStoreAction`).
    pub struct MTLStoreAction(NSUInteger) {
        const DontCare = 0;
        const Store = 1;
        const MultisampleResolve = 2;
        const StoreAndMultisampleResolve = 3;
        const Unknown = 4;
        const CustomSampleDepthStore = 5;
    }
}

define_enum! {
    /// Blend equation factor (`MTLBlendFactor`).
    pub struct MTLBlendFactor(NSUInteger) {
        const Zero = 0;
        const One = 1;
        const SourceColor = 2;
        const OneMinusSourceColor = 3;
        const SourceAlpha = 4;
        const OneMinusSourceAlpha = 5;
        const DestinationColor = 6;
        const OneMinusDestinationColor = 7;
        const DestinationAlpha = 8;
        const OneMinusDestinationAlpha = 9;
        const SourceAlphaSaturated = 10;
        const BlendColor = 11;
        const OneMinusBlendColor = 12;
        const BlendAlpha = 13;
        const OneMinusBlendAlpha = 14;
        const Source1Color = 15;
        const OneMinusSource1Color = 16;
        const Source1Alpha = 17;
        const OneMinusSource1Alpha = 18;
        const Unspecialized = 19;
    }
}

define_enum! {
    /// Blend equation operation (`MTLBlendOperation`).
    pub struct MTLBlendOperation(NSUInteger) {
        const Add = 0;
        const Subtract = 1;
        const ReverseSubtract = 2;
        const Min = 3;
        const Max = 4;
        const Unspecialized = 5;
    }
}

define_bitflags! {
    /// Color channel write mask (`MTLColorWriteMask`).
    pub struct MTLColorWriteMask(NSUInteger) {
        const None = 0;
        const Alpha = 1;
        const Blue = 1 << 1;
        const Green = 1 << 2;
        const Red = 1 << 3;
        const All = 0xf;
        const Unspecialized = 0x10;
    }
}

define_enum! {
    /// Input primitive topology class (`MTLPrimitiveTopologyClass`).
    pub struct MTLPrimitiveTopologyClass(NSUInteger) {
        const Unspecified = 0;
        const Point = 1;
        const Line = 2;
        const Triangle = 3;
    }
}

define_enum! {
    /// Resource purgeability state (`MTLPurgeableState`).
    pub struct MTLPurgeableState(NSUInteger) {
        const KeepCurrent = 1;
        const NonVolatile = 2;
        const Volatile = 3;
        const Empty = 4;
    }
}

define_enum! {
    /// Resource CPU cache mode (`MTLCPUCacheMode`).
    pub struct MTLCPUCacheMode(NSUInteger) {
        const DefaultCache = 0;
        const WriteCombined = 1;
    }
}

define_enum! {
    /// Resource storage mode (`MTLStorageMode`).
    pub struct MTLStorageMode(NSUInteger) {
        const Shared = 0;
        const Managed = 1;
        const Private = 2;
        const Memoryless = 3;
    }
}

define_enum! {
    /// Resource hazard tracking mode (`MTLHazardTrackingMode`).
    pub struct MTLHazardTrackingMode(NSUInteger) {
        const Default = 0;
        const Untracked = 1;
        const Tracked = 2;
    }
}

define_bitflags! {
    /// Combined resource allocation options (`MTLResourceOptions`).
    pub struct MTLResourceOptions(NSUInteger) {
        const CPUCacheModeDefaultCache = 0;
        const CPUCacheModeWriteCombined = 1;
        const StorageModeShared = 0;
        const StorageModeManaged = MTLStorageMode::Managed.0 << MTLResourceStorageModeShift;
        const StorageModePrivate = MTLStorageMode::Private.0 << MTLResourceStorageModeShift;
        const StorageModeMemoryless = MTLStorageMode::Memoryless.0 << MTLResourceStorageModeShift;
        const HazardTrackingModeDefault = 0;
        const HazardTrackingModeUntracked =
            MTLHazardTrackingMode::Untracked.0 << MTLResourceHazardTrackingModeShift;
        const HazardTrackingModeTracked =
            MTLHazardTrackingMode::Tracked.0 << MTLResourceHazardTrackingModeShift;
        const OptionCPUCacheModeDefault = 0;
        const OptionCPUCacheModeWriteCombined = 1;
    }
}

define_enum! {
    /// Sampler min/mag filter (`MTLSamplerMinMagFilter`).
    pub struct MTLSamplerMinMagFilter(NSUInteger) {
        const Nearest = 0;
        const Linear = 1;
    }
}

define_enum! {
    /// Sampler mipmap filter (`MTLSamplerMipFilter`).
    pub struct MTLSamplerMipFilter(NSUInteger) {
        const NotMipmapped = 0;
        const Nearest = 1;
        const Linear = 2;
    }
}

define_enum! {
    /// Sampler addressing mode (`MTLSamplerAddressMode`).
    pub struct MTLSamplerAddressMode(NSUInteger) {
        const ClampToEdge = 0;
        const MirrorClampToEdge = 1;
        const Repeat = 2;
        const MirrorRepeat = 3;
        const ClampToZero = 4;
        const ClampToBorderColor = 5;
    }
}

define_enum! {
    /// Sampler border color (`MTLSamplerBorderColor`).
    pub struct MTLSamplerBorderColor(NSUInteger) {
        const TransparentBlack = 0;
        const OpaqueBlack = 1;
        const OpaqueWhite = 2;
    }
}

define_enum! {
    /// Texture dimension and layout (`MTLTextureType`).
    pub struct MTLTextureType(NSUInteger) {
        const Type1D = 0;
        const Type1DArray = 1;
        const Type2D = 2;
        const Type2DArray = 3;
        const Type2DMultisample = 4;
        const TypeCube = 5;
        const TypeCubeArray = 6;
        const Type3D = 7;
        const Type2DMultisampleArray = 8;
        const TypeTextureBuffer = 9;
    }
}

define_bitflags! {
    /// Resource access flags for argument-buffer residency (`MTLResourceUsage`).
    pub struct MTLResourceUsage(NSUInteger) {
        const Read = 1 << 0;
        const Write = 1 << 1;
    }
}

define_bitflags! {
    /// Render pipeline stages for `useResource:usage:stages:` (`MTLRenderStages`).
    pub struct MTLRenderStages(NSUInteger) {
        const Vertex = 1 << 0;
        const Fragment = 1 << 1;
    }
}

define_bitflags! {
    /// Texture usage flags (`MTLTextureUsage`).
    pub struct MTLTextureUsage(NSUInteger) {
        const Unknown = 0;
        const ShaderRead = 0x1;
        const ShaderWrite = 0x2;
        const RenderTarget = 0x4;
        const PixelFormatView = 0x10;
        const ShaderAtomic = 0x20;
    }
}

define_enum! {
    /// Vertex buffer fetch step function (`MTLVertexStepFunction`).
    pub struct MTLVertexStepFunction(NSUInteger) {
        const Constant = 0;
        const PerVertex = 1;
        const PerInstance = 2;
        const PerPatch = 3;
        const PerPatchControlPoint = 4;
    }
}
