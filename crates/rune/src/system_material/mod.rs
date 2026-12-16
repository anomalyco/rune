//! System backdrop materials (`El::system_material`): the platform blurs what is behind the
//! window under an element's rounded rect. On macOS a native view per material sits under the
//! transparent Metal layer or CPU `CALayer` and moves in the same Core Animation transaction as
//! the frame, so the material, Rune's shadow and the content on top present together. Everywhere
//! else, in opaque windows and in headless renders, the element's fill (or a neutral tint) stands
//! in.

#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
pub(crate) mod macos;
#[cfg(all(not(feature = "desktop-shell"), target_os = "macos"))]
#[path = "macos/live.rs"]
#[allow(unsafe_code, dead_code)]
mod live;
#[cfg(all(not(feature = "desktop-shell"), target_os = "macos"))]
#[path = "../desktop_shell_stubs/system_material.rs"]
pub(crate) mod macos;
mod params;
#[cfg(all(feature = "desktop-shell", any(test, all(target_os = "windows", feature = "windows-system-material"))))]
pub(crate) mod windows;
#[cfg(all(test, any(feature = "desktop-shell", not(target_os = "macos"))))]
mod cpu_tests;
#[cfg(all(test, any(feature = "desktop-shell", not(target_os = "macos"))))]
mod params_tests;
#[cfg(all(test, any(feature = "desktop-shell", not(target_os = "macos"))))]
mod tests;

use crate::Color;
#[cfg(any(test, target_os = "macos"))]
pub(crate) use params::{BoundedMaskCache, build_fade_mask_pixels};
#[cfg(all(target_os = "macos", feature = "macos-backdrop"))]
pub(crate) use params::BackdropColorMatrix;
#[cfg(any(test, all(target_os = "macos", feature = "macos-backdrop")))]
pub(crate) use params::{BackdropFilterSpec, backdrop_filter_plan};
#[cfg(test)]
pub(crate) use params::{
    DEFAULT_BACKDROP_BLUR, MAX_MATERIAL_BLUR, MAX_MATERIAL_BRIGHTNESS, backdrop_color_matrix,
};
pub(crate) use params::{
    BackdropConfig, FadeMaskKey, backdrop_mask_digest, compute_backdrop_mask,
    visual_effect_config,
};
#[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
pub(crate) use params::MAX_MATERIAL_SATURATION;
pub use params::{MacVisualEffectMaterial, MaterialParams};
use rune_motion::NodeId;

pub use rune_el::system_material::{MAX_NATIVE_MATERIALS, SystemMaterial};
pub(crate) use rune_el::system_material::MAX_NATIVE_MATERIALS_CAP;

/// Minimum effective element opacity required to remain in a Wayland compositor blur region.
/// Wayland blur protocols (`ext_background_effect_v1`, `org_kde_kwin_blur`) have no opacity
/// parameter, so dropping an element below 0.10 prevents a full-strength blur ghost during
/// exit fades.
pub(crate) const WAYLAND_BLUR_MIN_OPACITY: f32 = 0.10;

/// Per-frame physical-pixel geometry and ancestor clip for one `El::system_material` element
/// participating in Wayland compositor blur (`platform::wayland::backdrop`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WaylandMaterialBlur {
    pub rect: [f32; 4],
    pub radius: f32,
    pub clip: [f32; 4],
    pub opacity: f32,
}

/// Clamp a configured per-window native material cap to the internal ceiling.
pub(crate) fn clamp_max_native_materials(max: usize) -> usize {
    max.min(MAX_NATIVE_MATERIALS_CAP)
}

/// One-time stderr notice when visible `El::system_material` elements exceed the per-window cap.
pub(crate) fn fallback_notice(fallen: usize, total: usize, limit: usize) -> String {
    let first = limit + 1;
    if fallen == 1 {
        format!(
            "rune: native system material {first} of {total} exceeded limit {limit} and fell back to its fill (raise with App::max_native_materials)"
        )
    } else {
        format!(
            "rune: {fallen} of {total} native system materials ({first}..={total}) exceeded limit {limit} and fell back to their fill (raise with App::max_native_materials)"
        )
    }
}

