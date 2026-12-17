//! Pure eligibility policy, protocol state machine, and seam for Wayland behind-window blur.
//!
//! Compiles on every platform under `cfg(test)` so the eligibility matrix, protocol request
//! ordering, resize/scale deduplication, per-element `El::system_material` shaped blur,
//! runtime capability revocation, and teardown safety are proven off-screen without a live
//! Wayland compositor.

mod surface;

use super::region::{BlurRegion, RegionRect};
use crate::WindowBackdrop;
use crate::app::shell_hooks::MaterialMode;

/// `ext_background_effect_manager_v1::capability::blur` bit (value 1 in
/// `staging/ext-background-effect/ext-background-effect-v1.xml`).
#[doc(hidden)] pub const EXT_CAPABILITY_BLUR: u32 = 1;

/// Which Wayland blur protocol is bound on the active display connection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum CompositorProtocol {
    /// Neither `ext_background_effect_manager_v1` nor `org_kde_kwin_blur_manager` is available.
    #[default]
    None,
    /// `ext_background_effect_manager_v1` (version 1) is bound. `blur_capable` reflects the
    /// latest `capabilities` bitfield event (`(flags & 1) != 0`).
    ExtBackgroundEffect { blur_capable: bool },
    /// Legacy `org_kde_kwin_blur_manager` (version 1) fallback, used only when
    /// `ext_background_effect_manager_v1` is absent from the registry.
    KdeKwinBlur,
}

impl CompositorProtocol {
    /// Whether the compositor can currently apply behind-window blur through this protocol.
    #[inline]
    #[doc(hidden)] pub const fn supports_blur(self) -> bool {
        match self {
            Self::ExtBackgroundEffect { blur_capable } => blur_capable,
            Self::KdeKwinBlur => true,
            Self::None => false,
        }
    }
}

/// Decodes the raw `ext_background_effect_manager_v1::capabilities` bitfield, checking bit 0
/// (`blur = 1`) and ignoring any unknown future capability bits.
#[inline]
#[doc(hidden)] pub const fn ext_capabilities_has_blur(raw_bits: u32) -> bool {
    (raw_bits & EXT_CAPABILITY_BLUR) != 0
}

/// Chooses the display's Wayland blur protocol from advertised registry globals.
///
/// Prefers `ext_background_effect_manager_v1` whenever it is present in the registry — even if
/// its `capabilities` bitfield currently omits `blur` (for example when the user disabled KWin's
/// Blur desktop effect) — and falls back to `org_kde_kwin_blur_manager` only when
/// `ext_background_effect_manager_v1` is absent.
#[inline]
#[doc(hidden)] pub const fn choose_protocol(
    has_ext: bool,
    ext_blur_capable: bool,
    has_kde: bool,
) -> CompositorProtocol {
    if has_ext {
        CompositorProtocol::ExtBackgroundEffect { blur_capable: ext_blur_capable }
    } else if has_kde {
        CompositorProtocol::KdeKwinBlur
    } else {
        CompositorProtocol::None
    }
}

/// All runtime facts deciding whether Wayland compositor blur is supported and eligible on a
/// window or overlay surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct WaylandBackdropInputs {
    /// Requested backdrop from app/window/overlay builders or runtime setters.
    pub requested: WindowBackdrop,
    /// `true` on a Wayland session; `false` on X11 or XWayland.
    pub is_wayland: bool,
    /// Whether the window was created transparent (always `true` for overlays).
    pub transparent: bool,
    /// Active wgpu surface composite alpha mode, or `None` when no GPU surface is configured.
    pub alpha_mode: Option<rune_gpu::CompositeAlphaMode>,
    /// `true` while drawing through the CPU painter (`SurfaceMode::Cpu` / `CpuFirst::Only`).
    pub cpu_painter: bool,
    /// Bound Wayland blur protocol and its latest capability state.
    pub protocol: CompositorProtocol,
}

