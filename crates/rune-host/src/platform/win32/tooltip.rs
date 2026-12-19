//! Lazy owned layered popup `HWND` presenting `El::help` tooltips above native child `HWND`s
//! (such as embedded WebView2 surfaces) on Windows.
//!
//! When a window hosts no child `HWND`s, tooltips stay on the existing inline swapchain path with
//! zero popup allocations (no `HWND`/DIB). When child `HWND`s are present, the tooltip instance slice
//! is rasterized through `CpuPainter` into a small top-down 32-bpp premultiplied BGRA `Dib` and
//! presented via `UpdateLayeredWindowIndirect` (`ULW_ALPHA`, `AC_SRC_OVER` + `AC_SRC_ALPHA`) on an
//! owned `WS_POPUP` window (`WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE |
//! WS_EX_TOOLWINDOW`, intentionally without `WS_EX_TOPMOST` so it stays strictly in its owner's
//! z-order band). `SetLayeredWindowAttributes` is never called.

#[cfg(target_os = "windows")]
use std::cell::Cell;
use std::hash::Hasher as _;
#[cfg(target_os = "windows")]
use std::sync::OnceLock;

use rune_paint::Instance;

#[cfg(target_os = "windows")]
use super::layered::{self, LayeredPresenter, RealLayeredSeam};
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
use crate::platform::win32_layered as layered;

#[cfg(target_os = "windows")]
use crate::render::cpu_boot::{CpuPainter, Scene, Target};
#[cfg(target_os = "windows")]
use crate::runtime::RuntimeCore;

#[cfg(target_os = "windows")]
use rune_win32::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
#[cfg(target_os = "windows")]
use rune_win32::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
    MonitorFromWindow,
};
#[cfg(target_os = "windows")]
use rune_win32::Win32::System::LibraryLoader::GetModuleHandleW;
#[cfg(target_os = "windows")]
use rune_win32::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GW_CHILD, GetWindow, GetWindowDisplayAffinity,
    HTTRANSPARENT, MA_NOACTIVATE, RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, ShowWindow, WDA_NONE, WM_MOUSEACTIVATE, WM_NCHITTEST,
    WNDCLASSEXW, WS_POPUP,
};

/// Extended window styles for the owned floating tooltip popup (`WS_EX_TOPMOST` and
/// `WS_EX_NOREDIRECTIONBITMAP` are intentionally omitted).
#[doc(hidden)]
pub const TOOLTIP_EX_STYLE: u32 = layered::WS_EX_LAYERED
    | layered::WS_EX_TRANSPARENT
    | layered::WS_EX_NOACTIVATE
    | layered::WS_EX_TOOLWINDOW;

#[cfg(target_os = "windows")]
const _: () = {
    use rune_win32::Win32::UI::WindowsAndMessaging as wm;
    assert!(
        TOOLTIP_EX_STYLE
            == wm::WS_EX_LAYERED
                | wm::WS_EX_TRANSPARENT
                | wm::WS_EX_NOACTIVATE
                | wm::WS_EX_TOOLWINDOW
    );
};

/// Presentation route chosen for an active/leaving tooltip on Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum TooltipRoute {
    /// Leave the tooltip slice inside the window's main swapchain / CPU pass unchanged.
    Inline,
    /// Present the tooltip slice through the lazy owned layered popup `HWND`.
    LayeredPopup,
}

/// Decides whether Windows routes `El::help` tooltips to the owned layered popup `HWND`.
#[inline]
#[doc(hidden)]
pub const fn tooltip_route(has_child_hwnds: bool, has_cpu_painter: bool) -> TooltipRoute {
    if has_child_hwnds && has_cpu_painter {
        TooltipRoute::LayeredPopup
    } else {
        TooltipRoute::Inline
    }
}

/// Action to take on `RuntimeCore`'s tooltip instance slice after gating and popup presentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum TooltipSliceAction {
    /// Keep inline swapchain instances untouched (no popup present, or no child `HWND`s).
    KeepInline,
    /// Omit `[start, end)` from the main swapchain because the layered popup presented it.
    OmitFromSwapchain(usize, usize),
    /// Restore previously detached instances back into `RuntimeCore::instances` and redraw inline.
    RestoreInline,
}

