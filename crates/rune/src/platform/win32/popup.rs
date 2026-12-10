//! Native Windows (`WS_POPUP` + DX12 / DirectComposition) backend for [`crate::popup::PopupHost`].
//!
//! Renders out-of-window borderless floating popups reusing Rune's live shared GPU device with:
//! - Explicit lifecycle state machine (`Closed -> Opening -> Open -> Closing(AwaitingSurfaceDrop)
//!   -> Closing(AwaitingHwndDestroy) -> Closed`) guaranteeing DX12 swap chains and DirectComposition
//!   targets always drop strictly before `DestroyWindow(hwnd)`.
//! - Zero focus or activation steal (`WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`, `SW_SHOWNOACTIVATE`,
//!   `WM_MOUSEACTIVATE => MA_NOACTIVATE`), owned by the parent `HWND` so z-order stays above the
//!   parent without floating above unrelated applications.
//! - Per-monitor DPI scaling (`GetDpiForWindow` + `WM_DPICHANGED`) and monitor work-area
//!   flip/slide/resize clamping (`MonitorFromPoint` / `GetMonitorInfoW`).
//! - Full interactive pointer hover/move/click/wheel, grabbed keyboard navigation, Escape, outside
//!   click, and parent move/minimize/deactivate/close teardown parity with Wayland.

pub(crate) mod geometry;
#[cfg(target_os = "windows")]
mod input;
pub(crate) mod machine;
#[cfg(target_os = "windows")]
mod surface;
#[cfg(target_os = "windows")]
mod window;

#[cfg(all(test, target_os = "windows"))]
#[path = "popup/win32_tests.rs"]
mod win32_tests;

#[cfg(target_os = "windows")]
use std::collections::HashMap;
#[cfg(target_os = "windows")]
use std::rc::Rc;

#[cfg(target_os = "windows")]
use windows_sys::Win32::Foundation::HWND;

#[cfg(target_os = "windows")]
use crate::WindowHandle;
#[cfg(target_os = "windows")]
use crate::platform::win32::{dark_mode, hwnd as window_hwnd};
#[cfg(target_os = "windows")]
use crate::popup::{BackendEvent, BackendOpenRequest, PopupBackend, PresentOutcome};
#[cfg(target_os = "windows")]
use crate::popup::{
    PopupAnchorRect, PopupFallbackReason, PopupId, PopupInputKind, PopupPlacement,
    sanitize_scale_factor,
};
#[cfg(target_os = "windows")]
use crate::runtime::RuntimeCore;

#[cfg(target_os = "windows")]
use self::geometry::{
    MonitorWorkArea, anchor_probe_screen_point, dpi_to_scale, rescale_popup_rect,
    resolve_popup_geometry,
};
#[cfg(target_os = "windows")]
use self::input::{PopupWindowData, Win32Event, Win32EventInbox};
#[cfg(target_os = "windows")]
use self::machine::{
    Win32PopupEffect, Win32PopupEvent, Win32PopupState, resolve_popup_window_chrome, step_lifecycle,
};
#[cfg(target_os = "windows")]
use self::surface::Win32PopupSurface;
#[cfg(target_os = "windows")]
use self::window::{
    ParentSubclassGuard, create_popup_hwnd, destroy_popup_hwnd, hide_popup_hwnd,
    is_hwnd_available_parent, is_hwnd_on_current_thread, is_hwnd_topmost, move_resize_popup_hwnd,
    query_client_origin, query_monitor_work_area, query_window_dpi, reveal_popup_hwnd,
};

#[cfg(target_os = "windows")]
struct Win32PopupEntry {
    // Declared FIRST so even on unwind, `Win32PopupSurface` (DXGI swap chain + DirectComposition
    // `Handover`) drops strictly before `hwnd` teardown.
    surface: Option<Win32PopupSurface>,
    state: Win32PopupState,
    hwnd: HWND,
    parent_popup: Option<PopupId>,
    window_data: Rc<PopupWindowData>,
}