/// Whether the Wayland compositor and active GPU path support `WindowBackdrop::Blur`, independent
/// of whether the window is currently opaque.
///
/// Powers `Cx::window_backdrop_supported(WindowBackdrop::Blur)` even on opaque windows and while
/// `WindowBackdrop::None` is selected so settings UIs can offer blur before switching transparency.
/// While opaque (`!inputs.transparent`), any configured GPU surface (`alpha_mode.is_some()`)
/// qualifies; once transparent, the live surface must hold a translucent composite alpha mode.
#[inline]
#[doc(hidden)] pub const fn host_supports_blur(inputs: WaylandBackdropInputs) -> bool {
    if !inputs.is_wayland || inputs.cpu_painter {
        return false;
    }
    let alpha_ok = if inputs.transparent {
        matches!(
            inputs.alpha_mode,
            Some(
                rune_gpu::CompositeAlphaMode::PreMultiplied
                    | rune_gpu::CompositeAlphaMode::PostMultiplied
                    | rune_gpu::CompositeAlphaMode::Inherit
            )
        )
    } else {
        inputs.alpha_mode.is_some()
    };
    alpha_ok && inputs.protocol.supports_blur()
}

/// Whether the live transparent surface and Wayland compositor can currently activate
/// `WindowBackdrop::Blur` (or per-element `El::system_material` blur), independent of
/// `inputs.requested`.
#[inline]
#[doc(hidden)] pub const fn surface_supports_blur(inputs: WaylandBackdropInputs) -> bool {
    inputs.transparent && host_supports_blur(inputs)
}

/// Returns the `WindowBackdrop` support bitmask for `inputs` (`Blur` bit when supported by the
/// Wayland compositor and GPU path, independent of current transparency; else 0).
#[inline]
#[doc(hidden)] pub const fn supported_mask(inputs: WaylandBackdropInputs) -> u8 {
    if host_supports_blur(inputs) {
        WindowBackdrop::Blur.support_bit()
    } else {
        0
    }
}

/// Pure eligibility rule for Linux Wayland whole-surface blur (`WindowBackdrop::Blur`).
///
/// Only `WindowBackdrop::Blur` activates on Wayland; Windows-specific materials (`Mica`,
/// `MicaAlt`, `Acrylic`) never activate on Linux.
#[inline]
#[doc(hidden)] pub const fn eligible_backdrop(inputs: WaylandBackdropInputs) -> Option<WindowBackdrop> {
    if matches!(inputs.requested, WindowBackdrop::Blur) && surface_supports_blur(inputs) {
        Some(WindowBackdrop::Blur)
    } else {
        None
    }
}

/// Whether per-element `El::system_material` shaped Wayland blur mode should be enabled on
/// `RuntimeCore`.
///
/// Active only when Wayland blur is supported on this surface, `WindowBackdrop::None` is active
/// (`WindowBackdrop::Blur` takes precedence as whole-surface blur), and `RUNE_SYSTEM_MATERIAL`
/// is not `off`.
#[inline]
#[doc(hidden)] pub const fn should_enable_wayland_blur_materials(
    inputs: WaylandBackdropInputs,
    active_window_backdrop: WindowBackdrop,
    env_mode: MaterialMode,
) -> bool {
    !matches!(env_mode, MaterialMode::Off)
        && matches!(inputs.requested, WindowBackdrop::None)
        && matches!(active_window_backdrop, WindowBackdrop::None)
        && surface_supports_blur(inputs)
}

/// Whether a Linux transparent window whose requested backdrop could not activate must clear its
/// surface to an opaque theme-matched fallback so it never opens a transparent hole.
#[inline]
#[doc(hidden)] pub const fn needs_opaque_fallback(
    is_overlay: bool,
    transparent: bool,
    requested: WindowBackdrop,
    active: WindowBackdrop,
) -> bool {
    !is_overlay && transparent && requested.is_active() && !active.is_active()
}

