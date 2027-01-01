//! Which optional effect pipelines an app asks Rune to compile ahead of their first use.

/// The optional effect GPU pipelines to compile in the background before a window first draws
/// them (`App::prewarm_effects`,
/// `WindowSpec::prewarm_effects`,
/// [`Renderer::set_prewarm_effects`](crate::Renderer::set_prewarm_effects)).
///
/// Empty by default: every effect compiles on the frame that first draws it. Name only the
/// effects the app draws, since each one named costs background compilation at every launch:
///
/// ```
/// use rune_render::PrewarmEffects;
///
/// // A frosted toolbar that fades in: backdrop blur and an isolated layer, nothing else.
/// // Pass this to `App::prewarm_effects` or `WindowSpec::prewarm_effects`.
/// let effects = PrewarmEffects::BACKDROP_BLUR | PrewarmEffects::ISOLATION;
/// assert_ne!(effects, PrewarmEffects::NONE);
/// assert_eq!(PrewarmEffects::from(true), PrewarmEffects::ALL);
/// ```
///
/// Both primary effects ([`Self::ISOLATION`], [`Self::PLUS_LIGHTER`], [`Self::LAYER_BLUR`],
/// [`Self::BACKDROP_BLUR`], and their union [`Self::ALL`]) and secondary layer passes
/// ([`Self::AFFINE`], [`Self::MASK`], [`Self::SCROLL_FADE_BLUR`], union [`Self::SECONDARY`])
/// ship precompiled DX12 bytecode on Windows so warming keeps `d3dcompiler_47.dll` unloaded.
/// Secondary layer passes remain opt-in bits so apps that never draw affine, masked, or
/// scroll-fade-blurred layers pay zero extra background pipeline creation work at launch.
///
/// `true` converts to [`PrewarmEffects::ALL`] and `false` to [`PrewarmEffects::NONE`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PrewarmEffects(u8);

impl PrewarmEffects {
    /// Nothing: each effect compiles on the frame that first draws it.
    pub const NONE: Self = Self(0);
    /// Isolated layers (group opacity and offscreen layer targets).
    pub const ISOLATION: Self = Self(1);
    /// `Blend::PlusLighter` layers (`El::plus_lighter`).
    pub const PLUS_LIGHTER: Self = Self(1 << 1);
    /// Gaussian layer blur (`El::blur`).
    pub const LAYER_BLUR: Self = Self(1 << 2);
    /// Backdrop blur (`El::backdrop_blur`), including non-identity `ColorMatrix` filter composite
    /// pipelines on native.
    pub const BACKDROP_BLUR: Self = Self(1 << 3);
    /// Opt-in affine/perspective layer transform composite pipelines (precompiled DXBC on Windows).
    pub const AFFINE: Self = Self(1 << 4);
    /// Opt-in linear-alpha layer mask composite pipelines (precompiled DXBC on Windows).
    pub const MASK: Self = Self(1 << 5);
    /// Opt-in `ScrollFade::blur` two-pass pipelines (precompiled DXBC on Windows).
    pub const SCROLL_FADE_BLUR: Self = Self(1 << 6);
    /// Opt-in fixed-function Porter-Duff composite pipelines (`DstIn`, `DstOut`, `SrcIn`) used by
    /// `El::clip_path` and Lottie track mattes, mask stacks, and Fill/DropShadow effects.
    pub const BLEND_MODES: Self = Self(1 << 7);
    /// All four primary FXC-free effects (`ISOLATION | PLUS_LIGHTER | LAYER_BLUR | BACKDROP_BLUR`).
    pub const ALL: Self = Self(0b0000_1111);
    /// All three opt-in secondary layer effects (`AFFINE | MASK | SCROLL_FADE_BLUR`).
    pub const SECONDARY: Self = Self(0b0111_0000);

    /// This set and `other`.
    pub const fn with(self, other: Self) -> Self { Self(self.0 | other.0) }

    /// This set less `other`.
    pub const fn without(self, other: Self) -> Self { Self(self.0 & !other.0) }

    /// Whether every effect of `other` is in this set.
    pub const fn contains(self, other: Self) -> bool { self.0 & other.0 == other.0 }

    /// Whether no effect is in this set.
    pub const fn is_empty(self) -> bool { self.0 == 0 }

    /// Whether any planned effect compiles pipelines from the uber `ShaderModule`.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub const fn needs_uber_shader(self) -> bool {
        self.contains(Self::ISOLATION) || self.contains(Self::PLUS_LIGHTER) || self.contains(Self::BLEND_MODES)
    }
}

impl From<bool> for PrewarmEffects {
    fn from(all: bool) -> Self {
        if all {
            super::fx_hooks::register_effect_warm();
            Self::ALL
        } else {
            Self::NONE
        }
    }
}

impl std::ops::BitOr for PrewarmEffects {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        self.with(other)
    }
}

impl std::ops::BitOrAssign for PrewarmEffects {
    fn bitor_assign(&mut self, other: Self) {
        *self = self.with(other);
    }
}