/// One visible [`El::system_material`](crate::El::system_material) element as built this frame,
/// in paint order and in the window's physical pixels (divide by the window scale for points).
///
/// On macOS Rune hosts a native material view for each of these. Elsewhere Rune draws the
/// element's fallback fill and nothing more, but the rects are still collected, so an app can
/// drive its own backdrop (a companion window or composition visual) under them with
/// [`OverlaySpec::on_materials`](crate::OverlaySpec::on_materials) or
/// [`Runtime::system_materials`](crate::Runtime::system_materials). Only elements within the
/// window's native material limit ([`App::max_native_materials`](crate::App::max_native_materials))
/// are listed. Read-only: Rune builds these, apps don't.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct MaterialDraw {
    /// The element's identity, stable across frames while it stays mounted.
    pub id: NodeId,
    /// The element's [`SystemMaterial`].
    pub material: SystemMaterial,
    /// x, y, width, height from the window's top left, in physical pixels. The element's whole
    /// rect: clipping by a scroll view or a clipping ancestor is not applied, so a backdrop
    /// that must stop at a clip edge has to clip itself.
    pub rect: [f32; 4],
    /// Corner radius in physical pixels (the largest corner), already clamped to half the
    /// shorter side.
    pub radius: f32,
    /// Continuous corners (`El::continuous_corners`).
    pub continuous: bool,
    /// The element's effective opacity, ancestors included.
    pub opacity: f32,
    /// Per-element appearance overrides set by [`El::system_material_with`](crate::El::system_material_with).
    pub(crate) params: MaterialParams,
}

impl MaterialDraw {
    /// The element's frame (x, y, width, height from the window's top left) and corner radius
    /// in window points, given the window scale ([`MaterialFrame::scale`]).
    pub fn points(&self, scale: f32) -> ([f64; 4], f64) {
        let s = f64::from(scale.max(1e-3));
        (self.rect.map(|v| f64::from(v) / s), f64::from(self.radius) / s)
    }

    /// Per-element appearance overrides set by
    /// [`El::system_material_with`](crate::El::system_material_with), or [`MaterialParams::new`]
    /// when built with [`El::system_material`](crate::El::system_material).
    pub const fn params(&self) -> MaterialParams { self.params }
}

/// One presented frame's [`MaterialDraw`]s and the window scale they are measured at, as
/// [`OverlaySpec::on_materials`](crate::OverlaySpec::on_materials) hears it.
#[derive(Clone, Copy, Debug)]
pub struct MaterialFrame<'a> {
    draws: &'a [MaterialDraw],
    scale: f32,
}

impl<'a> MaterialFrame<'a> {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn new(draws: &'a [MaterialDraw], scale: f32) -> Self { Self { draws, scale } }

    /// The frame's material elements in paint order, in physical pixels; empty when none are
    /// visible.
    pub fn draws(&self) -> &'a [MaterialDraw] { self.draws }

    /// Physical pixels per window point (the window's scale, before the view's zoom).
    pub fn scale(&self) -> f32 { self.scale }
}

impl<S: 'static> crate::Runtime<S> {
    /// The visible [`El::system_material`](crate::El::system_material) elements of the last
    /// built frame, in paint order and physical pixels ([`MaterialDraw`]), for an app that
    /// drives its own backdrop under them where Rune hosts no native material. A window can
    /// read them from `App::on_frame_drawn`; an overlay hears each frame's just before it
    /// presents through [`OverlaySpec::on_materials`](crate::OverlaySpec::on_materials).
    ///
    /// ```
    /// # use rune::{Env, Runtime, SystemMaterial, el};
    /// let view = |_: &(), _: &mut rune::Cx<()>| el().size(100.0, 40.0).radius(20.0).system_material(SystemMaterial::Glass);
    /// let mut rt = Runtime::new((), view, (100.0, 40.0), Env::default());
    /// rt.frame(0.0);
    /// let draw = rt.system_materials()[0];
    /// assert_eq!(draw.points(rt.window_scale()), ([0.0, 0.0, 100.0, 40.0], 20.0));
    /// ```
    pub fn system_materials(&self) -> &[MaterialDraw] { self.core().system_materials() }
}

