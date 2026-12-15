//! Standalone `wgpu-types`-compatible data types owned by `rune-gpu`.
//!
//! Compiled under `cfg(any(test, direct_metal, apple_stub))` so direct-Metal builds can drop
//! `wgpu` / `wgpu-types` completely while `api_parity_tests` verifies bit-for-bit parity
//! against `wgpu` 30.0.1 on every platform.

#![cfg_attr(any(wgpu_backend, direct_dx12, direct_vulkan), allow(dead_code, unused_imports))]

mod accel;
mod caps;
mod counters;
mod descriptors;
mod features;
mod flags;
mod format;
mod limits;
pub(crate) mod macros;
mod options;
mod pipeline;
mod surface;
mod texture;

use core::fmt;
use core::time::Duration;

pub use accel::*;
pub use caps::*;
pub use counters::*;
pub use descriptors::*;
pub use features::*;
pub use flags::*;
pub use format::*;
pub use limits::*;
pub use options::*;
pub use pipeline::*;
pub use surface::*;
pub use texture::*;

static NEXT_DEVICE_KEY: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

/// Process-unique monotonic non-zero device identity shared across all direct backends.
///
/// Replaces `as_hal` pointer-address casts so renderer caches distinguish two logical devices even
/// when created from separate instances on the same physical GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DeviceKey(pub core::num::NonZeroU64);

impl DeviceKey {
    /// Allocates the next process-unique non-zero [`DeviceKey`].
    #[inline]
    #[must_use]
    pub fn next() -> Self {
        let id = NEXT_DEVICE_KEY.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        Self(core::num::NonZeroU64::new(id.max(1)).expect("non-zero DeviceKey"))
    }

    /// Returns the raw non-zero numeric identifier.
    #[inline]
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.0.get()
    }
}

/// Byte offset into a GPU buffer.
pub type BufferAddress = u64;
/// Non-zero byte count of a GPU buffer or binding slice.
pub type BufferSize = core::num::NonZeroU64;
/// Vertex shader attribute location index.
pub type ShaderLocation = u32;
/// Dynamic uniform/storage buffer offset in bytes.
pub type DynamicOffset = u32;
/// Object debugging label.
pub type Label<'a> = Option<&'a str>;

pub const COPY_BYTES_PER_ROW_ALIGNMENT: u32 = 256;
pub const QUERY_RESOLVE_BUFFER_ALIGNMENT: BufferAddress = 256;
pub const COPY_BUFFER_ALIGNMENT: BufferAddress = 4;
pub const MAP_ALIGNMENT: BufferAddress = 8;
pub const VERTEX_ALIGNMENT: BufferAddress = 4;
pub const IMMEDIATE_DATA_ALIGNMENT: u32 = 4;
pub const STORAGE_BINDING_SIZE_ALIGNMENT: u32 = 4;
pub const QUERY_SET_MAX_QUERIES: u32 = 4096;
pub const QUERY_SIZE: u32 = 8;
pub const MINIMUM_SUBGROUP_MIN_SIZE: u32 = 4;
pub const MAXIMUM_SUBGROUP_MAX_SIZE: u32 = 128;

/// Marker trait matching `wgpu_types::WasmNotSend`.
#[cfg(not(target_arch = "wasm32"))]
pub trait WasmNotSend: Send {}
#[cfg(not(target_arch = "wasm32"))]
impl<T: Send> WasmNotSend for T {}
#[cfg(target_arch = "wasm32")]
pub trait WasmNotSend {}
#[cfg(target_arch = "wasm32")]
impl<T> WasmNotSend for T {}

/// Marker trait matching `wgpu_types::WasmNotSync`.
#[cfg(not(target_arch = "wasm32"))]
pub trait WasmNotSync: Sync {}
#[cfg(not(target_arch = "wasm32"))]
impl<T: Sync> WasmNotSync for T {}
#[cfg(target_arch = "wasm32")]
pub trait WasmNotSync {}
#[cfg(target_arch = "wasm32")]
impl<T> WasmNotSync for T {}

/// Marker trait matching `wgpu_types::WasmNotSendSync`.
pub trait WasmNotSendSync: WasmNotSend + WasmNotSync {}
impl<T: WasmNotSend + WasmNotSync> WasmNotSendSync for T {}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Color {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}

