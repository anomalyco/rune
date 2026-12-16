//! GPU fallback reasons reported by CPU-first scene checks and painting.

#![forbid(unsafe_code)]

/// Why a frame needs the GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NeedsGpu {
    /// The frame blends in linear light (`App::srgb_blend(false)`).
    LinearBlend,
    /// It shows a native surface.
    NativeSurface,
    /// Its text uses Slug's coverage.
    SlugText,
    /// A layer blurred as a whole (`El::blur`).
    LayerBlur,
    /// A layer shaded with a custom WGSL fragment shader (`El::shader`).
    ElementShader,
    /// A layer masked by a linear alpha gradient (`El::mask_linear`).
    LayerMask,
    /// A layer blurred along its shutter motion vector (`El::motion_blur` / `El::live_motion_blur`).
    LayerMotionBlur,
    /// Progressive blur coupled to a scroll viewport's edge fade (`ScrollFade::blur`).
    ScrollFadeBlur,
    /// Alpha-cast drop shadow beneath an element (`El::drop_shadow`).
    LayerDropShadow,
    /// A layer turned as a whole (`Instance::turned`) by anything but a multiple of 90°, or a
    /// turned layer that is cached or plus-lighter.
    TurnedLayer,
    /// A backdrop blur inside a layer (it blurs that layer's target).
    BackdropBlur,
    /// An effect slot a compositor draws into.
    Effect,
    /// A glyph drawn from its outline with Slug's coverage, with no outline store at hand, or a
    /// bitmap glyph whose CPU atlas page is absent or empty.
    OutlineGlyph,
    /// An instance kind this painter doesn't know.
    UnknownKind,
    /// The target isn't the scene's size, or its buffer is too small.
    Target,
}

impl NeedsGpu {
    /// Static variant name recorded in `rune::marks::notes()` under `"cpu_first.needs_gpu"` and in
    /// `RUNE_GPU_LOG` / `RUNE_PERF_WARN` diagnostic lines.
    pub const fn name(self) -> &'static str {
        match self {
            Self::LinearBlend => "LinearBlend",
            Self::NativeSurface => "NativeSurface",
            Self::SlugText => "SlugText",
            Self::LayerBlur => "LayerBlur",
            Self::ElementShader => "ElementShader",
            Self::LayerMask => "LayerMask",
            Self::LayerMotionBlur => "LayerMotionBlur",
            Self::ScrollFadeBlur => "ScrollFadeBlur",
            Self::LayerDropShadow => "LayerDropShadow",
            Self::TurnedLayer => "TurnedLayer",
            Self::BackdropBlur => "BackdropBlur",
            Self::Effect => "Effect",
            Self::OutlineGlyph => "OutlineGlyph",
            Self::UnknownKind => "UnknownKind",
            Self::Target => "Target",
        }
    }

    /// Whether a live CPU fallback frame can paint without this GPU-only feature while a
    /// mid-session GPU handover builds off the UI thread.
    ///
    /// Degradable reasons paint without their GPU-only modifier (`LayerBlur` unblurred,
    /// `ElementShader` unshaded, `TurnedLayer` unrotated, nested `BackdropBlur` unblurred,
    /// `Effect` via its optional `El::effect_fallback` / `El::effect_fallback_border` or blank,
    /// `NativeSurface` blank, `LinearBlend` in sRGB). Non-degradable reasons (`SlugText`,
    /// `OutlineGlyph`, `UnknownKind`, `Target`) keep the previous frame until the GPU takes over.
    ///
    /// ```
    /// use rune_paint::needs_gpu::NeedsGpu;
    ///
    /// assert!(NeedsGpu::LayerBlur.is_degradable());
    /// assert!(NeedsGpu::ElementShader.is_degradable());
    /// assert!(NeedsGpu::TurnedLayer.is_degradable());
    /// assert!(!NeedsGpu::SlugText.is_degradable());
    /// ```
    #[doc(hidden)]
    pub const fn is_degradable(self) -> bool {
        matches!(
            self,
            Self::LinearBlend
                | Self::NativeSurface
                | Self::LayerBlur
                | Self::ElementShader
                | Self::LayerMask
                | Self::LayerMotionBlur
                | Self::ScrollFadeBlur
                | Self::LayerDropShadow
                | Self::TurnedLayer
                | Self::BackdropBlur
                | Self::Effect
        )
    }

    /// Whether this `NeedsGpu` reason is a purely cosmetic visual modifier whose degraded
    /// `CpuPainter` rendering preserves the underlying content cleanly (`LayerBlur` unblurred,
    /// `TurnedLayer` unrotated, `ScrollFadeBlur` and `LayerMotionBlur` unblurred, nested
    /// `BackdropBlur` unblurred).
    ///
    /// Hard content features (`NativeSurface`, semantic `LayerMask`, custom `ElementShader`,
    /// compositor `Effect`, `LinearBlend`) and non-degradable blockers (`SlugText`,
    /// `OutlineGlyph`, `UnknownKind`, `Target`) return `false` so software-only windows still
    /// escalate rather than silently drawing blank or semantically wrong content.
    #[doc(hidden)]
    pub const fn is_cosmetic_modifier(self) -> bool {
        matches!(
            self,
            Self::LayerBlur
                | Self::LayerMotionBlur
                | Self::ScrollFadeBlur
                | Self::LayerDropShadow
                | Self::TurnedLayer
                | Self::BackdropBlur
        )
    }
}
