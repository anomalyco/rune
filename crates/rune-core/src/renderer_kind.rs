//! Active rendering backend identifier (`RendererKind`), selected per overlay via
//! `OverlaySpec::renderer` and queried inside views via `Cx::renderer_kind`, and window-scoped
//! settled rendering tier (`RenderTier`), queried via `Cx::render_tier`.

#![forbid(unsafe_code)]

use crate::adapter_info::Backend;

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

/// Controls when multi-pass blur effects (`El::blur`, `El::live_blur`, `El::backdrop_blur`,
/// `Transition::blur`, `Transition::blur_replace`, and `ScrollFade::blur`) are emitted by the
/// runtime.
///
/// Defaults to [`BlurPolicy::Always`] so existing GPU, software-GPU, WebGL2, headless, and CPU
/// backdrop-blur output stays unchanged unless an app opts into [`BlurPolicy::Auto`] or
/// [`BlurPolicy::Disabled`]. Configure per app via `App::blur_policy` or override per window via
/// `WindowOptions::blur_policy`, and query the resolved state inside views with
/// `Cx::blur_allowed`.
///
/// ```
/// use rune_core::{Backend, BlurPolicy, RenderTier, RendererKind};
///
/// assert_eq!(BlurPolicy::default(), BlurPolicy::Always);
/// assert!(BlurPolicy::Always.allows(RendererKind::Cpu, Some(RenderTier::SoftwareCpu), None, false));
/// assert!(!BlurPolicy::Disabled.allows(RendererKind::Gpu, Some(RenderTier::HardwareGpu), Some(Backend::Metal), false));
/// assert!(BlurPolicy::Auto.allows(RendererKind::Gpu, Some(RenderTier::HardwareGpu), Some(Backend::Metal), false));
/// assert!(!BlurPolicy::Auto.allows(RendererKind::Cpu, None, None, false));
/// assert!(!BlurPolicy::Auto.allows(RendererKind::Gpu, Some(RenderTier::SoftwareGpu), Some(Backend::Vulkan), false));
/// assert!(!BlurPolicy::Auto.allows(RendererKind::Gpu, Some(RenderTier::HardwareGpu), Some(Backend::Gl), false));
/// assert!(!BlurPolicy::Auto.allows(RendererKind::Gpu, Some(RenderTier::HardwareGpu), Some(Backend::Dx12), true));
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BlurPolicy {
    /// Allow blur passes regardless of the active renderer backend or tier (the default).
    ///
    /// OS Reduce Transparency (`Cx::system_reduced_transparency`) continues to suppress
    /// `El::backdrop_blur` and `ScrollFade::blur` independently.
    #[default]
    Always,
    /// Automatically disable blur passes on CPU rendering (`RendererKind::Cpu`), software
    /// rendering tiers (`RenderTier::SoftwareCpu` / `RenderTier::SoftwareGpu`), WebGL2/GL
    /// (`Backend::Gl`), and when OS Reduce Transparency is active.
    ///
    /// Native hardware GPU backends (DX12, Metal, Vulkan) and WebGPU remain enabled.
    Auto,
    /// Unconditionally disable blur passes.
    Disabled,
}

impl BlurPolicy {
    /// Resolves whether blur passes are allowed for the given active backend, settled tier,
    /// GPU adapter backend, and OS Reduce Transparency flag.
    #[inline]
    #[must_use]
    pub const fn allows(
        self,
        renderer_kind: RendererKind,
        render_tier: Option<RenderTier>,
        backend: Option<Backend>,
        reduced_transparency: bool,
    ) -> bool {
        match self {
            Self::Always => true,
            Self::Disabled => false,
            Self::Auto => {
                let hardware_tier = match render_tier {
                    Some(tier) => !tier.is_software(),
                    None => true,
                };
                !reduced_transparency
                    && !renderer_kind.is_cpu()
                    && hardware_tier
                    && !matches!(backend, Some(Backend::Gl))
            }
        }
    }
}

/// Controls how `El::backdrop_blur` groups sibling blurred elements in the same render pass into a
/// shared backdrop snapshot and blur-pyramid batch.
///
/// Each separate batch ends and reloads the main render pass, which is expensive on tile-based
/// deferred rendering (TBDR) GPUs. Defaults to [`BackdropBlurBatching::Exact`] so rendering stays
/// pixel-exact unless an app opts into [`BackdropBlurBatching::Auto`] or
/// [`BackdropBlurBatching::ElementBounds`]. Configure per app via `App::backdrop_blur_batching` or
/// override per window via `WindowOptions::backdrop_blur_batching`.
///
/// ```
/// use rune_core::BackdropBlurBatching;
///
/// assert_eq!(BackdropBlurBatching::default(), BackdropBlurBatching::Exact);
/// assert!(!BackdropBlurBatching::Exact.uses_element_bounds(true));
/// assert!(!BackdropBlurBatching::Auto.uses_element_bounds(false));
/// assert!(BackdropBlurBatching::Auto.uses_element_bounds(true));
/// assert!(BackdropBlurBatching::ElementBounds.uses_element_bounds(false));
/// ```
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BackdropBlurBatching {
    /// Share a backdrop snapshot only when no intervening draw touches the later element's full
    /// padded sample region (`rect` plus `3σ + 2` blur reach). Preserves exact painter order,
    /// including faint halo glow from adjacent siblings (the default).
    #[default]
    Exact,
    /// Use [`Self::ElementBounds`] on mobile tile-based GPUs (Android and iOS hardware GPUs, plus
    /// Vulkan/GLES adapters identified as mobile GPUs) and [`Self::Exact`] everywhere else,
    /// including desktop Apple Silicon, discrete GPUs, and software rasterizers.
    Auto,
    /// Share a backdrop snapshot whenever no intervening draw touches the later element's own
    /// clipped bounds (plus a conservative anti-aliasing guard), ignoring draws that fall only
    /// inside its surrounding `3σ + 2` blur-reach halo.
    ///
    /// Side-by-side glass controls collapse into one pass split, while directly overlapping glass,
    /// draws underneath a glass element, custom effects, native surfaces, and non-finite bounds
    /// still split into separate batches. Neighbouring draws inside the halo are omitted from the
    /// blurred sample.
    ElementBounds,
}

impl BackdropBlurBatching {
    /// Returns `true` when batch independence should test only the blurring element's own clipped
    /// bounds instead of its full `3σ + 2` blur-reach region.
    #[inline]
    #[must_use]
    pub const fn uses_element_bounds(self, is_mobile_tbdr: bool) -> bool {
        match self {
            Self::Exact => false,
            Self::Auto => is_mobile_tbdr,
            Self::ElementBounds => true,
        }
    }
}