/// Narrow atomic Wayland blur protocol seam for off-screen unit testing of exact wire request
/// order and lifecycle teardown.
#[doc(hidden)] pub trait WaylandBlurSeam {
    /// Handle to a temporary `wl_region`.
    type Region;

    /// `wl_compositor.create_region`.
    fn create_region(&mut self) -> Option<Self::Region>;
    /// `wl_region.add(x, y, width, height)`.
    fn region_add(&mut self, region: &Self::Region, rect: RegionRect);
    /// `wl_region.destroy`.
    fn region_destroy(&mut self, region: Self::Region);

    /// `ext_background_effect_manager_v1.get_background_effect(surface)`.
    fn ext_get_background_effect(&mut self) -> bool;
    /// `ext_background_effect_surface_v1.set_blur_region(region)`.
    fn ext_set_blur_region(&mut self, region: Option<&Self::Region>);
    /// `ext_background_effect_surface_v1.destroy`.
    fn ext_destroy_effect(&mut self);

    /// `org_kde_kwin_blur_manager.create(surface)`.
    fn kde_create(&mut self) -> bool;
    /// `org_kde_kwin_blur.set_region(region)`.
    fn kde_set_region(&mut self, region: Option<&Self::Region>);
    /// `org_kde_kwin_blur.commit`.
    fn kde_commit(&mut self);
    /// `org_kde_kwin_blur_manager.unset(surface)`.
    fn kde_unset(&mut self);
    /// `org_kde_kwin_blur.release`.
    fn kde_release(&mut self);
}

/// Explicit per-surface Wayland blur state machine.
///
/// Guarantees:
/// - In `Inactive`, no per-surface blur object exists on `wl_surface` (so `WindowBackdrop::None`
///   on surfaces without `El::system_material` never overrides compositor global blur rules).
/// - While a surface has `El::system_material` elements under `ext_background_effect_v1`,
///   `ActiveExt` stays live across zero-blur frames (`applied: BlurRegion::Elements(vec![])`) by
///   sending an explicit empty `wl_region` (never `NULL`), preventing compositor namespace blur
///   rules from blurring the whole surface during fade-ins, fade-outs, or clips.
/// - In `ActiveExt`, `get_background_effect` is never called a second time (preventing the
///   fatal `background_effect_exists` protocol error across resize, springing animations, and
///   seamless `WindowBackdrop::Blur` <-> `El::system_material` transitions).
/// - In `Closed`, every subsequent sync is ignored (preventing the fatal `surface_destroyed`
///   protocol error).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum BlurState {
    #[default]
    Inactive,
    ActiveExt { applied: BlurRegion },
    ActiveKde { applied: BlurRegion },
    Closed,
}

/// Outcome of syncing [`SurfaceBlurTracker`] for one surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct BlurSync {
    /// What `Cx::window_backdrop()` should report (`Blur` only for whole-surface blur).
    pub active: WindowBackdrop,
    /// Support bitmask for `Cx::window_backdrop_supported(...)`.
    pub supported_mask: u8,
    /// Whether `RuntimeCore::set_wayland_blur_materials` should be enabled.
    pub material_blur_enabled: bool,
    /// Whether a non-overlay transparent window should clear to an opaque fallback colour.
    pub opaque_fallback: bool,
    /// `true` whenever wire requests were sent that require a `wl_surface.commit` (for example
    /// via wgpu present) to land atomically.
    pub needs_commit: bool,
}

/// Lifecycle phase of a `wl_surface` with respect to per-element material blur.
///
/// Until the surface presents its first frame, non-present backdrop syncs (`sync_backdrop`)
/// sync only compositor capability and whole-surface `WindowBackdrop::Blur`, ignoring any
/// `PaintState` material records that could be left over from a released surface or a hidden
/// build. The first frame's pre-present sync (`sync_frame_materials` / `note_frame_presented`)
/// transitions to `Presented` and brings that surface's real material state atomically with
/// `queue.present()`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum SurfacePhase {
    #[default]
    AwaitingFirstFrame,
    Presented,
}

/// Per-`wl_surface` state machine driving `ext_background_effect_v1` and
/// `org_kde_kwin_blur_manager` through [`WaylandBlurSeam`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct SurfaceBlurTracker {
    state: BlurState,
    phase: SurfacePhase,
}