/// Native Win32 [`PopupBackend`] owned by [`crate::popup::PopupHost`] on Windows.
#[cfg(target_os = "windows")]
pub(crate) struct Win32PopupBackend {
    popups: HashMap<PopupId, Win32PopupEntry>,
    creation_order: Vec<PopupId>,
    focused_grab_popup: Option<PopupId>,
    next_configure_serial: u32,
    parent_hwnd: Option<HWND>,
    parent_subclass: Option<ParentSubclassGuard>,
    inbox: Rc<Win32EventInbox>,
    custom_waker: Option<Rc<dyn Fn()>>,
}

#[cfg(target_os = "windows")]
impl Win32PopupBackend {
    pub(crate) fn new() -> Self {
        Self {
            popups: HashMap::new(),
            creation_order: Vec::new(),
            focused_grab_popup: None,
            next_configure_serial: 1,
            parent_hwnd: None,
            parent_subclass: None,
            inbox: Win32EventInbox::new(),
            custom_waker: None,
        }
    }

    fn alloc_configure_serial(&mut self) -> u32 {
        let s = self.next_configure_serial;
        self.next_configure_serial = s.wrapping_add(1).max(1);
        s
    }

    fn effective_waker(&self, parent: Option<&WindowHandle>) -> Option<Rc<dyn Fn()>> {
        if let Some(w) = &self.custom_waker {
            return Some(Rc::clone(w));
        }
        let handle = parent?.clone();
        let waker: Rc<dyn Fn()> = Rc::new(move || handle.wake_app());
        Some(waker)
    }

    fn ensure_parent_subclass(&mut self, parent_hwnd: HWND) {
        if self
            .parent_subclass
            .as_ref()
            .is_some_and(|guard| guard.hwnd() == parent_hwnd)
        {
            return;
        }
        self.parent_subclass = ParentSubclassGuard::install(parent_hwnd, self.inbox.clone());
        self.parent_hwnd = Some(parent_hwnd);
    }

    fn resolve_owner_and_origin(
        &self,
        root_hwnd: HWND,
        parent_popup: Option<PopupId>,
    ) -> Result<(HWND, (i32, i32)), PopupFallbackReason> {
        match parent_popup {
            Some(parent_id) => {
                let entry = self
                    .popups
                    .get(&parent_id)
                    .filter(|e| e.state.is_live())
                    .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
                let origin = entry
                    .state
                    .physical_rect()
                    .map(|r| (r.x, r.y))
                    .or_else(|| query_client_origin(entry.hwnd))
                    .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
                Ok((entry.hwnd, origin))
            }
            None => {
                let origin = query_client_origin(root_hwnd)
                    .ok_or(PopupFallbackReason::ParentNotAvailable)?;
                Ok((root_hwnd, origin))
            }
        }
    }

    fn sync_grab_keyboard_focus(&mut self, target: Option<PopupId>) {
        if self.focused_grab_popup == target {
            return;
        }
        if let Some(prev) = self.focused_grab_popup.take() {
            self.inbox.push(Win32Event::KeyboardFocus {
                id: prev,
                focused: false,
            });
        }
        if let Some(next) = target {
            self.focused_grab_popup = Some(next);
            self.inbox.push(Win32Event::KeyboardFocus {
                id: next,
                focused: true,
            });
        }
        self.inbox.wake();
    }

    fn topmost_open_grabbed(&self) -> Option<PopupId> {
        self.creation_order.iter().copied().rev().find(|id| {
            self.popups
                .get(id)
                .is_some_and(|e| e.state.is_open() && e.state.grab_attached())
        })
    }