/// Pure gating helper determining how the host updates `RuntimeCore`'s tooltip instance slice.
#[inline]
#[doc(hidden)]
pub const fn tooltip_slice_gate(
    has_child_hwnds: bool,
    has_cpu_painter: bool,
    range: (usize, usize),
    has_detached: bool,
    popup_presented: bool,
) -> TooltipSliceAction {
    if matches!(tooltip_route(has_child_hwnds, has_cpu_painter), TooltipRoute::LayeredPopup)
        && popup_presented
    {
        if range.0 < range.1 {
            TooltipSliceAction::OmitFromSwapchain(range.0, range.1)
        } else {
            TooltipSliceAction::KeepInline
        }
    } else if has_detached {
        TooltipSliceAction::RestoreInline
    } else {
        TooltipSliceAction::KeepInline
    }
}

/// Tracks confirmed `WDA_EXCLUDEFROMCAPTURE` state on the tooltip popup `HWND`.
///
/// Failed `SetWindowDisplayAffinity` calls are never cached. Around `UpdateLayeredWindowIndirect`,
/// call [`Self::enable_before_present`] (`false -> true`, fail closed) before submitting pixels and
/// [`Self::clear_after_present`] (`true -> false`) only after replacement pixels succeed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct CaptureExclusion { applied: bool }

impl CaptureExclusion {
    /// Whether `WDA_EXCLUDEFROMCAPTURE` is currently confirmed applied to the popup `HWND`.
    #[inline] #[doc(hidden)]
    pub const fn is_applied(self) -> bool { self.applied }

    /// Whether a deferred clear (`true -> false`) is pending for this state.
    #[inline] #[doc(hidden)]
    pub const fn needs_clear(self, owner_excluded: bool, tooltip_secure: bool) -> bool {
        self.applied && !(owner_excluded || tooltip_secure)
    }

    /// Reconciles cached affinity against `owner_excluded || tooltip_secure`.
    /// Returns `false` (fail closed) when exclusion is required and `apply(true)` fails.
    #[inline] #[doc(hidden)]
    pub fn sync(&mut self, owner_excluded: bool, tooltip_secure: bool, apply: impl FnOnce(bool) -> bool) -> bool {
        let required = owner_excluded || tooltip_secure;
        if self.applied == required { return true; }
        if apply(required) { self.applied = required; true } else { !required }
    }

    /// Enables `WDA_EXCLUDEFROMCAPTURE` before presenting (`false -> true`); defers clears.
    #[inline] #[doc(hidden)]
    pub fn enable_before_present(&mut self, owner_excluded: bool, tooltip_secure: bool, apply: impl FnOnce(bool) -> bool) -> bool {
        if !(owner_excluded || tooltip_secure) { return true; }
        self.sync(owner_excluded, tooltip_secure, apply)
    }

    /// Clears `WDA_EXCLUDEFROMCAPTURE` (`true -> false`) strictly after replacement pixels present.
    #[inline] #[doc(hidden)]
    pub fn clear_after_present(&mut self, owner_excluded: bool, tooltip_secure: bool, apply: impl FnOnce(bool) -> bool) {
        if self.needs_clear(owner_excluded, tooltip_secure) && apply(false) { self.applied = false; }
    }
}

/// Integer physical-pixel client-space origin and bounded DIB dimensions for a tooltip popup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct PopupBounds {
    /// Top-left corner in owner-window client physical pixels (may be negative for shadow bleed).
    pub client_origin: (i32, i32),
    /// Width and height in physical pixels, clamped to `1..=MAX_LAYERED_DIM` and `MAX_LAYERED_BYTES`.
    pub size: (u32, u32),
}

/// Converts device-pixel instance bounds `[x0, y0, x1, y1]` into integer [`PopupBounds`],
/// returning `None` for empty or non-finite rectangles.
#[doc(hidden)]
pub fn popup_bounds_from_px(bounds_px: [f32; 4]) -> Option<PopupBounds> {
    if !bounds_px.iter().all(|v| v.is_finite())
        || bounds_px[2] <= bounds_px[0]
        || bounds_px[3] <= bounds_px[1]
    {
        return None;
    }
    let x0 = f64::from(bounds_px[0]).floor();
    let y0 = f64::from(bounds_px[1]).floor();
    let x1 = f64::from(bounds_px[2]).ceil();
    let y1 = f64::from(bounds_px[3]).ceil();
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let max_dim = f64::from(layered::MAX_LAYERED_DIM);
    let w_f = (x1 - x0).clamp(1.0, max_dim) as f32;
    let h_f = (y1 - y0).clamp(1.0, max_dim) as f32;
    let size = layered::bounded_layered_size((w_f, h_f), 1.0);
    let origin_x = x0.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    let origin_y = y0.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    Some(PopupBounds { client_origin: (origin_x, origin_y), size })
}

