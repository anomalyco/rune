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

#[doc(hidden)] pub mod drop_target;
#[doc(hidden)] pub mod geometry;
#[doc(hidden)] pub mod input;
#[doc(hidden)] pub mod machine;
#[doc(hidden)] pub mod reactive;
#[doc(hidden)] pub mod surface;
#[doc(hidden)] pub mod window;

use std::rc::Rc;

use rune_core::fx::FxHashMap;
use rune_win32::Win32::Foundation::HWND;

use crate::WindowHandle;
use crate::machine::Effects;
use crate::platform::win32::{dark_mode, hwnd as window_hwnd};
use crate::popup::{
    BackendEvent, BackendKeyEvent, BackendOpenRequest, PopupAnchorRect, PopupBackend,
    PopupFallbackReason, PopupId,
    PopupInputKind, PopupPlacement, PresentOutcome, sanitize_scale_factor,
};
use crate::runtime::RuntimeCore;

use crate::popup::desktop_geometry::{shadow_bleed_px, surface_physical_size};

use self::geometry::{
    MonitorWorkArea, ResolvedWin32Popup, anchor_probe_screen_point, dpi_to_scale,
    rescale_popup_rect_with_shadow, resolve_popup_geometry_with_shadow,
};
use self::input::{PopupWindowData, Win32Event, Win32EventInbox};
use self::machine::{
    Win32PopupEffect, Win32PopupEvent, Win32PopupState, resolve_popup_window_chrome, step_lifecycle,
};
use self::surface::Win32PopupSurface;
use self::window::{
    ParentSubclassGuard, create_popup_hwnd, destroy_popup_hwnd, hide_popup_hwnd,
    is_hwnd_available_parent, is_hwnd_on_current_thread, is_hwnd_topmost, move_resize_popup_hwnd,
    query_client_origin, query_monitor_work_area, query_window_dpi, reveal_popup_hwnd,
};

#[doc(hidden)] pub struct Win32PopupEntry {
    // Declared FIRST so even on unwind, `Win32PopupSurface` (DXGI swap chain + DirectComposition
    // `Handover`) drops strictly before `hwnd` teardown.
    #[doc(hidden)] pub surface: Option<Win32PopupSurface>,
    #[doc(hidden)] pub state: Win32PopupState,
    #[doc(hidden)] pub hwnd: HWND,
    #[doc(hidden)] pub parent_popup: Option<PopupId>,
    #[doc(hidden)] pub placement: PopupPlacement,
    #[doc(hidden)] pub translucent: bool,
    #[doc(hidden)] pub requested_shadow_insets: f32,
    #[doc(hidden)] pub effective_shadow_insets: f32,
    #[doc(hidden)] pub window_data: Rc<PopupWindowData>,
}

impl Win32PopupEntry {
    #[doc(hidden)] pub fn max_dim(&self) -> u32 {
        self.surface.as_ref().map_or_else(
            surface::live_max_texture_dim,
            Win32PopupSurface::max_texture_dim,
        )
    }
}

/// Native Win32 [`PopupBackend`] owned by [`crate::popup::PopupHost`] on Windows.
#[doc(hidden)] pub struct Win32PopupBackend {
    #[doc(hidden)] pub popups: FxHashMap<PopupId, Win32PopupEntry>,
    #[doc(hidden)] pub creation_order: Vec<PopupId>,
    #[doc(hidden)] pub focused_grab_popup: Option<PopupId>,
    #[doc(hidden)] pub next_configure_serial: u32,
    #[doc(hidden)] pub parent_hwnd: Option<HWND>,
    #[doc(hidden)] pub parent_subclass: Option<ParentSubclassGuard>,
    #[doc(hidden)] pub inbox: Rc<Win32EventInbox>,
    #[doc(hidden)] pub custom_waker: Option<Rc<dyn Fn()>>,
}