    fn teardown_popup(&mut self, id: PopupId, external_destroy: bool) {
        self.inbox.unregister_live_popup(id);
        self.creation_order.retain(|live| *live != id);
        let Some(mut entry) = self.popups.remove(&id) else {
            return;
        };

        let already_destroyed = external_destroy || entry.window_data.is_destroyed();
        let begin = if already_destroyed {
            Win32PopupEvent::ExternalHwndDestroyed
        } else {
            Win32PopupEvent::BeginClose
        };
        let mut need_surface_drop = false;
        for effect in step_lifecycle(&mut entry.state, begin) {
            match effect {
                Win32PopupEffect::HideWindow if !entry.window_data.is_destroyed() => {
                    hide_popup_hwnd(entry.hwnd);
                }
                Win32PopupEffect::DropGpuSurface => need_surface_drop = true,
                _ => {}
            }
        }
        if need_surface_drop {
            if let Some(mut surf) = entry.surface.take() {
                surf.teardown();
            }
            for effect in step_lifecycle(&mut entry.state, Win32PopupEvent::SurfaceDropped) {
                if matches!(effect, Win32PopupEffect::DestroyHwnd) {
                    entry.window_data.mark_closing();
                    if !entry.window_data.is_destroyed() {
                        destroy_popup_hwnd(entry.hwnd);
                    }
                    drop(step_lifecycle(
                        &mut entry.state,
                        Win32PopupEvent::HwndDestroyed,
                    ));
                }
            }
        } else if let Some(mut surf) = entry.surface.take() {
            // Defensive fallback if entry was already mid-closing.
            surf.teardown();
        }

        if self.focused_grab_popup == Some(id) {
            self.focused_grab_popup = None;
            let next_grab = self.topmost_open_grabbed();
            if let Some(next) = next_grab {
                self.sync_grab_keyboard_focus(Some(next));
            }
        }
    }
}

#[cfg(target_os = "windows")]
impl PopupBackend for Win32PopupBackend {
    fn is_supported(&self, parent: Option<&WindowHandle>, _scale_factor: f32) -> bool {
        let Some(window) = parent.and_then(WindowHandle::native_window) else {
            return false;
        };
        let Some(hwnd) = window_hwnd(&window) else {
            return false;
        };
        is_hwnd_on_current_thread(hwnd) && is_hwnd_available_parent(hwnd) && surface::has_live_gpu()
    }

    fn needs_runtime(&self) -> bool {
        true
    }

    fn attach_parent(&mut self, parent: &WindowHandle) {
        self.parent_subclass = None;
        self.parent_hwnd = None;
        let waker = self.effective_waker(Some(parent));
        self.inbox.set_waker(waker);
        if let Some(hwnd) = parent.native_window().and_then(|w| window_hwnd(&w))
            && is_hwnd_on_current_thread(hwnd)
        {
            self.ensure_parent_subclass(hwnd);
        }
    }

    fn release_serial_guard(&mut self) {
        // Keep the parent subclass attached only while the parent HWND is live; on parent close,
        // drop the subclass guard immediately so we never retain a handle to a closing window.
        self.parent_subclass = None;
        self.parent_hwnd = None;
    }

    fn set_waker(&mut self, parent: Option<&WindowHandle>, waker: Option<Rc<dyn Fn()>>) {
        self.custom_waker = waker;
        let effective = self.effective_waker(parent);
        self.inbox.set_waker(effective);
    }

    fn peek_input_serial(
        &self,
        _parent: Option<&WindowHandle>,
    ) -> Option<(u32, u32, PopupInputKind)> {
        self.inbox.latest_press_serial()
    }

    fn latest_input_serial(
        &mut self,
        parent: Option<&WindowHandle>,
    ) -> Option<(u32, u32, PopupInputKind)> {
        if let Some(hwnd) = parent
            .and_then(WindowHandle::native_window)
            .and_then(|w| window_hwnd(&w))
            && is_hwnd_on_current_thread(hwnd)
        {
            self.ensure_parent_subclass(hwnd);
        }
        self.inbox.latest_press_serial()
    }

