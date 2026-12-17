//! Active rendering backend identifier (`RendererKind`), selected per overlay via
//! `OverlaySpec::renderer` and queried inside views via `Cx::renderer_kind`, and window-scoped
//! settled rendering tier (`RenderTier`), queried via `Cx::render_tier`.

#![forbid(unsafe_code)]

/// Which rendering backend is actively presenting a window or overlay.
///
/// Select per overlay with `OverlaySpec::renderer`
/// (defaults to [`RendererKind::Gpu`]), and query inside any view with
/// `Cx::renderer_kind` to adapt GPU-only effects such as
/// `El::blur`.
///
/// ```
/// use rune_core::RendererKind;
///
/// assert!(RendererKind::default().is_gpu());
/// assert!(!RendererKind::default().is_cpu());
/// assert!(RendererKind::Cpu.is_cpu());
/// ```
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RendererKind {
    /// Hardware or software GPU presentation through `wgpu` (the default).
    #[default]
    Gpu,
    /// CPU rasterization through Rune's software painter (`CpuPainter`), avoiding GPU surface
    /// allocations on opt-in Windows transparent overlays and during CPU-first window startup.
    Cpu,
}

impl RendererKind {
    /// Returns `true` when the active renderer is [`RendererKind::Gpu`].
    #[inline]
    pub const fn is_gpu(self) -> bool {
        matches!(self, Self::Gpu)
    }

    /// Returns `true` when the active renderer is [`RendererKind::Cpu`].
    #[inline]
    pub const fn is_cpu(self) -> bool {
        matches!(self, Self::Cpu)
    }

    #[inline]
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::Gpu => 0,
            Self::Cpu => 1,
        }
    }
}

/// Settled rendering tier actively backing a window or overlay, queried inside views via
/// `Cx::render_tier` (which returns `Option<RenderTier>`, reporting `None` while probing or during
/// unresolved CPU-first startup).
///
/// Kept separate from [`RendererKind`] (which stays binary `Gpu`/`Cpu` for active backend
/// selection and overlay configuration) and from remote-session transport (an RDP/remote session
/// can still attach a hardware GPU, while a local host can run on WARP or `lavapipe`).
///
/// ```
/// use rune_core::RenderTier;
///
/// assert!(RenderTier::HardwareGpu.is_hardware());
/// assert!(!RenderTier::HardwareGpu.is_software());
/// assert!(RenderTier::SoftwareCpu.is_software());
/// assert!(RenderTier::SoftwareCpu.is_cpu());
/// assert!(RenderTier::SoftwareGpu.is_software());
/// assert!(RenderTier::SoftwareGpu.is_software_gpu());
/// assert_eq!(RenderTier::for_gpu(false), RenderTier::HardwareGpu);
/// assert_eq!(RenderTier::for_gpu(true), RenderTier::SoftwareGpu);
/// ```
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RenderTier {
    /// Hardware-accelerated GPU presentation (integrated, discrete, or paravirtualized GPU).
    HardwareGpu,
    /// Settled CPU rasterization through Rune's software painter (`CpuPainter`), such as
    /// `CpuFirst::Only`, `SoftwareDeferred`, permanent GPU handover failure, or a macOS host
    /// without a Metal device.
    SoftwareCpu,
    /// GPU presentation backed by a software rasterizer adapter (for example Windows DX12 WARP or
    /// Linux Vulkan `lavapipe` / Mesa software rasterizer).
    SoftwareGpu,
}

impl RenderTier {
    /// Returns `true` when the settled tier is [`RenderTier::HardwareGpu`].
    #[inline]
    pub const fn is_hardware(self) -> bool {
        matches!(self, Self::HardwareGpu)
    }

    /// Returns `true` when the settled tier is software-backed
    /// ([`RenderTier::SoftwareCpu`] or [`RenderTier::SoftwareGpu`]).
    #[inline]
    pub const fn is_software(self) -> bool {
        matches!(self, Self::SoftwareCpu | Self::SoftwareGpu)
    }

    /// Returns `true` when the settled tier is [`RenderTier::SoftwareCpu`].
    #[inline]
    pub const fn is_cpu(self) -> bool {
        matches!(self, Self::SoftwareCpu)
    }

    /// Returns `true` when the settled tier is [`RenderTier::SoftwareGpu`].
    #[inline]
    pub const fn is_software_gpu(self) -> bool {
        matches!(self, Self::SoftwareGpu)
    }

    /// Classifies an attached GPU presentation surface from whether its adapter is a software
    /// rasterizer.
    #[inline]
    pub const fn for_gpu(software_adapter: bool) -> Self {
        if software_adapter {
            Self::SoftwareGpu
        } else {
            Self::HardwareGpu
        }
    }

    #[inline]
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::HardwareGpu => 1,
            Self::SoftwareCpu => 2,
            Self::SoftwareGpu => 3,
        }
    }

    #[inline]
    pub const fn encode_opt(tier: Option<Self>) -> u8 {
        match tier {
            None => 0,
            Some(tier) => tier.to_u8(),
        }
    }
}