/// The native material draws and window backing scale to hand to the platform material host.
/// `MaterialDraw` rects and radii are in physical device pixels, while native material views
/// sit in window points, so this uses `window_scale()` rather than `env.scale` (`window_scale * zoom`).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn present_draws(rt: &crate::runtime::RuntimeCore) -> (&[MaterialDraw], f32) {
    (rt.system_materials(), rt.window_scale())
}

/// Non-opaque material draws for Windows 11 Acrylic visuals (excludes elements whose resolved
/// fill is opaque, matching Wayland's fill rules while `Runtime::system_materials` and
/// `on_materials` keep listing every visible material element).
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
pub(crate) fn windows_present_draws(rt: &crate::runtime::RuntimeCore) -> &[MaterialDraw] {
    rt.paint.windows_material_draws()
}

/// Callback registered by [`OverlaySpec::on_materials`](crate::OverlaySpec::on_materials).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) type OnMaterials = Box<dyn FnMut(MaterialFrame<'_>)>;

/// Hands a frame about to present to `OverlaySpec::on_materials`, when one is set.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn announce(hook: &mut Option<OnMaterials>, rt: &crate::runtime::RuntimeCore) {
    if let Some(hook) = hook {
        let (draws, scale) = present_draws(rt);
        hook(MaterialFrame::new(draws, scale));
    }
}

/// Which existing view each draw takes: the view that showed the same element, else a free view
/// of the same material, else none (the caller makes one). `views` holds each view's material
/// and the element it showed last; `draws` each draw's material and element.
#[cfg_attr(not(any(test, target_os = "macos", all(target_os = "windows", feature = "windows-system-material"))), allow(dead_code))]
pub(crate) fn assign(views: &[(SystemMaterial, Option<NodeId>)], draws: &[(SystemMaterial, NodeId)]) -> Vec<Option<usize>> {
    let mut taken = vec![false; views.len()];
    let mut out = vec![None; draws.len()];
    for (slot, &(material, id)) in out.iter_mut().zip(draws) {
        if let Some(v) = (0..views.len()).find(|&v| !taken[v] && views[v] == (material, Some(id))) {
            taken[v] = true;
            *slot = Some(v);
        }
    }
    for (slot, &(material, _)) in out.iter_mut().zip(draws) {
        if slot.is_some() { continue; }
        if let Some(v) = (0..views.len()).find(|&v| !taken[v] && views[v].0 == material) {
            taken[v] = true;
            *slot = Some(v);
        }
    }
    out
}

/// Core Animation `zPosition` for the drawn UI layer (`CAMetalLayer` on Metal or
/// `CoreAnimationSink`'s `CALayer` on CPU) so it always composites above `RuneMaterialHost`
/// (`0.0`) and below `DotCycleLayers` (`1.5`) and `RuneNativeViewHost` (`2.0`).
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) const CONTENT_LAYER_Z_POSITION: f64 = 1.0;

/// Outcome of reconciling macOS native `El::system_material` views on a CPU-rendered (`CALayer`)
/// window (`CpuFirst::Only` or no-Metal fallback).
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CpuMaterialUpdate {
    /// Whether native material views are active for this frame.
    pub(crate) active: bool,
    /// Whether the caller must rebuild the current frame's instance stream after updating
    /// `PaintState::set_native_materials(active)` (activating punch-through when materials appear,
    /// or restoring fallback fills if native materials turn off while elements remain mounted).
    pub(crate) rebuild: bool,
}

/// Pure transition rule for macOS native `El::system_material` on a CPU-rendered (`CALayer`)
/// window.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) const fn cpu_material_update(
    was_active: bool,
    transparent: bool,
    found: bool,
    mode: Mode,
) -> CpuMaterialUpdate {
    let active = transparent && found && !matches!(mode, Mode::Off);
    let rebuild = if active { !was_active } else { was_active && found };
    CpuMaterialUpdate { active, rebuild }
}