    #[allow(unsafe_code)]
    fn open(
        &mut self,
        parent: Option<&WindowHandle>,
        req: BackendOpenRequest<'_>,
    ) -> Result<bool, PopupFallbackReason> {
        let handle = parent.ok_or(PopupFallbackReason::ParentNotAvailable)?;
        let window = handle
            .native_window()
            .ok_or(PopupFallbackReason::ParentNotAvailable)?;
        let root_hwnd = window_hwnd(&window).ok_or(PopupFallbackReason::ParentNotAvailable)?;
        if !is_hwnd_on_current_thread(root_hwnd) {
            return Err(PopupFallbackReason::OffUiThread);
        }
        if !is_hwnd_available_parent(root_hwnd) {
            return Err(PopupFallbackReason::ParentNotAvailable);
        }
        if !surface::has_live_gpu() {
            return Err(PopupFallbackReason::NoSurfaceRenderer);
        }

        self.ensure_parent_subclass(root_hwnd);
        let waker = self.effective_waker(Some(handle));
        self.inbox.set_waker(waker);

        let (owner_hwnd, parent_origin) =
            self.resolve_owner_and_origin(root_hwnd, req.parent_popup)?;
        let scale = dpi_to_scale(query_window_dpi(owner_hwnd), req.scale_factor);
        let probe = anchor_probe_screen_point(parent_origin, req.placement.anchor_rect(), scale);
        let work_area =
            query_monitor_work_area(owner_hwnd, probe).unwrap_or(MonitorWorkArea::new(0, 0, 0, 0));
        let resolved = resolve_popup_geometry(
            req.placement,
            parent_origin,
            work_area,
            scale,
            surface::live_max_texture_dim(),
        );

        let use_dcomp = surface::prefers_direct_composition();
        let chrome = resolve_popup_window_chrome(
            dark_mode::windows_build(),
            use_dcomp,
            is_hwnd_topmost(owner_hwnd),
            req.passive,
        );
        let window_data = PopupWindowData::new(
            req.id,
            req.passive,
            resolved.scale_factor,
            self.inbox.clone(),
        );
        let hwnd = create_popup_hwnd(
            owner_hwnd,
            resolved.physical_rect,
            chrome,
            window_data.clone(),
        )
        .ok_or(PopupFallbackReason::BackendError)?;

        // SAFETY: `hwnd` is our freshly created live UI-thread window and `Win32PopupSurface` is
        // always torn down in `teardown_popup` strictly before `destroy_popup_hwnd(hwnd)`.
        let gpu_surface = match unsafe { Win32PopupSurface::try_create(hwnd, use_dcomp) } {
            Ok(surf) => surf,
            Err(reason) => {
                window_data.mark_closing();
                destroy_popup_hwnd(hwnd);
                return Err(reason);
            }
        };

        let grab_attached = req.grab.is_some();
        let configure_serial = self.alloc_configure_serial();
        let mut state = Win32PopupState::Closed;
        let effects = step_lifecycle(
            &mut state,
            Win32PopupEvent::BeginOpen {
                physical_rect: resolved.physical_rect,
                logical_rect: resolved.logical_rect,
                scale_factor: resolved.scale_factor,
                configure_serial,
                grab_attached,
            },
        );

        self.popups.insert(
            req.id,
            Win32PopupEntry {
                surface: Some(gpu_surface),
                state,
                hwnd,
                parent_popup: req.parent_popup,
                window_data,
            },
        );
        self.creation_order.push(req.id);
        self.inbox
            .register_live_popup(req.id, grab_attached, req.dismiss_on_escape);

        for effect in effects {
            if let Win32PopupEffect::EmitConfigured { rect, serial } = effect {
                self.inbox.push(Win32Event::PreferredScale {
                    id: req.id,
                    scale_factor: resolved.scale_factor,
                });
                self.inbox.push_and_wake(Win32Event::Configured {
                    id: req.id,
                    serial,
                    rect,
                });
            }
        }

        Ok(grab_attached)
    }

