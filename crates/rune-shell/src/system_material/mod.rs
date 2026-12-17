//! System backdrop materials (`El::system_material`): the platform blurs what is behind the
//! window under an element's rounded rect. On macOS a native view per material sits under the
//! transparent Metal layer or CPU `CALayer` and moves in the same Core Animation transaction as
//! the frame, so the material, Rune's shadow and the content on top present together. Everywhere
//! else, in opaque windows and in headless renders, the element's fill (or a neutral tint) stands
//! in.

#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
#[doc(hidden)] pub mod macos;
#[cfg(all(not(feature = "desktop-shell"), target_os = "macos"))]
#[path = "macos/live.rs"]
#[allow(unsafe_code, dead_code)]
#[doc(hidden)] pub mod live;
#[cfg(all(not(feature = "desktop-shell"), target_os = "macos"))]
#[path = "../desktop_shell_stubs/system_material.rs"]
#[doc(hidden)] pub mod macos;
#[doc(hidden)] pub mod params;
#[cfg(all(feature = "desktop-shell", any(test, feature = "test-hooks", all(target_os = "windows", feature = "windows-system-material"))))]
#[doc(hidden)] pub mod windows;

#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[doc(hidden)] pub use params::{BoundedMaskCache, build_fade_mask_pixels};
#[cfg(all(target_os = "macos", feature = "macos-backdrop"))]
#[doc(hidden)] pub use params::BackdropColorMatrix;
#[cfg(any(test, feature = "test-hooks", all(target_os = "macos", feature = "macos-backdrop")))]
#[doc(hidden)] pub use params::{BackdropFilterSpec, backdrop_filter_plan};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use params::{
    DEFAULT_BACKDROP_BLUR, MAX_MATERIAL_BLUR, MAX_MATERIAL_BRIGHTNESS, backdrop_color_matrix,
};
#[doc(hidden)] pub use params::{
    BackdropConfig, FadeMaskKey, backdrop_mask_digest, compute_backdrop_mask,
    visual_effect_config,
};
#[cfg(any(test, feature = "test-hooks", all(target_os = "windows", feature = "windows-system-material")))]
#[doc(hidden)] pub use params::MAX_MATERIAL_SATURATION;
pub use params::{MacVisualEffectMaterial, MaterialParams};
use rune_motion::NodeId;

pub use rune_el::system_material::{MAX_NATIVE_MATERIALS, SystemMaterial};
#[doc(hidden)] pub use rune_el::system_material::MAX_NATIVE_MATERIALS_CAP;

pub use rune_el::runtime_pods::system_material::MaterialDraw;
#[doc(hidden)] pub use rune_el::runtime_pods::system_material::{
    WAYLAND_BLUR_MIN_OPACITY, WaylandMaterialBlur, clamp_radius,
    fallback_fill, fallback_notice,
};

pub use crate::app::shell_hooks::MaterialFrame;

/// The native material draws and window backing scale to hand to the platform material host.
/// `MaterialDraw` rects and radii are in physical device pixels, while native material views
/// sit in window points, so this uses `window_scale()` rather than `env.scale` (`window_scale * zoom`).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn present_draws(rt: &crate::runtime::RuntimeCore) -> (&[MaterialDraw], f32) {
    (rt.system_materials(), rt.window_scale())
}

/// Non-opaque material draws for Windows 11 Acrylic visuals (excludes elements whose resolved
/// fill is opaque, matching Wayland's fill rules while `Runtime::system_materials` and
/// `on_materials` keep listing every visible material element).
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
#[doc(hidden)] pub fn windows_present_draws(rt: &crate::runtime::RuntimeCore) -> &[MaterialDraw] {
    rt.paint.windows_material_draws()
}

/// Callback registered by [`OverlaySpec::on_materials`](crate::OverlaySpec::on_materials).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub type OnMaterials = Box<dyn FnMut(MaterialFrame<'_>)>;

/// Hands a frame about to present to `OverlaySpec::on_materials`, when one is set.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn announce(hook: &mut Option<OnMaterials>, rt: &crate::runtime::RuntimeCore) {
    if let Some(hook) = hook {
        let (draws, scale) = present_draws(rt);
        hook(MaterialFrame::new(draws, scale));
    }
}