/// Consecutive unchanged frames before dropping `presentsWithTransaction` for static native
/// materials. Long enough to avoid flip-flopping (and reacquiring drawables) when a material
/// moves below the display refresh rate, short enough (~33 ms at 120 Hz) that sustained
/// scrolling or typing beside a static sidebar or glass pill presents asynchronously.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) const STATIC_SETTLE_FRAMES: u8 = 4;

/// Snapshot of one native material slot's visible properties in window points.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MaterialSlotState {
    pub(crate) material: SystemMaterial,
    pub(crate) owner: Option<NodeId>,
    pub(crate) shape: Option<([f64; 4], f64, bool)>,
    pub(crate) shown: Option<f64>,
    pub(crate) ve_config: Option<(isize, isize, isize)>,
    pub(crate) fade: Option<FadeMaskKey>,
    pub(crate) backdrop: Option<BackdropConfig>,
    pub(crate) backdrop_cutout_digest: u64,
}

/// Whether applying `draws` (at window backing `scale`, with `resolve` mapping each draw's
/// `SystemMaterial` to the native view kind) leaves every currently shown slot identical and
/// adds or hides none.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) fn slots_match_draws_by(
    slot_count: usize,
    slot_at: impl Fn(usize) -> MaterialSlotState,
    draws: &[MaterialDraw],
    scale: f32,
    mut resolve: impl FnMut(SystemMaterial, MaterialParams) -> SystemMaterial,
) -> bool {
    let draws = &draws[..draws.len().min(MAX_NATIVE_MATERIALS_CAP)];
    if slot_count > 128 {
        return false;
    }
    let shown_count = (0..slot_count).filter(|&i| slot_at(i).shown.is_some()).count();
    if shown_count != draws.len() {
        return false;
    }
    let resolved: Vec<SystemMaterial> =
        draws.iter().map(|d| resolve(d.material, d.params)).collect();
    let mut matched = 0u128;
    for (draw_idx, (draw, &material)) in draws.iter().zip(&resolved).enumerate() {
        let (frame, radius) = draw.points(scale);
        let shape = (frame, radius, draw.continuous);
        let alpha = f64::from(draw.opacity.clamp(0.0, 1.0));
        let is_glass = material == SystemMaterial::Glass;
        let is_backdrop = material == SystemMaterial::Backdrop;
        let is_ve = !is_glass && !is_backdrop;
        let expected_ve_config = is_ve.then(|| visual_effect_config(material, draw.params));
        let expected_fade = is_ve.then(|| draw.params.fade_mask_key()).flatten();
        let expected_backdrop = is_backdrop.then(|| BackdropConfig::from_params(draw.params));
        let expected_cutout_digest = if is_backdrop {
            let upper: Vec<([f64; 4], f64, f64)> = draws[draw_idx + 1..]
                .iter()
                .zip(&resolved[draw_idx + 1..])
                .filter(|(_, m)| **m == SystemMaterial::Backdrop)
                .map(|(upper_draw, _)| {
                    let (uf, ur) = upper_draw.points(scale);
                    let ua = f64::from(upper_draw.opacity.clamp(0.0, 1.0));
                    (uf, ur, ua)
                })
                .collect();
            let mask = compute_backdrop_mask(frame, &upper);
            backdrop_mask_digest(&mask)
        } else {
            0
        };
        let Some(idx) = (0..slot_count).find(|&i| {
            if (matched & (1u128 << i)) != 0 {
                return false;
            }
            let s = slot_at(i);
            s.material == material
                && s.owner == Some(draw.id)
                && s.shape == Some(shape)
                && s.shown == Some(alpha)
                && s.ve_config == expected_ve_config
                && s.fade == expected_fade
                && s.backdrop == expected_backdrop
                && s.backdrop_cutout_digest == expected_cutout_digest
        }) else {
            return false;
        };
        matched |= 1u128 << idx;
    }
    true
}

#[cfg(test)]
pub(crate) fn slots_match_draws(
    slots: &[MaterialSlotState],
    draws: &[MaterialDraw],
    scale: f32,
    resolve: impl FnMut(SystemMaterial, MaterialParams) -> SystemMaterial,
) -> bool {
    slots_match_draws_by(slots.len(), |i| slots[i], draws, scale, resolve)
}