    fn commit_configured(
        &mut self,
        id: PopupId,
        serial: u32,
        rect: PopupAnchorRect,
        scale_factor: f32,
        rt: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        let rt = rt.ok_or(PopupFallbackReason::NoSurfaceRenderer)?;
        let scale = sanitize_scale_factor(scale_factor);
        let phys_w = (rect.width().max(1.0) * scale).round().max(1.0) as u32;
        let phys_h = (rect.height().max(1.0) * scale).round().max(1.0) as u32;

        let (outcome, revealed_grab) = {
            let entry = self
                .popups
                .get_mut(&id)
                .filter(|e| e.state.is_live())
                .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
            if entry.window_data.is_destroyed() {
                return Err(PopupFallbackReason::SurfaceCreationFailed);
            }
            entry.window_data.set_scale(scale);
            for effect in step_lifecycle(
                &mut entry.state,
                Win32PopupEvent::SyncPhysicalSize {
                    width: phys_w,
                    height: phys_h,
                },
            ) {
                if let Win32PopupEffect::MoveResizeNoActivate { rect } = effect {
                    move_resize_popup_hwnd(entry.hwnd, rect);
                }
            }
            let surf = entry
                .surface
                .as_mut()
                .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
            let outcome = surf.configure_and_present((phys_w, phys_h), rt)?;
            let mut revealed_grab = false;
            if outcome == PresentOutcome::Presented {
                for effect in step_lifecycle(
                    &mut entry.state,
                    Win32PopupEvent::FramePresented {
                        configure_serial: serial,
                    },
                ) {
                    if matches!(effect, Win32PopupEffect::RevealNoActivate)
                        && !entry.window_data.is_destroyed()
                    {
                        reveal_popup_hwnd(entry.hwnd);
                        revealed_grab = entry.state.grab_attached();
                    }
                }
            }
            (outcome, revealed_grab)
        };

        if revealed_grab {
            self.sync_grab_keyboard_focus(Some(id));
        }
        Ok(outcome)
    }

    fn present_frame(
        &mut self,
        id: PopupId,
        rect: PopupAnchorRect,
        scale_factor: f32,
        rt: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        let rt = rt.ok_or(PopupFallbackReason::NoSurfaceRenderer)?;
        let scale = sanitize_scale_factor(scale_factor);
        let phys_w = (rect.width().max(1.0) * scale).round().max(1.0) as u32;
        let phys_h = (rect.height().max(1.0) * scale).round().max(1.0) as u32;
        let entry = self
            .popups
            .get_mut(&id)
            .filter(|e| e.state.is_live())
            .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
        if entry.window_data.is_destroyed() {
            return Err(PopupFallbackReason::SurfaceCreationFailed);
        }
        entry.window_data.set_scale(scale);
        for effect in step_lifecycle(
            &mut entry.state,
            Win32PopupEvent::SyncPhysicalSize {
                width: phys_w,
                height: phys_h,
            },
        ) {
            if let Win32PopupEffect::MoveResizeNoActivate { rect } = effect {
                move_resize_popup_hwnd(entry.hwnd, rect);
            }
        }
        let surf = entry
            .surface
            .as_mut()
            .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
        surf.configure_and_present((phys_w, phys_h), rt)
    }