impl Color {
    pub const TRANSPARENT: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };
    pub const BLACK: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    pub const WHITE: Self = Self {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };
    pub const RED: Self = Self {
        r: 1.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    pub const GREEN: Self = Self {
        r: 0.0,
        g: 1.0,
        b: 0.0,
        a: 1.0,
    };
    pub const BLUE: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 1.0,
        a: 1.0,
    };
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Origin2d {
    pub x: u32,
    pub y: u32,
}

impl Origin2d {
    pub const ZERO: Self = Self { x: 0, y: 0 };

    #[must_use]
    pub fn to_3d(self, z: u32) -> Origin3d {
        Origin3d {
            x: self.x,
            y: self.y,
            z,
        }
    }
}

impl fmt::Debug for Origin2d {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (self.x, self.y).fmt(f)
    }
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Origin3d {
    pub x: u32,
    pub y: u32,
    pub z: u32,
}

impl Origin3d {
    pub const ZERO: Self = Self { x: 0, y: 0, z: 0 };

    #[must_use]
    pub fn to_2d(self) -> Origin2d {
        Origin2d {
            x: self.x,
            y: self.y,
        }
    }
}

impl Default for Origin3d {
    fn default() -> Self {
        Self::ZERO
    }
}

impl fmt::Debug for Origin3d {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (self.x, self.y, self.z).fmt(f)
    }
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Extent3d {
    pub width: u32,
    pub height: u32,
    pub depth_or_array_layers: u32,
}

impl Default for Extent3d {
    fn default() -> Self {
        Self {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        }
    }
}

impl fmt::Debug for Extent3d {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (self.width, self.height, self.depth_or_array_layers).fmt(f)
    }
}

impl Extent3d {
    #[must_use]
    pub fn physical_size(&self, format: TextureFormat) -> Self {
        let (bw, bh) = format.block_dimensions();
        Self {
            width: self.width.div_ceil(bw) * bw,
            height: self.height.div_ceil(bh) * bh,
            depth_or_array_layers: self.depth_or_array_layers,
        }
    }

    #[must_use]
    pub fn max_mips(&self, dim: TextureDimension) -> u32 {
        match dim {
            TextureDimension::D1 => 1,
            TextureDimension::D2 => 32 - self.width.max(self.height).leading_zeros(),
            TextureDimension::D3 => {
                32 - self
                    .width
                    .max(self.height.max(self.depth_or_array_layers))
                    .leading_zeros()
            }
        }
    }