/// Converts `bounds` relative to `client_screen_origin` (from `ClientToScreen`) into physical
/// desktop coordinates, clamped inside `work_area` (`[left, top, right, bottom]`) when provided.
#[doc(hidden)]
pub fn clamp_popup_to_work_area(
    client_screen_origin: (i32, i32),
    bounds: PopupBounds,
    work_area: Option<[i32; 4]>,
) -> (i32, i32) {
    let raw_x = client_screen_origin.0.saturating_add(bounds.client_origin.0);
    let raw_y = client_screen_origin.1.saturating_add(bounds.client_origin.1);
    let Some([left, top, right, bottom]) = work_area else {
        return (raw_x, raw_y);
    };
    if right <= left || bottom <= top {
        return (raw_x, raw_y);
    }
    let w = bounds.size.0.min(i32::MAX as u32) as i32;
    let h = bounds.size.1.min(i32::MAX as u32) as i32;
    let max_x = right.saturating_sub(w).max(left);
    let max_y = bottom.saturating_sub(h).max(top);
    (raw_x.clamp(left, max_x), raw_y.clamp(top, max_y))
}

/// Converts one straight-alpha RGBA8 pixel into rounded premultiplied BGRA8 for a 32-bpp Win32
/// layered DIB section (`AC_SRC_OVER` + `AC_SRC_ALPHA`).
#[inline]
#[doc(hidden)]
pub const fn premultiply_bgra_pixel(r: u8, g: u8, b: u8, a: u8) -> [u8; 4] {
    let alpha = a as u16;
    let pb = ((b as u16 * alpha + 127) / 255) as u8;
    let pg = ((g as u16 * alpha + 127) / 255) as u8;
    let pr = ((r as u16 * alpha + 127) / 255) as u8;
    [pb, pg, pr, a]
}

/// Enforces Win32's `AC_SRC_ALPHA` invariant (`B, G, R <= A`) across the visible `size` region of
/// a strided 32-bpp BGRA8 buffer so `UpdateLayeredWindowIndirect` never produces additive brightening.
#[doc(hidden)]
pub fn clamp_premultiplied_bgra(pixels: &mut [u8], size: (u32, u32), stride: usize) {
    let Some(row_bytes) = (size.0 as usize).checked_mul(4) else {
        return;
    };
    if row_bytes == 0 || size.1 == 0 || stride < row_bytes {
        return;
    }
    let rows = (size.1 as usize).min(pixels.len() / stride);
    for row in pixels.chunks_exact_mut(stride).take(rows) {
        for px in row[..row_bytes].chunks_exact_mut(4) {
            let a = px[3];
            if px[0] > a {
                px[0] = a;
            }
            if px[1] > a {
                px[1] = a;
            }
            if px[2] > a {
                px[2] = a;
            }
        }
    }
}

/// Copies `src` into `out` (reusing capacity) and shifts every geometry point by `-origin`.
#[doc(hidden)]
pub fn translate_instances_into(src: &[Instance], origin: (i32, i32), out: &mut Vec<Instance>) {
    out.clear();
    out.extend_from_slice(src);
    let (dx, dy) = (-(origin.0 as f32), -(origin.1 as f32));
    if dx != 0.0 || dy != 0.0 {
        for inst in out.iter_mut() {
            inst.translate(dx, dy);
        }
    }
}

/// Content hash over the untranslated tooltip instance bytes and popup client-space geometry.
#[doc(hidden)]
pub fn tooltip_instances_hash(instances: &[Instance], bounds: PopupBounds) -> u64 {
    let mut h = rune_motion::Fx::default();
    h.write_usize(instances.len());
    h.write_i32(bounds.client_origin.0);
    h.write_i32(bounds.client_origin.1);
    h.write_u32(bounds.size.0);
    h.write_u32(bounds.size.1);
    h.write(bytemuck::cast_slice::<Instance, u8>(instances));
    h.finish()
}