impl Win32PopupBackend {
    #[doc(hidden)] pub fn new() -> Self {
        Self {
            popups: FxHashMap::default(),
            creation_order: Vec::new(),
            focused_grab_popup: None,
            next_configure_serial: 1,
            parent_hwnd: None,
            parent_subclass: None,
            inbox: Win32EventInbox::new(),
            custom_waker: None,
        }
    }

    #[doc(hidden)] pub fn alloc_configure_serial(&mut self) -> u32 {
        let s = self.next_configure_serial;
        self.next_configure_serial = s.wrapping_add(1).max(1);
        s
    }

    #[doc(hidden)] pub fn effective_waker(&self, parent: Option<&WindowHandle>) -> Option<Rc<dyn Fn()>> {
        if let Some(w) = &self.custom_waker {
            return Some(Rc::clone(w));
        }
        let handle = parent?.clone();
        let waker: Rc<dyn Fn()> = Rc::new(move || handle.wake_app());
        Some(waker)
    }

    #[doc(hidden)] pub fn ensure_parent_subclass(&mut self, parent_hwnd: HWND) {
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

    #[doc(hidden)] pub fn resolve_owner_and_origin(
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
                let raw_origin = entry
                    .state
                    .physical_rect()
                    .map(|r| (r.x, r.y))
                    .or_else(|| query_client_origin(entry.hwnd))
                    .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
                let pad = shadow_bleed_px(
                    entry.effective_shadow_insets,
                    entry.state.scale_factor().unwrap_or(1.0),
                ) as i32;
                Ok((
                    entry.hwnd,
                    (raw_origin.0.saturating_add(pad), raw_origin.1.saturating_add(pad)),
                ))
            }
            None => {
                let origin = query_client_origin(root_hwnd)
                    .ok_or(PopupFallbackReason::ParentNotAvailable)?;
                Ok((root_hwnd, origin))
            }
        }
    }

    #[doc(hidden)] pub fn resolve_placement_for_owner(
        owner_hwnd: HWND,
        parent_origin: (i32, i32),
        placement: &PopupPlacement,
        fallback_scale: f32,
        max_dim: u32,
        requested_bleed: f32,
    ) -> (ResolvedWin32Popup, f32) {
        let scale = dpi_to_scale(query_window_dpi(owner_hwnd), fallback_scale);
        let probe = anchor_probe_screen_point(parent_origin, placement.anchor_rect(), scale);
        let work_area =
            query_monitor_work_area(owner_hwnd, probe).unwrap_or(MonitorWorkArea::new(0, 0, 0, 0));
        resolve_popup_geometry_with_shadow(
            placement,
            parent_origin,
            work_area,
            scale,
            max_dim,
            requested_bleed,
        )
    }

    #[doc(hidden)] pub fn apply_geometry_effects(
        id: PopupId,
        entry: &Win32PopupEntry,
        inbox: &Win32EventInbox,
        effects: Effects<Win32PopupEffect>,
    ) {
        for effect in effects {
            match effect {
                Win32PopupEffect::MoveResizeNoActivate { rect } => {
                    if !entry.window_data.is_destroyed() {
                        move_resize_popup_hwnd(entry.hwnd, rect);
                    }
                }
                Win32PopupEffect::EmitRepositioned { token } => {
                    inbox.push(Win32Event::Repositioned { id, token });
                }
                Win32PopupEffect::EmitConfigured { rect, serial } => {
                    inbox.push(Win32Event::Configured { id, serial, rect });
                }
                _ => {}
            }
        }
        inbox.wake();
    }

    #[doc(hidden)] pub fn present_inner(
        &mut self,
        id: PopupId,
        configure_serial: Option<u32>,
        rect: PopupAnchorRect,
        scale_factor: f32,
        rt: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        let rt = rt.ok_or(PopupFallbackReason::NoSurfaceRenderer)?;
        let scale = sanitize_scale_factor(scale_factor);

        let (outcome, revealed_grab) = {
            let entry = self
                .popups
                .get_mut(&id)
                .filter(|e| e.state.is_live())
                .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
            if entry.window_data.is_destroyed() {
                return Err(PopupFallbackReason::SurfaceCreationFailed);
            }
            let (phys_w, phys_h) = surface_physical_size(
                rect.width(),
                rect.height(),
                entry.effective_shadow_insets,
                scale,
                entry.max_dim(),
            );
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
            if let Some(serial) = configure_serial
                && outcome == PresentOutcome::Presented
            {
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

    #[doc(hidden)] pub fn sync_grab_keyboard_focus(&mut self, target: Option<PopupId>) {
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

    #[doc(hidden)] pub fn topmost_open_grabbed(&self) -> Option<PopupId> {
        self.creation_order.iter().copied().rev().find(|id| {
            self.popups
                .get(id)
                .is_some_and(|e| e.state.is_open() && e.state.grab_attached())
        })
    }

    #[doc(hidden)] pub fn teardown_popup(&mut self, id: PopupId, external_destroy: bool) {
        self.inbox.unregister_live_popup(id);
        self.creation_order.retain(|live| *live != id);
        let Some(mut entry) = self.popups.remove(&id) else {
            return;
        };
        entry.window_data.clear_drop_target();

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
        let use_dcomp = surface::prefers_direct_composition();
        let chrome = resolve_popup_window_chrome(
            dark_mode::windows_build(),
            use_dcomp,
            is_hwnd_topmost(owner_hwnd),
            req.passive,
        );
        let translucent = chrome.dwm.supports_transparency();
        let requested_shadow_insets = chrome.dwm.effective_shadow_insets(req.shadow_insets);
        let (resolved, effective_shadow_insets) = Self::resolve_placement_for_owner(
            owner_hwnd,
            parent_origin,
            req.placement,
            req.scale_factor,
            surface::live_max_texture_dim(),
            requested_shadow_insets,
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
                placement: *req.placement,
                translucent,
                requested_shadow_insets,
                effective_shadow_insets,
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
        self.present_inner(id, Some(serial), rect, scale_factor, rt)
    }

    fn present_frame(
        &mut self,
        id: PopupId,
        rect: PopupAnchorRect,
        scale_factor: f32,
        rt: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        self.present_inner(id, None, rect, scale_factor, rt)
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
        let (parent_popup, max_dim, req_bleed) = {
            let entry = self
                .popups
                .get(&id)
                .filter(|e| e.state.is_open())
                .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
            (entry.parent_popup, entry.max_dim(), entry.requested_shadow_insets)
        };
        let (owner_hwnd, parent_origin) = self.resolve_owner_and_origin(root_hwnd, parent_popup)?;
        let (resolved, effective_bleed) = Self::resolve_placement_for_owner(
            owner_hwnd,
            parent_origin,
            placement,
            scale_factor,
            max_dim,
            req_bleed,
        );
        let configure_serial = self.alloc_configure_serial();

        let entry = self
            .popups
            .get_mut(&id)
            .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
        entry.placement = *placement;
        entry.effective_shadow_insets = effective_bleed;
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
        Self::apply_geometry_effects(id, entry, &self.inbox, effects);
        Ok(())
    }

    fn set_buffer_scale(
        &mut self,
        id: PopupId,
        scale_factor: f32,
    ) -> Result<(), PopupFallbackReason> {
        let new_scale = sanitize_scale_factor(scale_factor);
        let Some((hwnd, cur_rect, cur_logical, cur_scale, parent_popup, max_dim, old_bleed, req_bleed)) =
            self.popups.get(&id).and_then(|e| Some((
                e.hwnd, e.state.physical_rect()?, e.state.logical_rect()?, e.state.scale_factor()?,
                e.parent_popup, e.max_dim(), e.effective_shadow_insets, e.requested_shadow_insets,
            )))
        else { return Ok(()); };
        if (cur_scale - new_scale).abs() <= f32::EPSILON {
            return Ok(());
        }

        let parent_origin = self
            .parent_hwnd
            .and_then(|root| self.resolve_owner_and_origin(root, parent_popup).ok())
            .map_or((cur_rect.x, cur_rect.y), |(_, origin)| origin);
        let work_area = query_monitor_work_area(hwnd, (cur_rect.x, cur_rect.y))
            .unwrap_or(MonitorWorkArea::new(0, 0, 0, 0));
        let (phys_rect, logical_rect, next_bleed) = rescale_popup_rect_with_shadow(
            (cur_rect.x, cur_rect.y), parent_origin, (cur_logical.width(), cur_logical.height()),
            work_area, cur_scale, new_scale, max_dim, old_bleed, req_bleed,
        );
        let configure_serial = self.alloc_configure_serial();

        if let Some(entry) = self.popups.get_mut(&id) {
            entry.effective_shadow_insets = next_bleed;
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
            Self::apply_geometry_effects(id, entry, &self.inbox, effects);
        }
        Ok(())
    }

    fn supports_transparency(&self, id: PopupId) -> bool {
        self.popups.get(&id).is_some_and(|e| e.translucent)
    }

    fn effective_shadow_insets(&self, id: PopupId) -> f32 {
        self.popups
            .get(&id)
            .map_or(0.0, |e| e.effective_shadow_insets)
    }

    fn create_a11y_adapter(&mut self, id: PopupId, wake: crate::Waker) -> Option<crate::a11y_host::Adapter> {
        let entry = self.popups.get(&id)?;
        input::create_popup_a11y_adapter(entry.hwnd, &entry.window_data, wake)
    }

    fn set_drop_interest(
        &mut self,
        id: PopupId,
        interest: crate::popup::host::backend::PopupDropInterest,
        _wake: Option<crate::Waker>,
    ) {
        self.apply_drop_interest(id, interest);
    }

    fn set_drop_feedback(&mut self, id: PopupId, feedback: Option<&crate::el::DropFeedback>) {
        self.apply_drop_feedback(id, feedback);
    }

    fn destroy(&mut self, id: PopupId) {
        self.teardown_popup(id, false);
    }

    fn drain_events(&mut self) -> Vec<BackendEvent> {
        let raw = self.inbox.drain();
        let mut out = Vec::with_capacity(raw.len());
        for ev in raw {
            let mapped = match ev {
                Win32Event::Configured { id, serial, rect } => {
                    BackendEvent::Configured { id, serial, rect }
                }
                Win32Event::Repositioned { id, token } => BackendEvent::Repositioned { id, token },
                Win32Event::PreferredScale { id, scale_factor } => {
                    BackendEvent::PreferredFractionalScale { id, scale_factor }
                }
                Win32Event::PointerEnter { id, x, y } => BackendEvent::PointerEnter { id, x, y },
                Win32Event::PointerMotion { id, x, y } => BackendEvent::PointerMotion { id, x, y },
                Win32Event::PointerLeave { id } => BackendEvent::PointerLeave { id },
                Win32Event::PointerButton { id, seat, serial, button, pressed, x, y } => {
                    BackendEvent::PointerButton { id, seat, serial, button, pressed, x, y }
                }
                Win32Event::PointerWheel { id, x, y, wheel } => {
                    BackendEvent::PointerWheel { id, x, y, wheel }
                }
                Win32Event::KeyboardFocus { id, focused } => {
                    BackendEvent::KeyboardFocus { id, focused }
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
                } => BackendEvent::KeyboardKey(Box::new(BackendKeyEvent {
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
                })),
                Win32Event::FileDrop { id, step } => BackendEvent::FileDrop { id, step },
                Win32Event::OutsidePointerPress => BackendEvent::OutsidePointerPress,
                Win32Event::ParentMoved => { self.handle_parent_moved(&mut out); continue; }
                Win32Event::ParentMinimized => {
                    self.focused_grab_popup = None;
                    BackendEvent::ParentMinimized
                }
                Win32Event::ParentDeactivated => {
                    self.focused_grab_popup = None;
                    BackendEvent::ParentDeactivated
                }
                Win32Event::ParentClosed => {
                    self.focused_grab_popup = None;
                    BackendEvent::ParentClosed
                }
                Win32Event::ExternalHwndDestroyed { id } => {
                    self.teardown_popup(id, true);
                    BackendEvent::PopupDone { id }
                }
            };
            out.push(mapped);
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

impl Drop for Win32PopupBackend {
    fn drop(&mut self) {
        self.shutdown();
    }
}