/// Which existing view each draw takes: the view that showed the same element, else a free view
/// of the same material, else none (the caller makes one). `views` holds each view's material
/// and the element it showed last; `draws` each draw's material and element.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos", all(target_os = "windows", feature = "windows-system-material"))), allow(dead_code))]
#[doc(hidden)] pub fn assign(views: &[(SystemMaterial, Option<NodeId>)], draws: &[(SystemMaterial, NodeId)]) -> Vec<Option<usize>> {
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
#[allow(unused_imports)]
#[doc(hidden)] pub use crate::app::shell_hooks::CONTENT_LAYER_Z_POSITION;

/// Outcome of reconciling macOS native `El::system_material` views on a CPU-rendered (`CALayer`)
/// window (`CpuFirst::Only` or no-Metal fallback).
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct CpuMaterialUpdate {
    /// Whether native material views are active for this frame.
    #[doc(hidden)] pub active: bool,
    /// Whether the caller must rebuild the current frame's instance stream after updating
    /// `PaintState::set_native_materials(active)` (activating punch-through when materials appear,
    /// or restoring fallback fills if native materials turn off while elements remain mounted).
    #[doc(hidden)] pub rebuild: bool,
}

/// Pure transition rule for macOS native `El::system_material` on a CPU-rendered (`CALayer`)
/// window.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub const fn cpu_material_update(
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
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub const STATIC_SETTLE_FRAMES: u8 = 4;

/// Snapshot of one native material slot's visible properties in window points.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct MaterialSlotState {
    #[doc(hidden)] pub material: SystemMaterial,
    #[doc(hidden)] pub owner: Option<NodeId>,
    #[doc(hidden)] pub shape: Option<([f64; 4], f64, bool)>,
    #[doc(hidden)] pub shown: Option<f64>,
    #[doc(hidden)] pub ve_config: Option<(isize, isize, isize)>,
    #[doc(hidden)] pub fade: Option<FadeMaskKey>,
    #[doc(hidden)] pub backdrop: Option<BackdropConfig>,
    #[doc(hidden)] pub backdrop_cutout_digest: u64,
}

/// Whether applying `draws` (at window backing `scale`, with `resolve` mapping each draw's
/// `SystemMaterial` to the native view kind) leaves every currently shown slot identical and
/// adds or hides none.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub fn slots_match_draws_by(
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

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn slots_match_draws(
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
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub fn material_sync_flag(changed: bool, static_frames: &mut u8) -> Option<bool> {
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
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub fn materials_require_sync(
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
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "macos", feature = "desktop-shell"))), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn materials_require_quiet_sync(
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
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use crate::window::shell_hooks::PresentFlag;

#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)] pub struct PresentFlag {
    #[doc(hidden)] pub moving: bool,
    #[doc(hidden)] pub materials: bool,
    #[doc(hidden)] pub native_views: bool,
    #[doc(hidden)] pub dot_cycles: bool,
    #[doc(hidden)] pub live: bool,
    #[doc(hidden)] pub launch: bool,
    #[doc(hidden)] pub sync_resize: bool,
    #[doc(hidden)] pub written: bool,
}

