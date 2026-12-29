use super::super::display::DisplayGeometry;
use crate::clock::{FrameIndex, RationalTime};
use crate::native_surface::{Format, Orient};

/// Backing storage class of a [`super::VideoFrame`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrameStorageKind {
    /// CPU memory (`ByteFrame` plane buffers).
    Cpu,
    /// Platform GPU surface (`IOSurface`, D3D11/D3D12 shared texture, Vulkan dmabuf,
    /// `AHardwareBuffer`, hardware decoder output, or WebGPU external frame).
    Gpu,
}

/// Resident CPU and GPU byte footprint attributed to a [`super::VideoFrame`] or cache pool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FrameMemory {
    /// Resident CPU memory bytes (for example packed plane buffers).
    pub cpu_bytes: u64,
    /// Resident GPU memory bytes (for example imported/decoded video surfaces).
    pub gpu_bytes: u64,
}

impl FrameMemory {
    /// Zero footprint (`0` CPU bytes, `0` GPU bytes).
    pub const ZERO: Self = Self { cpu_bytes: 0, gpu_bytes: 0 };

    /// Creates a CPU-only footprint.
    #[must_use]
    pub const fn cpu(cpu_bytes: u64) -> Self {
        Self { cpu_bytes, gpu_bytes: 0 }
    }

    /// Creates a GPU-only footprint.
    #[must_use]
    pub const fn gpu(gpu_bytes: u64) -> Self {
        Self { cpu_bytes: 0, gpu_bytes }
    }

    /// Creates a combined CPU + GPU footprint.
    #[must_use]
    pub const fn new(cpu_bytes: u64, gpu_bytes: u64) -> Self {
        Self { cpu_bytes, gpu_bytes }
    }

    /// Total resident bytes (`cpu_bytes + gpu_bytes`, saturating).
    #[must_use]
    pub const fn total_bytes(self) -> u64 {
        self.cpu_bytes.saturating_add(self.gpu_bytes)
    }

    /// Returns `true` when both CPU and GPU footprints are zero.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.cpu_bytes == 0 && self.gpu_bytes == 0
    }

    /// Component-wise saturating addition.
    #[must_use]
    pub const fn saturating_add(self, rhs: Self) -> Self {
        Self {
            cpu_bytes: self.cpu_bytes.saturating_add(rhs.cpu_bytes),
            gpu_bytes: self.gpu_bytes.saturating_add(rhs.gpu_bytes),
        }
    }

    /// Component-wise saturating subtraction.
    #[must_use]
    pub const fn saturating_sub(self, rhs: Self) -> Self {
        Self {
            cpu_bytes: self.cpu_bytes.saturating_sub(rhs.cpu_bytes),
            gpu_bytes: self.gpu_bytes.saturating_sub(rhs.gpu_bytes),
        }
    }
}

/// Internal per-frame metadata carried on [`super::Frame`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FrameMeta {
    pub(crate) display: DisplayGeometry,
    pub(crate) stream_id: u64,
    pub(crate) frame_index: Option<FrameIndex>,
    pub(crate) pts: Option<RationalTime>,
    pub(crate) duration: Option<RationalTime>,
    pub(crate) memory: FrameMemory,
    pub(crate) storage: FrameStorageKind,
}

impl FrameMeta {
    pub(crate) const fn for_source(
        coded_size: [u32; 2],
        format: Format,
        orient: Orient,
        storage: FrameStorageKind,
    ) -> Self {
        let bytes = estimate_frame_bytes(format, coded_size);
        let memory = match storage {
            FrameStorageKind::Cpu => FrameMemory::cpu(bytes),
            FrameStorageKind::Gpu => FrameMemory::gpu(bytes),
        };
        Self {
            display: DisplayGeometry::uncropped_unchecked(coded_size, orient),
            stream_id: 0,
            frame_index: None,
            pts: None,
            duration: None,
            memory,
            storage,
        }
    }
}

/// Computes the packed/biplanar resident byte size for `format` at `coded_size` in `u64`
/// (overflow-safe on 32-bit targets).
pub(crate) const fn estimate_frame_bytes(format: Format, [width, height]: [u32; 2]) -> u64 {
    let pixels = (width as u64).saturating_mul(height as u64);
    match format {
        Format::Bgra
        | Format::Rgbx
        | Format::Bgrx
        | Format::AyuvVideo
        | Format::AyuvFull
        | Format::Y410Video
        | Format::Y410Full => pixels.saturating_mul(4),
        Format::Rgba16Float => pixels.saturating_mul(8),
        Format::Nv12Video | Format::Nv12Full => pixels.saturating_add(pixels / 2),
        Format::P010Video | Format::P010Full => pixels.saturating_mul(3),
    }
}