    fn reposition(
        &mut self,
        parent: Option<&WindowHandle>,
        id: PopupId,
        placement: &PopupPlacement,
        scale_factor: f32,
        token: u32,
    ) -> Result<(), PopupFallbackReason> {
        let root_hwnd = parent
            .and_then(WindowHandle::native_window)
            .and_then(|w| window_hwnd(&w))
            .or(self.parent_hwnd)
            .ok_or(PopupFallbackReason::ParentNotAvailable)?;
        if !is_hwnd_on_current_thread(root_hwnd) {
            return Err(PopupFallbackReason::OffUiThread);
        }
        let parent_popup = self
            .popups
            .get(&id)
            .filter(|e| e.state.is_open())
            .ok_or(PopupFallbackReason::ParentPopupNotMapped)?
            .parent_popup;
        let (owner_hwnd, parent_origin) = self.resolve_owner_and_origin(root_hwnd, parent_popup)?;
        let scale = dpi_to_scale(query_window_dpi(owner_hwnd), scale_factor);
        let probe = anchor_probe_screen_point(parent_origin, placement.anchor_rect(), scale);
        let work_area =
            query_monitor_work_area(owner_hwnd, probe).unwrap_or(MonitorWorkArea::new(0, 0, 0, 0));
        let max_dim = self
            .popups
            .get(&id)
            .and_then(|e| e.surface.as_ref())
            .map_or_else(
                surface::live_max_texture_dim,
                Win32PopupSurface::max_texture_dim,
            );
        let resolved = resolve_popup_geometry(placement, parent_origin, work_area, scale, max_dim);
        let configure_serial = self.alloc_configure_serial();

        let entry = self
            .popups
            .get_mut(&id)
            .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
        entry.window_data.set_scale(resolved.scale_factor);
        let effects = step_lifecycle(
            &mut entry.state,
            Win32PopupEvent::Reposition {
                physical_rect: resolved.physical_rect,
                logical_rect: resolved.logical_rect,
                scale_factor: resolved.scale_factor,
                token,
                configure_serial,
            },
        );
        for effect in effects {
            match effect {
                Win32PopupEffect::MoveResizeNoActivate { rect } => {
                    if !entry.window_data.is_destroyed() {
                        move_resize_popup_hwnd(entry.hwnd, rect);
                    }
                }
                Win32PopupEffect::EmitRepositioned { token } => {
                    self.inbox.push(Win32Event::Repositioned { id, token });
                }
                Win32PopupEffect::EmitConfigured { rect, serial } => {
                    self.inbox.push(Win32Event::Configured { id, serial, rect });
                }
                _ => {}
            }
        }
        self.inbox.wake();
        Ok(())
    }

    fn set_buffer_scale(
        &mut self,
        id: PopupId,
        scale_factor: f32,
    ) -> Result<(), PopupFallbackReason> {
        let new_scale = sanitize_scale_factor(scale_factor);
        let Some((hwnd, cur_rect, cur_scale, parent_popup, max_dim)) =
            self.popups.get(&id).and_then(|e| {
                let rect = e.state.physical_rect()?;
                let scale = e.state.scale_factor()?;
                let max_dim = e.surface.as_ref().map_or_else(
                    surface::live_max_texture_dim,
                    Win32PopupSurface::max_texture_dim,
                );
                Some((e.hwnd, rect, scale, e.parent_popup, max_dim))
            })
        else {
            return Ok(());
        };
        if (cur_scale - new_scale).abs() <= f32::EPSILON {
            return Ok(());
        }

        let parent_origin = self
            .parent_hwnd
            .and_then(|root| self.resolve_owner_and_origin(root, parent_popup).ok())
            .map_or((cur_rect.x, cur_rect.y), |(_, origin)| origin);
        let logical_size = (
            (cur_rect.width as f32 / cur_scale).max(1.0),
            (cur_rect.height as f32 / cur_scale).max(1.0),
        );
        let work_area = query_monitor_work_area(hwnd, (cur_rect.x, cur_rect.y))
            .unwrap_or(MonitorWorkArea::new(0, 0, 0, 0));
        let (phys_rect, logical_rect) = rescale_popup_rect(
            (cur_rect.x, cur_rect.y),
            parent_origin,
            logical_size,
            work_area,
            new_scale,
            max_dim,
        );
        let configure_serial = self.alloc_configure_serial();

        if let Some(entry) = self.popups.get_mut(&id) {
            entry.window_data.set_scale(new_scale);
            let effects = step_lifecycle(
                &mut entry.state,
                Win32PopupEvent::ScaleChanged {
                    physical_rect: phys_rect,
                    logical_rect,
                    scale_factor: new_scale,
                    configure_serial,
                },
            );
            for effect in effects {
                match effect {
                    Win32PopupEffect::MoveResizeNoActivate { rect } => {
                        move_resize_popup_hwnd(entry.hwnd, rect);
                    }
                    Win32PopupEffect::EmitConfigured { rect, serial } => {
                        self.inbox.push(Win32Event::Configured { id, serial, rect });
                    }
                    _ => {}
                }
            }
            self.inbox.wake();
        }
        Ok(())
    }