#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
#[allow(dead_code)]
impl PresentFlag {
    /// Whether the layer presents with transactions.
    #[doc(hidden)] pub fn written(&self) -> bool {
        self.written
    }

    /// Whether a non-live-resize window transaction owner (`moving`, `launch`, or `sync_resize`)
    /// currently holds `presentsWithTransaction` open.
    #[doc(hidden)] pub fn has_non_live_window_transaction(&self) -> bool {
        self.moving || self.launch || self.sync_resize
    }

    /// A window frame animation started or stopped. The value to write, when it changed.
    #[doc(hidden)] pub fn moving(&mut self, on: bool) -> Option<bool> {
        self.moving = on;
        self.write()
    }

    /// Native materials synced with the drawable switched on or off. The value to write, when it changed.
    #[doc(hidden)] pub fn materials(&mut self, on: bool) -> Option<bool> {
        self.materials = on;
        self.write()
    }

    /// Hosted `El::native_view` containers synced with the drawable switched on or off.
    #[doc(hidden)] pub fn native_views(&mut self, on: bool) -> Option<bool> {
        self.native_views = on;
        self.write()
    }

    /// Core Animation `El::dot_cycle` layers synced with the drawable switched on or off.
    #[doc(hidden)] pub fn dot_cycles(&mut self, on: bool) -> Option<bool> {
        self.dot_cycles = on;
        self.write()
    }

    /// The user started or stopped dragging the window's edge. The value to write, when it changed.
    #[doc(hidden)] pub fn live(&mut self, on: bool) -> Option<bool> {
        self.live = on;
        self.write()
    }

    /// A newly created window is presenting its first frame inside the order-in transaction.
    /// The value to write, when it changed.
    #[doc(hidden)] pub fn launch(&mut self, on: bool) -> Option<bool> {
        self.launch = on;
        self.write()
    }

    /// A synchronous non-live-resize redraw (such as macOS zoom / un-zoom frame animation or
    /// cross-display scale change) is presenting one frame inside AppKit's current Core Animation
    /// transaction. The value to write, when it changed.
    #[doc(hidden)] pub fn sync_resize(&mut self, on: bool) -> Option<bool> {
        self.sync_resize = on;
        self.write()
    }

    /// Applies a scoped `sync_resize` transition given whether a live Metal surface is attached.
    /// Arming (`on == true`) without a surface is a no-op; clearing (`on == false`) always clears
    /// `sync_resize` even if the surface disappeared mid-draw so the flag never latches permanently.
    #[doc(hidden)] pub fn apply_sync_resize(&mut self, has_surface: bool, on: bool) -> Option<bool> {
        if on && !has_surface {
            return None;
        }
        self.sync_resize(on)
    }

    #[doc(hidden)] pub fn write(&mut self) -> Option<bool> {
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
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum DeferredTxFlush {
    #[default]
    Idle,
    Armed,
}

/// Lifecycle inputs driving [`DeferredTxFlush::step`].
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DeferredTxFlushEvent {
    Presented {
        transactional: bool,
        resizing: bool,
        launch_waiting: bool,
    },
    TurnEnding,
    Reset,
}

/// Side effect returned by [`DeferredTxFlush::step`].
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DeferredTxFlushEffect {
    Flush,
}

#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
impl DeferredTxFlush {
    #[doc(hidden)] pub fn step(&mut self, event: DeferredTxFlushEvent) -> Option<DeferredTxFlushEffect> {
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

/// How the shell hosts materials, from `RUNE_SYSTEM_MATERIAL`: unset for native views synced
/// with the drawable; `legacy` forces the pre-26 `NSVisualEffectView` path; `unsynced` moves
/// native views outside the drawable's transaction (to compare); `off` draws the fallback.
#[doc(hidden)] pub use crate::app::shell_hooks::MaterialMode as Mode;

/// Resolution helpers for [`Mode`], exposed as an extension trait so `system_material` can live
/// outside `app::shell_hooks`'s defining crate without an inherent `impl Mode` (`E0116`).
#[cfg_attr(
    not(any(
        all(target_os = "macos", feature = "desktop-shell"),
        all(any(test, feature = "test-hooks"), not(target_os = "macos")),
    )),
    allow(dead_code)
)]
#[doc(hidden)] pub trait MaterialModeExt {
    /// Resolves which native material backs `material` given whether `NSGlassEffectView` and
    /// opt-in `SystemMaterial::Backdrop` (`macos-backdrop`) are available: `Glass` falls back
    /// to `Popover` before macOS 26 and in legacy mode; `Backdrop` falls back to `Popover` when
    /// unavailable (feature off, `RUNE_MACOS_BACKDROP=off`, or missing runtime classes) and in
    /// legacy mode; `Popover` and `Sidebar` stay as requested.
    fn resolve_with(
        self,
        material: SystemMaterial,
        has_glass: bool,
        has_backdrop: bool,
    ) -> SystemMaterial;

    /// Resolves the native material for a specific draw `(material, params)`, falling back from
    /// `Backdrop` to `Popover` if `params` requires tone roll-off filters (`highlights` /
    /// `shadows`) and `has_backdrop_tone` is false.
    fn resolve_draw_with(
        self,
        material: SystemMaterial,
        params: MaterialParams,
        has_glass: bool,
        has_backdrop: bool,
        has_backdrop_tone: bool,
    ) -> SystemMaterial;
}