/// Updates the consecutive unchanged-frame counter for active synced native materials and
/// returns the desired `PresentFlag::materials` state: `Some(true)` when any material changed,
/// `Some(false)` once `STATIC_SETTLE_FRAMES` unchanged frames have passed, or `None` while
/// still settling.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) fn material_sync_flag(changed: bool, static_frames: &mut u8) -> Option<bool> {
    if changed {
        *static_frames = 0;
        Some(true)
    } else {
        *static_frames = static_frames.saturating_add(1);
        (*static_frames >= STATIC_SETTLE_FRAMES).then_some(false)
    }
}

/// Whether macOS native material views currently need a synchronous full frame, blocking
/// `only_loops` and `Gate::QuietTimer`.
///
/// Returns `false` once an active synced or legacy material has stayed unchanged for
/// `STATIC_SETTLE_FRAMES` frames with `presentsWithTransaction` turned off (or when no native
/// material is active or awaiting its unmount hide and no transaction owner is set). Returns
/// `true` while activating, settling, re-dirtied, unsynced, awaiting an unmount hide, or while
/// any `PresentFlag` owner keeps transactions enabled.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) fn materials_require_sync(
    mode: Mode,
    active: bool,
    has_host: bool,
    has_shown: bool,
    static_frames: u8,
    flag: PresentFlag,
) -> bool {
    if flag.written() {
        return true;
    }
    if !active {
        return has_shown;
    }
    mode == Mode::Unsynced || !has_host || static_frames < STATIC_SETTLE_FRAMES
}

/// Quiet-path companion to [`materials_require_sync`] for `Gate::QuietTimer` / `quiet_tick`.
/// When `ignore_live_resize` is `false`, delegates to [`materials_require_sync`]. When `true`
/// (non-resize ticks during macOS live resize), ignores `PresentFlag::live` alone while still
/// requiring a synchronous draw for non-live window transactions, `Mode::Unsynced`, pending
/// unmount hides, missing host views, or any mismatch against the current draws.
#[cfg_attr(not(any(test, all(target_os = "macos", feature = "desktop-shell"))), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn materials_require_quiet_sync(
    mode: Mode,
    active: bool,
    has_host: bool,
    has_shown: bool,
    static_frames: u8,
    flag: PresentFlag,
    draws_match: bool,
    ignore_live_resize: bool,
) -> bool {
    if !ignore_live_resize {
        return materials_require_sync(mode, active, has_host, has_shown, static_frames, flag);
    }
    if flag.has_non_live_window_transaction() {
        return true;
    }
    if !active {
        return has_shown;
    }
    mode == Mode::Unsynced || !has_host || !draws_match
}