/// Returns `true` when `window` currently owns at least one Win32 `WS_CHILD` window (`GW_CHILD`).
/// Owned top-level `WS_POPUP` windows (including this tooltip) are never returned by `GW_CHILD`.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[doc(hidden)]
pub fn has_child_hwnds(window: &winit::window::Window) -> bool {
    let Some(hwnd) = super::hwnd(window) else {
        return false;
    };
    // SAFETY: `hwnd` is a live window on this thread; `GetWindow(_, GW_CHILD)` is a read-only query.
    unsafe { !GetWindow(hwnd, GW_CHILD).is_null() }
}

/// Returns `true` when `owner` currently reports a non-`WDA_NONE` display affinity.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn owner_capture_excluded(owner: HWND) -> bool {
    let mut affinity = WDA_NONE;
    // SAFETY: `owner` is a live window on this thread and `affinity` is a valid local
    // out-parameter.
    unsafe { GetWindowDisplayAffinity(owner, &mut affinity) != 0 && affinity != WDA_NONE }
}

/// Lazy per-window owner of the Win32 layered popup `HWND` used for `El::help` tooltips above
/// hosted child `HWND`s. Stays `None` (zero Win32 resources) until needed.
#[cfg(target_os = "windows")]
#[derive(Default)]
#[doc(hidden)]
pub struct HelpTooltip {
    inner: Option<Box<HelpTooltipInner>>,
    owner_excluded: bool,
}

#[cfg(target_os = "windows")]
struct HelpTooltipInner {
    owner: HWND,
    hwnd: HWND,
    visible: Cell<bool>,
    capture_exclusion: CaptureExclusion,
    presented_secure: bool,
    client_bounds: Option<PopupBounds>,
    last_dst: Option<(i32, i32)>,
    last_sig: Option<u64>,
    painter: CpuPainter,
    presenter: LayeredPresenter<RealLayeredSeam>,
    translated: Vec<Instance>,
    failed: bool,
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
impl Drop for HelpTooltipInner {
    fn drop(&mut self) {
        self.presenter.release_surface();
        let hwnd = self.hwnd;
        self.hwnd = std::ptr::null_mut();
        if super::is_live_hwnd(hwnd) {
            if self.visible.replace(false) {
                hide_popup_hwnd(hwnd);
            }
            // SAFETY: `hwnd` is a live popup exclusively owned by `self` on the UI thread.
            unsafe {
                DestroyWindow(hwnd);
            }
        }
    }
}

#[cfg(target_os = "windows")]
impl HelpTooltip {
    /// Creates an uninitialized tooltip slot pre-seeded with the owner's capture-exclusion flag.
    #[inline]
    #[doc(hidden)]
    pub const fn with_owner_excluded(owner_excluded: bool) -> Self { Self { inner: None, owner_excluded } }

    /// Whether the lazy tooltip popup slot has ever been initialized for this window.
    #[inline]
    #[doc(hidden)]
    pub fn is_initialized(&self) -> bool {
        self.inner.is_some()
    }

    /// Mirrors a runtime `exclude_from_capture` toggle onto any live tooltip popup `HWND`.
    ///
    /// If enabling exclusion fails, hides the popup immediately (fail closed) and restores any
    /// detached tooltip instances into `rt.instances`; returns `true` when restored.
    #[doc(hidden)]
    pub fn set_owner_excluded(
        &mut self,
        owner_window: &winit::window::Window,
        rt: &mut RuntimeCore,
        owner_excluded: bool,
    ) -> bool {
        self.owner_excluded = owner_excluded;
        let ok = {
            let Some(inner) = self.inner.as_deref_mut() else { return false };
            if !super::is_live_hwnd(inner.hwnd) { return false; }
            let effective = owner_excluded || super::hwnd(owner_window).is_some_and(owner_capture_excluded);
            let hwnd = inner.hwnd;
            let tooltip_secure = rt.help_instances_are_secure() || inner.presented_secure;
            inner.capture_exclusion.sync(effective, tooltip_secure, |ex| {
                super::set_hwnd_exclude_from_capture(hwnd, ex)
            })
        };
        if ok { return false; }
        self.hide();
        rt.restore_detached_help_instances()
    }