    fn destroy(&mut self, id: PopupId) {
        self.teardown_popup(id, false);
    }

    fn drain_events(&mut self) -> Vec<BackendEvent> {
        let raw = self.inbox.drain();
        if raw.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(raw.len());
        for ev in raw {
            match ev {
                Win32Event::Configured { id, serial, rect } => {
                    out.push(BackendEvent::Configured { id, serial, rect });
                }
                Win32Event::Repositioned { id, token } => {
                    out.push(BackendEvent::Repositioned { id, token });
                }
                Win32Event::PreferredScale { id, scale_factor } => {
                    out.push(BackendEvent::PreferredFractionalScale { id, scale_factor });
                }
                Win32Event::PointerEnter { id, x, y } => {
                    out.push(BackendEvent::PointerEnter { id, x, y });
                }
                Win32Event::PointerMotion { id, x, y } => {
                    out.push(BackendEvent::PointerMotion { id, x, y });
                }
                Win32Event::PointerLeave { id } => {
                    out.push(BackendEvent::PointerLeave { id });
                }
                Win32Event::PointerButton {
                    id,
                    seat,
                    serial,
                    button,
                    pressed,
                    x,
                    y,
                } => {
                    out.push(BackendEvent::PointerButton {
                        id,
                        seat,
                        serial,
                        button,
                        pressed,
                        x,
                        y,
                    });
                }
                Win32Event::PointerWheel { id, x, y, wheel } => {
                    out.push(BackendEvent::PointerWheel { id, x, y, wheel });
                }
                Win32Event::KeyboardFocus { id, focused } => {
                    out.push(BackendEvent::KeyboardFocus { id, focused });
                }
                Win32Event::KeyboardKey {
                    id,
                    seat,
                    serial,
                    physical,
                    logical,
                    text,
                    mods,
                    modifier_state,
                    pressed,
                    repeat,
                } => {
                    out.push(BackendEvent::KeyboardKey {
                        id,
                        seat,
                        serial,
                        physical,
                        logical,
                        text,
                        consumed_mods: crate::Mods::default(),
                        logical_modifier: None,
                        mods,
                        modifier_state,
                        pressed,
                        repeat,
                    });
                }
                Win32Event::OutsidePointerPress => {
                    out.push(BackendEvent::OutsidePointerPress);
                }
                Win32Event::ParentMoved => {
                    out.push(BackendEvent::ParentMoved);
                }
                Win32Event::ParentMinimized => {
                    self.focused_grab_popup = None;
                    out.push(BackendEvent::ParentMinimized);
                }
                Win32Event::ParentDeactivated => {
                    self.focused_grab_popup = None;
                    out.push(BackendEvent::ParentDeactivated);
                }
                Win32Event::ParentClosed => {
                    self.focused_grab_popup = None;
                    out.push(BackendEvent::ParentClosed);
                }
                Win32Event::ExternalHwndDestroyed { id } => {
                    self.teardown_popup(id, true);
                    out.push(BackendEvent::PopupDone { id });
                }
            }
        }
        out
    }

    fn shutdown(&mut self) {
        let ids: Vec<PopupId> = self.creation_order.iter().copied().rev().collect();
        for id in ids {
            self.teardown_popup(id, false);
        }
        self.popups.clear();
        self.creation_order.clear();
        self.focused_grab_popup = None;
        self.inbox.clear_live_popups();
        self.inbox.set_waker(None);
        self.custom_waker = None;
        self.parent_subclass = None;
        self.parent_hwnd = None;
    }
}

#[cfg(target_os = "windows")]
impl Drop for Win32PopupBackend {
    fn drop(&mut self) {
        self.shutdown();
    }
}