impl MaterialModeExt for Mode {
    fn resolve_with(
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

    fn resolve_draw_with(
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
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "macos", feature = "macos-backdrop"))), allow(dead_code))]
#[doc(hidden)] pub fn backdrop_env_enabled(value: Option<&str>) -> bool {
    !matches!(
        value.map(str::trim),
        Some(v) if v.eq_ignore_ascii_case("off") || v == "0" || v.eq_ignore_ascii_case("false")
    )
}

/// Whether `SystemMaterial::Backdrop` is available given compile-time `macos-backdrop` feature
/// enablement, the `RUNE_MACOS_BACKDROP` environment override, and runtime QuartzCore class
/// availability.
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "macos", feature = "macos-backdrop"))), allow(dead_code))]
#[doc(hidden)] pub fn backdrop_available(
    feature_enabled: bool,
    env_value: Option<&str>,
    runtime_classes_present: bool,
) -> bool {
    feature_enabled && backdrop_env_enabled(env_value) && runtime_classes_present
}

#[cfg(target_os = "macos")]
impl crate::window::shell_hooks::MaterialsHost for macos::Materials {
    fn present_flag(&self) -> std::rc::Rc<std::cell::Cell<PresentFlag>> {
        macos::Materials::present_flag(self)
    }

    fn native(&self) -> bool {
        macos::Materials::native(self)
    }

    fn requires_sync(&self) -> bool {
        macos::Materials::requires_sync(self)
    }

    fn requires_quiet_sync(
        &self,
        draws: &[MaterialDraw],
        scale: f32,
        ignore_live_resize: bool,
    ) -> bool {
        macos::Materials::requires_quiet_sync(self, draws, scale, ignore_live_resize)
    }

    fn note_frame_presented(&mut self, transactional: bool, resizing: bool, launch_waiting: bool) {
        macos::Materials::note_frame_presented(self, transactional, resizing, launch_waiting);
    }

    fn reset_tx_flush(&mut self) {
        macos::Materials::reset_tx_flush(self);
    }

    fn flush_pending_turn_transaction(&mut self) {
        macos::Materials::flush_pending_turn_transaction(self);
    }

    fn presents_with_transaction(&self) -> bool {
        macos::Materials::presents_with_transaction(self)
    }

    fn presents_plainly(&self) -> bool {
        macos::Materials::presents_plainly(self)
    }

    fn set_moving(&mut self, surface: &rune_gpu::Surface<'_>, on: bool) {
        macos::Materials::set_moving(self, surface, on);
    }

    fn set_launch(&mut self, surface: &rune_gpu::Surface<'_>, on: bool) {
        macos::Materials::set_launch(self, surface, on);
    }

    fn set_live(&mut self, window: &winit::window::Window, surface: &rune_gpu::Surface<'_>, on: bool) {
        macos::Materials::set_live(self, window, surface, on);
    }

    fn set_sync_resize(&mut self, surface: Option<&rune_gpu::Surface<'_>>, on: bool) {
        macos::Materials::set_sync_resize(self, surface, on);
    }

    fn update_cpu(
        &mut self,
        transparent: bool,
        found: bool,
        window: &winit::window::Window,
        layer: &rune_objc::Retained<rune_objc::AnyObject>,
    ) -> bool {
        macos::Materials::update_cpu(self, transparent, found, window, layer)
    }

    fn update(
        &mut self,
        transparent: bool,
        found: bool,
        window: &winit::window::Window,
        surface: &rune_gpu::Surface<'_>,
    ) -> bool {
        macos::Materials::update(self, transparent, found, window, surface)
    }

    fn update_draws(
        &mut self,
        transparent: bool,
        draws: &[MaterialDraw],
        scale: f32,
        window: &winit::window::Window,
        surface: &rune_gpu::Surface<'_>,
    ) -> bool {
        macos::Materials::update_draws(self, transparent, draws, scale, window, surface)
    }

    fn present(&mut self, draws: &[MaterialDraw], scale: f32, present: &mut dyn FnMut()) {
        macos::Materials::present(self, draws, scale, present);
    }
}