    /// Synchronizes the floating tooltip popup with `rt`'s active/leaving tooltip slice.
    ///
    /// Returns `true` when previously detached tooltip instances were restored into `rt.instances`
    /// so the caller should request a redraw for inline presentation.
    #[doc(hidden)]
    pub fn sync_window(
        &mut self,
        owner_window: &winit::window::Window,
        rt: &mut RuntimeCore,
        has_child_hwnds: bool,
        visible_owner: bool,
    ) -> bool {
        if !rt.has_visible_help() || rt.help_instances().is_empty() || !visible_owner {
            self.hide();
            return false;
        }
        let has_cpu = cfg!(feature = "cpu-boot");
        let presented = if tooltip_route(has_child_hwnds, has_cpu) == TooltipRoute::LayeredPopup
            && let Some(bounds) = rt.help_instances_bounds_px().and_then(popup_bounds_from_px)
            && let Some(owner) = super::hwnd(owner_window)
            && let Some(client_screen) = client_to_screen_origin(owner)
        {
            let work = monitor_work_area_for(owner, client_screen, bounds);
            let dst = clamp_popup_to_work_area(client_screen, bounds, work);
            let owner_excluded = self.owner_excluded || owner_capture_excluded(owner);
            let tooltip_secure = rt.help_instances_are_secure();
            self.ensure_inner(owner).is_some_and(|inner| {
                inner.sync_inner(rt, bounds, dst, owner_excluded, tooltip_secure)
            })
        } else {
            false
        };
        let range = rt.help_instance_range();
        let has_detached = range.is_empty() && !rt.help_instances().is_empty();
        match tooltip_slice_gate(has_child_hwnds, has_cpu, (range.start, range.end), has_detached, presented) {
            TooltipSliceAction::OmitFromSwapchain(_, _) => {
                rt.detach_help_instances();
                false
            }
            TooltipSliceAction::KeepInline if presented => false,
            TooltipSliceAction::KeepInline => {
                self.hide();
                false
            }
            TooltipSliceAction::RestoreInline => {
                self.hide();
                rt.restore_detached_help_instances()
            }
        }
    }

    /// Repositions a currently visible popup in screen space when the owner window moves.
    #[doc(hidden)]
    pub fn reposition(&mut self, owner_window: &winit::window::Window) {
        let Some(inner) = self.inner.as_deref_mut() else {
            return;
        };
        if !inner.visible.get() || !super::is_live_hwnd(inner.hwnd) {
            return;
        }
        let Some(bounds) = inner.client_bounds else {
            return;
        };
        let Some(owner) = super::hwnd(owner_window) else {
            return;
        };
        let Some(client_screen) = client_to_screen_origin(owner) else {
            return;
        };
        let work = monitor_work_area_for(owner, client_screen, bounds);
        let dst = clamp_popup_to_work_area(client_screen, bounds, work);
        if inner.last_dst != Some(dst) && move_popup_hwnd(inner.hwnd, dst) {
            inner.last_dst = Some(dst);
        }
    }

    /// Marks the next present for a full-window repaint (for example after a DPI scale change).
    #[doc(hidden)]
    pub fn invalidate_full(&mut self) {
        if let Some(inner) = self.inner.as_deref_mut() {
            inner.presenter.invalidate_full();
            inner.last_sig = None;
        }
    }

    /// Immediately hides the popup `HWND` from a shared `&Win` reference (used by `Win::hide`).
    #[doc(hidden)]
    pub fn hide_window(&self) {
        if let Some(inner) = self.inner.as_deref()
            && inner.visible.replace(false)
            && super::is_live_hwnd(inner.hwnd)
        {
            hide_popup_hwnd(inner.hwnd);
        }
    }

    /// Hides the popup `HWND`, releases its backing DIB/DC, and resets retained painter state.
    #[doc(hidden)]
    pub fn hide(&mut self) {
        if let Some(inner) = self.inner.as_deref_mut() {
            if inner.visible.replace(false) && super::is_live_hwnd(inner.hwnd) {
                hide_popup_hwnd(inner.hwnd);
            }
            inner.presenter.release_surface();
            inner.painter.forget();
            inner.client_bounds = None;
            inner.last_dst = None;
            inner.last_sig = None;
        }
    }

    /// Destroys the popup `HWND` and releases all GDI/DIB and CPU-painter resources immediately.
    #[doc(hidden)]
    pub fn destroy(&mut self) {
        self.inner = None;
    }