/// The Metal layer's `presentsWithTransaction`, which native materials, a moving window frame,
/// a live resize, a synchronous non-live resize (such as macOS zoom / un-zoom animations), and a
/// newly created window's order-in launch frame all need. One owner, so none turns it off under
/// another.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PresentFlag {
    moving: bool,
    materials: bool,
    native_views: bool,
    dot_cycles: bool,
    live: bool,
    launch: bool,
    sync_resize: bool,
    written: bool,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl PresentFlag {
    /// Whether the layer presents with transactions.
    pub(crate) fn written(&self) -> bool {
        self.written
    }

    /// Whether a non-live-resize window transaction owner (`moving`, `launch`, or `sync_resize`)
    /// currently holds `presentsWithTransaction` open.
    pub(crate) fn has_non_live_window_transaction(&self) -> bool {
        self.moving || self.launch || self.sync_resize
    }

    /// A window frame animation started or stopped. The value to write, when it changed.
    pub(crate) fn moving(&mut self, on: bool) -> Option<bool> {
        self.moving = on;
        self.write()
    }

    /// Native materials synced with the drawable switched on or off. The value to write, when it changed.
    pub(crate) fn materials(&mut self, on: bool) -> Option<bool> {
        self.materials = on;
        self.write()
    }

    /// Hosted `El::native_view` containers synced with the drawable switched on or off.
    pub(crate) fn native_views(&mut self, on: bool) -> Option<bool> {
        self.native_views = on;
        self.write()
    }

    /// Core Animation `El::dot_cycle` layers synced with the drawable switched on or off.
    pub(crate) fn dot_cycles(&mut self, on: bool) -> Option<bool> {
        self.dot_cycles = on;
        self.write()
    }

    /// The user started or stopped dragging the window's edge. The value to write, when it changed.
    pub(crate) fn live(&mut self, on: bool) -> Option<bool> {
        self.live = on;
        self.write()
    }

    /// A newly created window is presenting its first frame inside the order-in transaction.
    /// The value to write, when it changed.
    pub(crate) fn launch(&mut self, on: bool) -> Option<bool> {
        self.launch = on;
        self.write()
    }

    /// A synchronous non-live-resize redraw (such as macOS zoom / un-zoom frame animation or
    /// cross-display scale change) is presenting one frame inside AppKit's current Core Animation
    /// transaction. The value to write, when it changed.
    pub(crate) fn sync_resize(&mut self, on: bool) -> Option<bool> {
        self.sync_resize = on;
        self.write()
    }

    /// Applies a scoped `sync_resize` transition given whether a live Metal surface is attached.
    /// Arming (`on == true`) without a surface is a no-op; clearing (`on == false`) always clears
    /// `sync_resize` even if the surface disappeared mid-draw so the flag never latches permanently.
    pub(crate) fn apply_sync_resize(&mut self, has_surface: bool, on: bool) -> Option<bool> {
        if on && !has_surface {
            return None;
        }
        self.sync_resize(on)
    }

    fn write(&mut self) -> Option<bool> {
        let on = self.moving
            || self.materials
            || self.native_views
            || self.dot_cycles
            || self.live
            || self.launch
            || self.sync_resize;
        (on != self.written).then(|| { self.written = on; on })
    }
}

/// Deferred end-of-turn `CATransaction::flush` state for non-resize transactional presents on macOS.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DeferredTxFlush {
    #[default]
    Idle,
    Armed,
}

/// Lifecycle inputs driving [`DeferredTxFlush::step`].
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeferredTxFlushEvent {
    Presented {
        transactional: bool,
        resizing: bool,
        launch_waiting: bool,
    },
    TurnEnding,
    Reset,
}

/// Side effect returned by [`DeferredTxFlush::step`].
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeferredTxFlushEffect {
    Flush,
}

#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
impl DeferredTxFlush {
    pub(crate) fn step(&mut self, event: DeferredTxFlushEvent) -> Option<DeferredTxFlushEffect> {
        match (*self, event) {
            (_, DeferredTxFlushEvent::Reset) => {
                *self = Self::Idle;
                None
            }
            (
                _,
                DeferredTxFlushEvent::Presented {
                    transactional,
                    resizing,
                    launch_waiting,
                },
            ) => {
                if transactional && !resizing && !launch_waiting {
                    *self = Self::Armed;
                } else if resizing || launch_waiting {
                    *self = Self::Idle;
                }
                None
            }
            (Self::Armed, DeferredTxFlushEvent::TurnEnding) => {
                *self = Self::Idle;
                Some(DeferredTxFlushEffect::Flush)
            }
            (Self::Idle, DeferredTxFlushEvent::TurnEnding) => None,
        }
    }
}

/// One corner radius for a rect: native materials take a single radius, so this uses the
/// largest corner, clamped to half the shorter side as Rune's own rounded rects are.
pub(crate) fn clamp_radius(radii: [f32; 4], width: f32, height: f32) -> f32 {
    radii.into_iter().fold(0.0f32, f32::max).min(width.min(height) * 0.5).max(0.0)
}

/// What a material element paints in Rune's own surface when no native view backs it: its
/// fill, or a neutral tint close to the material's average look when it has none.
pub(crate) fn fallback_fill(fill: Color, dark: bool) -> Color {
    if fill.a > 0.0 { return fill; }
    if dark { Color { r: 0.16, g: 0.16, b: 0.17, a: 0.94 } } else { Color { r: 0.96, g: 0.96, b: 0.97, a: 0.94 } }
}