    #[must_use]
    pub fn mip_level_size(&self, level: u32, dim: TextureDimension) -> Self {
        Self {
            width: u32::max(1, self.width >> level),
            height: match dim {
                TextureDimension::D1 => 1,
                _ => u32::max(1, self.height >> level),
            },
            depth_or_array_layers: match dim {
                TextureDimension::D1 => 1,
                TextureDimension::D2 => self.depth_or_array_layers,
                TextureDimension::D3 => u32::max(1, self.depth_or_array_layers >> level),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubmissionIndex {
    pub(crate) index: u64,
}

impl SubmissionIndex {
    #[must_use]
    pub const fn new(index: u64) -> Self {
        Self { index }
    }
}

#[derive(Clone, Debug)]
pub enum PollType<T = SubmissionIndex> {
    Wait {
        submission_index: Option<T>,
        timeout: Option<Duration>,
    },
    Poll,
}

impl<T> PollType<T> {
    #[must_use]
    pub const fn wait_indefinitely() -> Self {
        Self::Wait {
            submission_index: None,
            timeout: None,
        }
    }

    #[must_use]
    pub fn is_wait(&self) -> bool {
        matches!(self, Self::Wait { .. })
    }

    #[must_use]
    pub fn map_index<U, F: FnOnce(T) -> U>(self, func: F) -> PollType<U> {
        match self {
            Self::Wait {
                submission_index,
                timeout,
            } => PollType::Wait {
                submission_index: submission_index.map(func),
                timeout,
            },
            Self::Poll => PollType::Poll,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum PollStatus {
    QueueEmpty,
    WaitSucceeded,
    Poll,
}

impl PollStatus {
    #[must_use]
    pub fn is_queue_empty(&self) -> bool {
        matches!(self, Self::QueueEmpty)
    }

    #[must_use]
    pub fn wait_finished(&self) -> bool {
        matches!(self, Self::WaitSucceeded | Self::QueueEmpty)
    }
}

#[derive(Debug)]
pub enum PollError {
    Timeout,
    WrongSubmissionIndex(u64, u64),
}

impl fmt::Display for PollError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => {
                f.write_str("The requested Wait timed out before the submission was completed.")
            }
            Self::WrongSubmissionIndex(requested, successful) => write!(
                f,
                "Tried to wait using a submission index ({requested}) that has not been returned by a successful submission (last successful submission: {successful}"
            ),
        }
    }
}

impl core::error::Error for PollError {}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PresentationTimestamp(pub u128);

impl PresentationTimestamp {
    pub const INVALID_TIMESTAMP: Self = Self(u128::MAX);

    #[must_use]
    pub fn is_invalid(self) -> bool {
        self == Self::INVALID_TIMESTAMP
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DownlevelLimits {}

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ShaderModel {
    Sm2,
    Sm4,
    Sm5,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DownlevelCapabilities {
    pub flags: DownlevelFlags,
    pub limits: DownlevelLimits,
    pub shader_model: ShaderModel,
}

impl Default for DownlevelCapabilities {
    fn default() -> Self {
        Self {
            flags: DownlevelFlags::all(),
            limits: DownlevelLimits::default(),
            shader_model: ShaderModel::Sm5,
        }
    }
}

impl DownlevelCapabilities {
    #[must_use]
    pub fn is_webgpu_compliant(&self) -> bool {
        self.flags.contains(DownlevelFlags::compliant())
            && self.limits == DownlevelLimits::default()
            && self.shader_model >= ShaderModel::Sm5
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Backend {
    Noop = 0,
    Vulkan = 1,
    Metal = 2,
    Dx12 = 3,
    Gl = 4,
    BrowserWebGpu = 5,
}

impl Backend {
    pub const ALL: [Backend; 6] = [
        Self::Noop,
        Self::Vulkan,
        Self::Metal,
        Self::Dx12,
        Self::Gl,
        Self::BrowserWebGpu,
    ];

    #[must_use]
    pub const fn to_str(self) -> &'static str {
        match self {
            Self::Noop => "noop",
            Self::Vulkan => "vulkan",
            Self::Metal => "metal",
            Self::Dx12 => "dx12",
            Self::Gl => "gl",
            Self::BrowserWebGpu => "webgpu",
        }
    }
}

impl fmt::Display for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.to_str())
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub enum FeatureLevel {
    #[default]
    Core,
    Compatibility,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub enum PowerPreference {
    #[default]
    None = 0,
    LowPower = 1,
    HighPerformance = 2,
}

impl PowerPreference {
    pub fn from_env() -> Option<Self> {
        let env = rune_core::env::var("WGPU_POWER_PREF")?;
        match env.to_ascii_lowercase().as_str() {
            "low" => Some(Self::LowPower),
            "high" => Some(Self::HighPerformance),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum DeviceType {
    Other,
    IntegratedGpu,
    DiscreteGpu,
    VirtualGpu,
    Cpu,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct AdapterLimitBucketInfo {
    pub name: std::borrow::Cow<'static, str>,
    pub raw_limits: Limits,
    pub raw_features: Features,
    pub raw_subgroup_min_size: u32,
    pub raw_subgroup_max_size: u32,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct AdapterInfo {
    pub name: String,
    pub vendor: u32,
    pub device: u32,
    pub device_type: DeviceType,
    pub device_pci_bus_id: String,
    pub driver: String,
    pub driver_info: String,
    pub backend: Backend,
    pub subgroup_min_size: u32,
    pub subgroup_max_size: u32,
    pub transient_saves_memory: Option<bool>,
    pub limit_bucket: Option<AdapterLimitBucketInfo>,
}

impl AdapterInfo {
    pub const fn new(device_type: DeviceType, backend: Backend) -> Self {
        Self {
            name: String::new(),
            vendor: 0,
            device: 0,
            device_type,
            device_pci_bus_id: String::new(),
            driver: String::new(),
            driver_info: String::new(),
            backend,
            subgroup_min_size: MINIMUM_SUBGROUP_MIN_SIZE,
            subgroup_max_size: MAXIMUM_SUBGROUP_MAX_SIZE,
            transient_saves_memory: None,
            limit_bucket: None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub enum MemoryHints {
    #[default]
    Performance,
    MemoryUsage,
    Manual {
        suballocated_device_memory_block_size: core::ops::Range<u64>,
    },
}

#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub enum Trace {
    #[default]
    Off,
}

#[derive(Debug, Default, Copy, Clone)]
pub struct ExperimentalFeatures {
    enabled: bool,
}

impl ExperimentalFeatures {
    pub const fn disabled() -> Self {
        Self { enabled: false }
    }

    /// # Safety
    ///
    /// Experimental features may expose unstable validation rules or driver-specific behavior.
    #[allow(unsafe_code)]
    pub const unsafe fn enabled() -> Self {
        Self { enabled: true }
    }

    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }
}

#[derive(Copy, Clone, Debug)]
pub struct ShaderRuntimeChecks {
    pub bounds_checks: bool,
    pub force_loop_bounding: bool,
    pub ray_query_initialization_tracking: bool,
    pub task_shader_dispatch_tracking: bool,
    pub mesh_shader_primitive_indices_clamp: bool,
    pub int_div_checks: bool,
}

impl ShaderRuntimeChecks {
    const fn all_inner(all_checks: bool) -> Self {
        Self {
            bounds_checks: all_checks,
            force_loop_bounding: all_checks,
            ray_query_initialization_tracking: all_checks,
            task_shader_dispatch_tracking: all_checks,
            mesh_shader_primitive_indices_clamp: all_checks,
            int_div_checks: all_checks,
        }
    }

    #[must_use]
    pub const fn checked() -> Self {
        Self::all_inner(true)
    }

    #[must_use]
    pub const fn unchecked() -> Self {
        Self::all_inner(false)
    }

    /// # Safety
    ///
    /// Disabling runtime checks requires callers to guarantee shaders cannot perform UB.
    #[allow(unsafe_code)]
    #[must_use]
    pub const unsafe fn all(all_checks: bool) -> Self {
        Self::all_inner(all_checks)
    }
}

impl Default for ShaderRuntimeChecks {
    fn default() -> Self {
        Self::checked()
    }
}

#[derive(Debug, Copy, Clone, Hash, PartialEq, Eq)]
pub struct LoadOpDontCare {
    _private: (),
}

impl LoadOpDontCare {
    /// # Safety
    ///
    /// Callers must overwrite every texel before reading it in the pass.
    #[allow(unsafe_code)]
    pub const unsafe fn enabled() -> Self {
        Self { _private: () }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum CooperativeScalarType {
    F32,
    F16,
    I32,
    U32,
}

#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq)]
pub struct CooperativeMatrixProperties {
    pub m_size: u32,
    pub n_size: u32,
    pub k_size: u32,
    pub ab_type: CooperativeScalarType,
    pub cr_type: CooperativeScalarType,
    pub saturating_accumulation: bool,
}

/// Compatibility submodule matching `wgpu::wgt`.
pub mod wgt {
    pub use super::{
        AABB_GEOMETRY_MIN_STRIDE, BufferTextureCopyInfo, BufferTextureCopyInfoError,
        BufferTransition, CooperativeMatrixProperties, CooperativeScalarType, DispatchIndirectArgs,
        DrawIndexedIndirectArgs, DrawIndirectArgs, INSTANCE_BUFFER_ALIGNMENT, PollType,
        STORAGE_BINDING_SIZE_ALIGNMENT, TRANSFORM_BUFFER_ALIGNMENT, TextureTransition,
    };
}

/// Write-only slice view matching `wgpu::WriteOnly` for mapped staging writes.
pub struct WriteOnly<'a, T: ?Sized>(&'a mut T);

impl<'a, T: ?Sized> WriteOnly<'a, T> {
    #[inline]
    pub fn new(inner: &'a mut T) -> Self {
        Self(inner)
    }
}

impl<'a, T> WriteOnly<'a, [T]> {
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[inline]
    pub fn slice<I: core::slice::SliceIndex<[T], Output = [T]>>(
        &mut self,
        bounds: I,
    ) -> WriteOnly<'_, [T]> {
        WriteOnly(&mut self.0[bounds])
    }

    #[inline]
    pub fn copy_from_slice(&mut self, src: &[T])
    where
        T: Copy,
    {
        self.0.copy_from_slice(src);
    }

    #[inline]
    pub fn fill(&mut self, value: T)
    where
        T: Clone,
    {
        self.0.fill(value);
    }

    #[inline]
    pub fn into_chunks<const N: usize>(
        self,
    ) -> (WriteOnly<'a, [[T; N]]>, WriteOnly<'a, [T]>) {
        let (chunks, rem) = self.0.as_chunks_mut::<N>();
        (WriteOnly(chunks), WriteOnly(rem))
    }
}