    fn ensure_inner(&mut self, owner: HWND) -> Option<&mut HelpTooltipInner> {
        let recreate = match self.inner.as_deref() {
            Some(inner) if inner.failed => return None,
            Some(inner) => inner.owner != owner || !super::is_live_hwnd(inner.hwnd),
            None => true,
        };
        if recreate {
            self.inner = None;
            let hwnd = create_tooltip_hwnd(owner);
            let failed = hwnd.is_null();
            self.inner = Some(Box::new(HelpTooltipInner {
                owner,
                hwnd,
                visible: Cell::new(false),
                capture_exclusion: CaptureExclusion::default(),
                presented_secure: false,
                client_bounds: None,
                last_dst: None,
                last_sig: None,
                painter: CpuPainter::new(1),
                presenter: LayeredPresenter::new(RealLayeredSeam),
                translated: Vec::new(),
                failed,
            }));
            if failed {
                return None;
            }
        }
        self.inner.as_deref_mut()
    }
}

#[cfg(target_os = "windows")]
impl HelpTooltipInner {
    fn sync_inner(
        &mut self,
        rt: &mut RuntimeCore,
        bounds: PopupBounds,
        dst: (i32, i32),
        owner_excluded: bool,
        tooltip_secure: bool,
    ) -> bool {
        let hwnd = self.hwnd;
        if !self.capture_exclusion.enable_before_present(owner_excluded, tooltip_secure, |ex| {
            super::set_hwnd_exclude_from_capture(hwnd, ex)
        }) {
            return false;
        }
        let clearing = self.capture_exclusion.needs_clear(owner_excluded, tooltip_secure);
        if !clearing
            && self.visible.get()
            && self.presenter.has_presented()
            && !rt.text.atlas.has_pending_fills()
            && self.last_sig == Some(frame_signature(rt, bounds))
        {
            self.presented_secure |= tooltip_secure;
            if self.last_dst != Some(dst) && move_popup_hwnd(self.hwnd, dst) { self.last_dst = Some(dst); }
            return true;
        }
        self.painter.fill_masks(&mut rt.text.atlas);
        let sig = frame_signature(rt, bounds);
        translate_instances_into(rt.help_instances(), bounds.client_origin, &mut self.translated);
        let painted = {
            let Ok((pixels, stride, reallocated)) = self.presenter.ensure_surface(bounds.size) else {
                return false;
            };
            if reallocated || self.client_bounds != Some(bounds) || clearing { self.painter.forget(); }
            let scene = Scene::new(&self.translated, &rt.text.atlas, &rt.images, bounds.size, [0.0; 4])
                .lcd(false)
                .srgb_blend(rt.srgb_blend())
                .fade_stops(rt.fade_stops())
                .backdrop_filters(rt.backdrop_filters())
                .native_surfaces(false)
                .compositor(false)
                .font_smoothing(rt.font_smoothing());
            let mut target = Target::with_stride(pixels, bounds.size.0, bounds.size.1, stride);
            let res = match self.painter.paint(&scene, &mut target) {
                Ok(painted) => Ok(painted),
                Err(why) if why.is_degradable() => {
                    let degraded = scene.degraded(true);
                    self.painter.paint(&degraded, &mut target)
                }
                Err(why) => Err(why),
            };
            let Ok(painted) = res else {
                return false;
            };
            clamp_premultiplied_bgra(pixels, bounds.size, stride);
            painted
        };
        if clearing || self.last_dst != Some(dst) || !self.visible.get() || self.client_bounds != Some(bounds) {
            self.presenter.invalidate_full();
        }
        let hwnd_raw = self.hwnd.addr() as isize;
        let Ok(updated) = self.presenter.present_frame(hwnd_raw, dst, bounds.size, 255, &painted.rects) else {
            return false;
        };
        if updated {
            self.presented_secure = tooltip_secure;
            self.capture_exclusion.clear_after_present(owner_excluded, tooltip_secure, |ex| {
                super::set_hwnd_exclude_from_capture(hwnd, ex)
            });
        } else {
            self.presented_secure |= tooltip_secure;
        }
        self.last_sig = Some(sig);
        self.client_bounds = Some(bounds);
        self.last_dst = Some(dst);
        if !self.visible.get() && self.presenter.has_presented() {
            show_popup_no_activate(self.hwnd);
            self.visible.set(true);
        }
        true
    }
}

#[cfg(target_os = "windows")]
fn frame_signature(rt: &RuntimeCore, bounds: PopupBounds) -> u64 {
    let mut h = rune_motion::Fx::default();
    h.write_u64(tooltip_instances_hash(rt.help_instances(), bounds));
    h.write_u64(rt.text.atlas.resets());
    h.write_u64(rt.text.atlas.clock());
    h.write_u8(u8::from(rt.srgb_blend()));
    h.write_u8(u8::from(rt.help_instances_are_secure()));
    let stops = rt.fade_stops();
    h.write_u32(stops[0].to_bits());
    h.write_u32(stops[1].to_bits());
    h.write_u64(rt.images.copies);
    h.finish()
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
unsafe extern "system" fn tooltip_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        // SAFETY: forwards unhandled messages for this thread's tooltip popup to Win32.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn ensure_tooltip_class() -> Option<*const u16> {
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    let class_name = rune_win32::core::w!("RuneHelpTooltip");
    let ok = *REGISTERED.get_or_init(|| {
        // SAFETY: `WNDCLASSEXW` is zero-initialized with `cbSize` set and uses static
        // `tooltip_wnd_proc`; `GetModuleHandleW(null)` returns this process's module handle.
        unsafe {
            let hinstance = GetModuleHandleW(std::ptr::null());
            let mut wc: WNDCLASSEXW = std::mem::zeroed();
            wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
            wc.lpfnWndProc = Some(tooltip_wnd_proc);
            wc.hInstance = hinstance;
            wc.lpszClassName = class_name;
            RegisterClassExW(&wc) != 0 || GetLastError() == ERROR_CLASS_ALREADY_EXISTS
        }
    });
    ok.then_some(class_name)
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn create_tooltip_hwnd(owner: HWND) -> HWND {
    let Some(class_name) = ensure_tooltip_class() else {
        return std::ptr::null_mut();
    };
    // SAFETY: creates a hidden, non-activating owned `WS_POPUP` layered window on the current UI
    // thread using the registered class above; passing `owner` with `WS_POPUP` sets `GW_OWNER`.
    unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());
        CreateWindowExW(
            TOOLTIP_EX_STYLE,
            class_name,
            std::ptr::null(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            owner,
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        )
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn client_to_screen_origin(owner: HWND) -> Option<(i32, i32)> {
    let mut pt = POINT { x: 0, y: 0 };
    // SAFETY: `owner` is a live window on this thread and `pt` is a valid local out-parameter.
    unsafe { (ClientToScreen(owner, &mut pt) != 0).then_some((pt.x, pt.y)) }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn monitor_work_area_for(
    owner: HWND,
    client_screen: (i32, i32),
    bounds: PopupBounds,
) -> Option<[i32; 4]> {
    let left = client_screen.0.saturating_add(bounds.client_origin.0);
    let top = client_screen.1.saturating_add(bounds.client_origin.1);
    let rect = RECT {
        left,
        top,
        right: left.saturating_add(bounds.size.0.min(i32::MAX as u32) as i32),
        bottom: top.saturating_add(bounds.size.1.min(i32::MAX as u32) as i32),
    };
    // SAFETY: read-only monitor queries with a valid local `RECT` / live `HWND` and initialized
    // `MONITORINFO::cbSize`.
    unsafe {
        let mut monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST);
        if monitor.is_null() {
            monitor = MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST);
        }
        if monitor.is_null() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        (GetMonitorInfoW(monitor, &mut info) != 0).then_some([
            info.rcWork.left,
            info.rcWork.top,
            info.rcWork.right,
            info.rcWork.bottom,
        ])
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn move_popup_hwnd(hwnd: HWND, dst: (i32, i32)) -> bool {
    // SAFETY: `hwnd` is a live popup owned by this thread; flags move without resizing, activating,
    // or altering z-order.
    unsafe {
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            dst.0,
            dst.1,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        ) != 0
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn show_popup_no_activate(hwnd: HWND) {
    // SAFETY: `hwnd` is a live popup owned by this thread; `SW_SHOWNOACTIVATE` never steals focus.
    unsafe {
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn hide_popup_hwnd(hwnd: HWND) {
    // SAFETY: `hwnd` is a live popup owned by this thread.
    unsafe {
        ShowWindow(hwnd, SW_HIDE);
    }
}

#[cfg(test)]
#[path = "tooltip_tests.rs"]
mod tests;