/// How the shell hosts materials, from `RUNE_SYSTEM_MATERIAL`: unset for native views synced
/// with the drawable; `legacy` forces the pre-26 `NSVisualEffectView` path; `unsynced` moves
/// native views outside the drawable's transaction (to compare); `off` draws the fallback.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Mode {
    #[default]
    Synced,
    Legacy,
    Unsynced,
    Off,
}

impl Mode {
    pub(crate) fn parse(value: Option<&str>) -> Mode {
        match value.map(str::trim) {
            Some("legacy") => Mode::Legacy,
            Some("unsynced") => Mode::Unsynced,
            Some("off" | "0") => Mode::Off,
            _ => Mode::Synced,
        }
    }

    #[cfg_attr(not(any(target_os = "macos", all(target_os = "windows", feature = "windows-system-material"), all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub(crate) fn from_env() -> Mode {
        Mode::parse(rune_core::env::var("RUNE_SYSTEM_MATERIAL").as_deref())
    }

    /// Resolves which native material backs `material` given whether `NSGlassEffectView` and
    /// opt-in `SystemMaterial::Backdrop` (`macos-backdrop`) are available: `Glass` falls back
    /// to `Popover` before macOS 26 and in legacy mode; `Backdrop` falls back to `Popover` when
    /// unavailable (feature off, `RUNE_MACOS_BACKDROP=off`, or missing runtime classes) and in
    /// legacy mode; `Popover` and `Sidebar` stay as requested.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub(crate) fn resolve_with(
        self,
        material: SystemMaterial,
        has_glass: bool,
        has_backdrop: bool,
    ) -> SystemMaterial {
        match material {
            SystemMaterial::Glass if self == Mode::Legacy || !has_glass => SystemMaterial::Popover,
            SystemMaterial::Backdrop if self == Mode::Legacy || !has_backdrop => {
                SystemMaterial::Popover
            }
            other => other,
        }
    }

    /// Resolves the native material for a specific draw `(material, params)`, falling back from
    /// `Backdrop` to `Popover` if `params` requires tone roll-off filters (`highlights` /
    /// `shadows`) and `has_backdrop_tone` is false.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub(crate) fn resolve_draw_with(
        self,
        material: SystemMaterial,
        params: MaterialParams,
        has_glass: bool,
        has_backdrop: bool,
        has_backdrop_tone: bool,
    ) -> SystemMaterial {
        let resolved = self.resolve_with(material, has_glass, has_backdrop);
        if resolved == SystemMaterial::Backdrop
            && BackdropConfig::from_params(params).needs_tone_filters()
            && !has_backdrop_tone
        {
            return SystemMaterial::Popover;
        }
        resolved
    }
}

/// Parses `RUNE_MACOS_BACKDROP`: `"off"`, `"0"`, or `"false"` (trimmed, ASCII
/// case-insensitive) disables the opt-in macOS backdrop path and falls back to `Popover`.
#[cfg_attr(not(any(test, all(target_os = "macos", feature = "macos-backdrop"))), allow(dead_code))]
pub(crate) fn backdrop_env_enabled(value: Option<&str>) -> bool {
    !matches!(
        value.map(str::trim),
        Some(v) if v.eq_ignore_ascii_case("off") || v == "0" || v.eq_ignore_ascii_case("false")
    )
}

/// Whether `SystemMaterial::Backdrop` is available given compile-time `macos-backdrop` feature
/// enablement, the `RUNE_MACOS_BACKDROP` environment override, and runtime QuartzCore class
/// availability.
#[cfg_attr(not(any(test, all(target_os = "macos", feature = "macos-backdrop"))), allow(dead_code))]
pub(crate) fn backdrop_available(
    feature_enabled: bool,
    env_value: Option<&str>,
    runtime_classes_present: bool,
) -> bool {
    feature_enabled && backdrop_env_enabled(env_value) && runtime_classes_present
}
