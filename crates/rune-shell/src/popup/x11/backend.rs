//! [`PopupBackend`] implementation for X11 using `override_redirect` popup windows,
//! `_NET_WM_WINDOW_TYPE_POPUP_MENU`, RandR/`_NET_WORKAREA` clamping, and shared Vulkan GPU
//! surfaces.

use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use rune_core::fx::FxHashMap;

use crate::WindowHandle;
use crate::popup::{
    BackendEvent, BackendOpenRequest, PopupAnchorRect, PopupBackend, PopupFallbackReason, PopupId,
    PopupInputKind, PopupPlacement, PresentOutcome, sanitize_scale_factor,
};
use crate::runtime::{RuntimeCore, Waker};

use crate::popup::desktop_geometry::{shadow_bleed_px, surface_physical_size};

use super::geometry::{
    MAX_X11_WINDOW_DIM, anchor_probe_root_point, rescale_x11_popup_rect_with_shadow,
    resolve_x11_popup_geometry_with_shadow,
};
use super::machine::{
    X11GrabEffect, X11GrabEvent, X11GrabState, X11HitWindow, X11PopupEffect, X11PopupEvent,
    X11PopupState, step_grab, step_lifecycle,
};
use super::surface::{X11PopupSurface, has_live_gpu, live_max_texture_dim};
use super::window::X11PopupConnection;

const MAX_X11_EVENTS: usize = 512;

#[doc(hidden)] pub struct X11PopupEntry {
    // Declared FIRST so even on unwind, `X11PopupSurface` drops strictly BEFORE `xwindow`
    // destruction.
    #[doc(hidden)] pub surface: Option<X11PopupSurface>,
    #[doc(hidden)] pub state: X11PopupState,
    #[doc(hidden)] pub xwindow: u32,
    #[doc(hidden)] pub parent_popup: Option<PopupId>,
    #[doc(hidden)] pub placement: PopupPlacement,
    #[doc(hidden)] pub translucent: bool,
    #[doc(hidden)] pub requested_shadow_insets: f32,
    #[doc(hidden)] pub effective_shadow_insets: f32,
    #[doc(hidden)] pub dismiss_on_escape: bool,
    #[doc(hidden)] pub dismiss_on_outside_click: bool,
}

impl X11PopupEntry {
    pub(super) fn max_dim(&self) -> u32 {
        self.surface
            .as_ref()
            .map_or_else(live_max_texture_dim, X11PopupSurface::max_texture_dim)
            .clamp(1, MAX_X11_WINDOW_DIM)
    }
}

/// Non-blocking support probe for an X11 `winit::window::Window`.
#[doc(hidden)] pub fn is_supported_for_window(window: &winit::window::Window) -> bool {
    crate::platform::x11::window_ids(window).is_some() && has_live_gpu()
}

/// Native X11 [`PopupBackend`] owned by [`crate::popup::PopupHost`] on Linux/BSD X11 sessions.
#[doc(hidden)] pub struct X11PopupBackend {
    // Declared BEFORE `conn` so every popup's `X11PopupSurface` is torn down strictly before
    // `X11PopupConnection` closes its XCB socket.
    #[doc(hidden)] pub popups: FxHashMap<PopupId, X11PopupEntry>,
    #[doc(hidden)] pub window_to_id: FxHashMap<u32, PopupId>,
    #[doc(hidden)] pub creation_order: Vec<PopupId>,
    #[doc(hidden)] pub grab: X11GrabState,
    #[doc(hidden)] pub hovered: Option<PopupId>,
    #[doc(hidden)] pub conn: Option<X11PopupConnection>,
    #[doc(hidden)] pub parent_xid: Option<u32>,
    #[doc(hidden)] pub last_parent_origin: Option<(i32, i32)>,
    parent_waker: Option<Waker>,
    custom_waker: Option<Rc<dyn Fn()>>,
    next_configure_serial: u32,
    next_input_serial: u32,
    last_input_serial: Option<(u32, u32, PopupInputKind)>,
    last_parent_press: Option<(u32, PopupInputKind)>,
    pending: VecDeque<BackendEvent>,
    #[doc(hidden)] pub display_dead: bool,
}

impl X11PopupBackend {
    #[doc(hidden)] pub fn new(_host_id: u64) -> Self {
        Self {
            popups: FxHashMap::default(),
            window_to_id: FxHashMap::default(),
            creation_order: Vec::new(),
            grab: X11GrabState::Ungrabbed,
            hovered: None,
            conn: None,
            parent_xid: None,
            last_parent_origin: None,
            parent_waker: None,
            custom_waker: None,
            next_configure_serial: 1,
            next_input_serial: 1,
            last_input_serial: None,
            last_parent_press: None,
            pending: VecDeque::new(),
            display_dead: false,
        }
    }

    pub(super) fn alloc_configure_serial(&mut self) -> u32 {
        let s = self.next_configure_serial;
        self.next_configure_serial = s.wrapping_add(1).max(1);
        s
    }

    #[doc(hidden)] pub fn alloc_input_serial(&mut self, kind: PopupInputKind) -> u32 {
        let s = self.next_input_serial;
        self.next_input_serial = s.wrapping_add(1).max(1);
        self.last_input_serial = Some((1, s, kind));
        s
    }

    #[doc(hidden)] pub fn push_event(&mut self, event: BackendEvent) {
        if self.pending.len() >= MAX_X11_EVENTS {
            drop(self.pending.pop_front());
        }
        self.pending.push_back(event);
    }

    fn wake_ui(&self) {
        if let Some(w) = &self.custom_waker {
            w();
        } else if let Some(w) = &self.parent_waker {
            w();
        }
    }

    fn sync_parent_waker(&mut self, parent: Option<&WindowHandle>) {
        if let Some(handle) = parent {
            let cloned = handle.clone();
            let waker: Waker = Arc::new(move || cloned.wake_app());
            self.parent_waker = Some(waker);
        }
    }

    fn ensure_connection(&mut self, screen: Option<usize>) -> Result<(), PopupFallbackReason> {
        if self.display_dead {
            return Err(PopupFallbackReason::BackendError);
        }
        if self.conn.is_none() {
            let conn =
                X11PopupConnection::connect(screen).ok_or(PopupFallbackReason::BackendError)?;
            self.conn = Some(conn);
        }
        Ok(())
    }

    fn sync_socket_watch(&mut self) {
        let has_live = !self.popups.is_empty() && !self.display_dead;
        let wake = self.parent_waker.clone();
        if let Some(conn) = self.conn.as_mut() {
            conn.sync_watch(has_live, wake);
        }
    }

    #[doc(hidden)] pub fn hit_windows_snapshot(&self) -> Vec<X11HitWindow> {
        self.creation_order
            .iter()
            .filter_map(|id| {
                let entry = self.popups.get(id)?;
                if !entry.state.is_open() {
                    return None;
                }
                Some(X11HitWindow {
                    id: *id,
                    rect: entry.state.physical_rect()?,
                    passive: entry.state.is_passive(),
                    scale: entry.state.scale_factor().unwrap_or(1.0),
                })
            })
            .collect()
    }

    fn topmost_open_grabbed(&self) -> Option<(PopupId, u32)> {
        self.creation_order.iter().copied().rev().find_map(|id| {
            let entry = self.popups.get(&id)?;
            (entry.state.is_open() && entry.state.grab_attached()).then_some((id, entry.xwindow))
        })
    }

    #[doc(hidden)] pub fn topmost_escape_target(&self) -> Option<PopupId> {
        self.creation_order.iter().copied().rev().find(|id| {
            self.popups.get(id).is_some_and(|e| {
                e.state.is_open() && !e.state.is_passive() && e.dismiss_on_escape
            })
        })
    }

    #[doc(hidden)] pub fn apply_grab_event(&mut self, event: X11GrabEvent) {
        let effects = step_grab(&mut self.grab, event);
        for effect in effects {
            match effect {
                X11GrabEffect::GrabInput { window } => {
                    if let Some(conn) = self.conn.as_ref() {
                        let _ = conn.grab_input(window);
                    }
                }
                X11GrabEffect::UngrabInput => {
                    if let Some(conn) = self.conn.as_ref() {
                        conn.ungrab_input();
                    }
                }
                X11GrabEffect::EmitKeyboardFocus { id, focused } => {
                    self.push_event(BackendEvent::KeyboardFocus { id, focused });
                }
            }
        }
    }

    pub(super) fn resolve_parent_xid_and_origin(
        &self,
        root_xid: u32,
        parent_popup: Option<PopupId>,
    ) -> Result<(u32, (i32, i32)), PopupFallbackReason> {
        let conn = self.conn.as_ref().ok_or(PopupFallbackReason::BackendError)?;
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
                    .or_else(|| conn.window_root_origin(entry.xwindow))
                    .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
                let pad = shadow_bleed_px(
                    entry.effective_shadow_insets,
                    entry.state.scale_factor().unwrap_or(1.0),
                ) as i32;
                let origin = (
                    raw_origin.0.saturating_add(pad),
                    raw_origin.1.saturating_add(pad),
                );
                Ok((entry.xwindow, origin))
            }
            None => {
                let origin = conn
                    .window_root_origin(root_xid)
                    .ok_or(PopupFallbackReason::ParentNotAvailable)?;
                Ok((root_xid, origin))
            }
        }
    }

    fn present_inner(
        &mut self,
        id: PopupId,
        configure_serial: Option<u32>,
        rect: PopupAnchorRect,
        scale_factor: f32,
        rt: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        let rt = rt.ok_or(PopupFallbackReason::NoSurfaceRenderer)?;
        if self.display_dead {
            return Err(PopupFallbackReason::BackendError);
        }
        let translucent = self
            .conn
            .as_ref()
            .ok_or(PopupFallbackReason::BackendError)?
            .is_translucent();
        let scale = sanitize_scale_factor(scale_factor);
        let mut map_win: Option<(u32, bool)> = None;
        let outcome = {
            let entry = self
                .popups
                .get_mut(&id)
                .filter(|e| e.state.is_live())
                .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
            let (phys_w, phys_h) = surface_physical_size(
                rect.width(),
                rect.height(),
                entry.effective_shadow_insets,
                scale,
                entry.max_dim(),
            );
            for effect in step_lifecycle(
                &mut entry.state,
                X11PopupEvent::SyncPhysicalSize {
                    width: phys_w,
                    height: phys_h,
                },
            ) {
                if let X11PopupEffect::ConfigureGeometry { rect: phys } = effect
                    && let Some(conn) = self.conn.as_ref()
                {
                    conn.configure_geometry(entry.xwindow, phys, entry.state.is_open());
                }
            }
            let surf = entry
                .surface
                .as_mut()
                .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
            let outcome = surf.configure_and_present((phys_w, phys_h), translucent, rt)?;
            if let Some(serial) = configure_serial
                && outcome == PresentOutcome::Presented
            {
                for effect in step_lifecycle(
                    &mut entry.state,
                    X11PopupEvent::FramePresented {
                        configure_serial: serial,
                    },
                ) {
                    if matches!(effect, X11PopupEffect::MapAndRaise) {
                        map_win = Some((entry.xwindow, entry.state.grab_attached()));
                    }
                }
            }
            outcome
        };
        if let Some((xwindow, wants_grab)) = map_win {
            if let Some(conn) = self.conn.as_ref() {
                conn.map_and_raise(xwindow);
            }
            if wants_grab {
                self.apply_grab_event(X11GrabEvent::Acquire { id, window: xwindow });
                self.wake_ui();
            }
        }
        Ok(outcome)
    }

    #[doc(hidden)] pub fn teardown_popup(&mut self, id: PopupId, external_destroy: bool) {
        self.creation_order.retain(|live| *live != id);
        if self.hovered == Some(id) {
            self.hovered = None;
        }
        let Some(mut entry) = self.popups.remove(&id) else {
            return;
        };
        self.window_to_id.remove(&entry.xwindow);

        let next_grab = self.topmost_open_grabbed();
        self.apply_grab_event(X11GrabEvent::ReleaseForPopup { id, next_grab });

        let begin = if external_destroy {
            X11PopupEvent::ExternalDestroyed
        } else {
            X11PopupEvent::BeginClose
        };
        let mut need_surface_drop = false;
        for effect in step_lifecycle(&mut entry.state, begin) {
            match effect {
                X11PopupEffect::UnmapWindow if !self.display_dead => {
                    if let Some(conn) = self.conn.as_ref() {
                        conn.unmap_window(entry.xwindow);
                    }
                }
                X11PopupEffect::DropGpuSurface => need_surface_drop = true,
                _ => {}
            }
        }
        if need_surface_drop {
            if let Some(mut surf) = entry.surface.take() {
                surf.teardown(self.display_dead);
            }
            for effect in step_lifecycle(&mut entry.state, X11PopupEvent::SurfaceDropped) {
                if matches!(effect, X11PopupEffect::DestroyWindow) {
                    if !self.display_dead
                        && let Some(conn) = self.conn.as_ref()
                    {
                        conn.destroy_window(entry.xwindow);
                    }
                    drop(step_lifecycle(
                        &mut entry.state,
                        X11PopupEvent::WindowDestroyed,
                    ));
                }
            }
        } else if let Some(mut surf) = entry.surface.take() {
            surf.teardown(self.display_dead);
        }
        self.sync_socket_watch();
    }
}

impl PopupBackend for X11PopupBackend {
    fn is_supported(&self, parent: Option<&WindowHandle>, _scale_factor: f32) -> bool {
        let Some(window) = parent.and_then(WindowHandle::native_window) else {
            return false;
        };
        !self.display_dead && is_supported_for_window(&window)
    }

    fn needs_runtime(&self) -> bool {
        true
    }

    fn attach_parent(&mut self, parent: &WindowHandle) {
        self.sync_parent_waker(Some(parent));
        let Some(window) = parent.native_window() else {
            self.release_serial_guard();
            return;
        };
        let Some((xid, screen)) = crate::platform::x11::window_ids(&window) else {
            self.release_serial_guard();
            return;
        };
        self.parent_xid = Some(xid);
        self.last_parent_press = super::window::read_parent_press(Some(parent));
        if self.ensure_connection(screen).is_ok()
            && let Some(conn) = self.conn.as_mut()
        {
            conn.observe_parent(xid);
            self.last_parent_origin = conn.window_root_origin(xid);
        }
    }

    fn release_serial_guard(&mut self) {
        if let Some(conn) = self.conn.as_mut() {
            conn.unobserve_parent();
        }
        self.parent_xid = None;
        self.last_parent_origin = None;
        self.last_input_serial = None;
        self.last_parent_press = None;
    }

    fn set_waker(&mut self, parent: Option<&WindowHandle>, waker: Option<Rc<dyn Fn()>>) {
        self.custom_waker = waker;
        self.sync_parent_waker(parent);
    }

    fn peek_input_serial(
        &self,
        _parent: Option<&WindowHandle>,
    ) -> Option<(u32, u32, PopupInputKind)> {
        self.last_input_serial
    }

    fn latest_input_serial(
        &mut self,
        parent: Option<&WindowHandle>,
    ) -> Option<(u32, u32, PopupInputKind)> {
        if let Some(press @ (_, kind)) = super::window::read_parent_press(parent)
            && self.last_parent_press != Some(press)
        {
            self.last_parent_press = Some(press);
            self.alloc_input_serial(kind);
        }
        self.last_input_serial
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
        let (root_xid, screen) = crate::platform::x11::window_ids(&window)
            .ok_or(PopupFallbackReason::UnsupportedBackend)?;
        if !has_live_gpu() {
            return Err(PopupFallbackReason::NoSurfaceRenderer);
        }

        self.sync_parent_waker(Some(handle));
        self.parent_xid = Some(root_xid);
        self.ensure_connection(screen)?;
        if let Some(conn) = self.conn.as_mut() {
            conn.observe_parent(root_xid);
            self.last_parent_origin = conn.window_root_origin(root_xid);
        }

        let (owner_xid, parent_origin) =
            self.resolve_parent_xid_and_origin(root_xid, req.parent_popup)?;
        let scale = sanitize_scale_factor(req.scale_factor);
        let probe = anchor_probe_root_point(parent_origin, req.placement.anchor_rect(), scale);
        let (work_area, translucent) = {
            let conn = self.conn.as_ref().ok_or(PopupFallbackReason::BackendError)?;
            (conn.work_area_for_probe(probe), conn.is_translucent())
        };
        let (resolved, effective_shadow_insets) = resolve_x11_popup_geometry_with_shadow(
            req.placement,
            parent_origin,
            work_area,
            scale,
            live_max_texture_dim(),
            req.shadow_insets,
            translucent,
        )
        .ok_or(PopupFallbackReason::InvalidPlacement)?;

        let (xwindow, raw_conn, screen_idx) = {
            let conn = self.conn.as_ref().ok_or(PopupFallbackReason::BackendError)?;
            let xid = conn
                .create_popup_window(owner_xid, resolved.physical_rect, req.passive)
                .ok_or(PopupFallbackReason::BackendError)?;
            (xid, conn.raw_xcb_ptr(), conn.screen())
        };

        // SAFETY: `raw_conn` is our live owned `XCBConnection`, `xwindow` is our freshly
        // created window, and `teardown_popup` guarantees `X11PopupSurface::teardown` executes
        // strictly before `destroy_window` and before `XCBConnection` drops.
        let gpu_surface = match unsafe {
            X11PopupSurface::try_create(raw_conn, screen_idx, xwindow, translucent)
        } {
            Ok(surf) => surf,
            Err(reason) => {
                if let Some(conn) = self.conn.as_ref() {
                    conn.destroy_window(xwindow);
                }
                return Err(reason);
            }
        };

        let grab_attached = req.grab.is_some() && !req.passive;
        let configure_serial = self.alloc_configure_serial();
        let mut state = X11PopupState::Closed;
        let effects = step_lifecycle(
            &mut state,
            X11PopupEvent::BeginOpen {
                physical_rect: resolved.physical_rect,
                logical_rect: resolved.logical_rect,
                scale_factor: resolved.scale_factor,
                configure_serial,
                grab_attached,
                passive: req.passive,
            },
        );

        self.popups.insert(
            req.id,
            X11PopupEntry {
                surface: Some(gpu_surface),
                state,
                xwindow,
                parent_popup: req.parent_popup,
                placement: *req.placement,
                translucent,
                requested_shadow_insets: req.shadow_insets,
                effective_shadow_insets,
                dismiss_on_escape: req.dismiss_on_escape,
                dismiss_on_outside_click: req.dismiss_on_outside_click,
            },
        );
        self.window_to_id.insert(xwindow, req.id);
        self.creation_order.push(req.id);
        self.sync_socket_watch();

        for effect in effects {
            if let X11PopupEffect::EmitConfigured { rect, serial } = effect {
                self.push_event(BackendEvent::PreferredScale {
                    id: req.id,
                    scale_factor: resolved.scale_factor,
                });
                self.push_event(BackendEvent::Configured {
                    id: req.id,
                    serial,
                    rect,
                });
            }
        }
        self.wake_ui();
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
        if self.display_dead {
            return Err(PopupFallbackReason::BackendError);
        }
        let root_xid = parent
            .and_then(WindowHandle::native_window)
            .and_then(|w| crate::platform::x11::window_ids(&w))
            .map(|(xid, _)| xid)
            .or(self.parent_xid)
            .ok_or(PopupFallbackReason::ParentNotAvailable)?;
        let (parent_popup, max_dim, req_bleed, translucent) = {
            let entry = self
                .popups
                .get(&id)
                .filter(|e| e.state.is_open())
                .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
            (
                entry.parent_popup,
                entry.max_dim(),
                entry.requested_shadow_insets,
                entry.translucent,
            )
        };

        let (_, parent_origin) = self.resolve_parent_xid_and_origin(root_xid, parent_popup)?;
        let scale = sanitize_scale_factor(scale_factor);
        let probe = anchor_probe_root_point(parent_origin, placement.anchor_rect(), scale);
        let work_area = self
            .conn
            .as_ref()
            .ok_or(PopupFallbackReason::BackendError)?
            .work_area_for_probe(probe);
        let (resolved, effective_bleed) = resolve_x11_popup_geometry_with_shadow(
            placement,
            parent_origin,
            work_area,
            scale,
            max_dim,
            req_bleed,
            translucent,
        )
        .ok_or(PopupFallbackReason::InvalidPlacement)?;

        let configure_serial = self.alloc_configure_serial();
        let (xwindow, effects) = {
            let entry = self
                .popups
                .get_mut(&id)
                .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
            entry.placement = *placement;
            entry.effective_shadow_insets = effective_bleed;
            let eff = step_lifecycle(
                &mut entry.state,
                X11PopupEvent::Reposition {
                    physical_rect: resolved.physical_rect,
                    logical_rect: resolved.logical_rect,
                    scale_factor: resolved.scale_factor,
                    token,
                    configure_serial,
                },
            );
            (entry.xwindow, eff)
        };

        for effect in effects {
            match effect {
                X11PopupEffect::ConfigureGeometry { rect } => {
                    if let Some(conn) = self.conn.as_ref() {
                        conn.configure_geometry(xwindow, rect, true);
                    }
                }
                X11PopupEffect::EmitRepositioned { token } => {
                    self.push_event(BackendEvent::Repositioned { id, token });
                }
                X11PopupEffect::EmitConfigured { rect, serial } => {
                    self.push_event(BackendEvent::Configured { id, serial, rect });
                }
                _ => {}
            }
        }
        self.wake_ui();
        Ok(())
    }

    fn set_buffer_scale(
        &mut self,
        id: PopupId,
        scale_factor: f32,
    ) -> Result<(), PopupFallbackReason> {
        let scale = sanitize_scale_factor(scale_factor);
        let Some((
            xwindow,
            is_open,
            current_phys,
            logical_rect,
            old_scale,
            max_dim,
            old_bleed,
            req_bleed,
        )) = self.popups.get(&id).and_then(|e| {
            Some((
                e.xwindow,
                e.state.is_open(),
                e.state.physical_rect()?,
                e.state.logical_rect()?,
                e.state.scale_factor()?,
                e.max_dim(),
                e.effective_shadow_insets,
                if e.translucent { e.requested_shadow_insets } else { 0.0 },
            ))
        })
        else {
            return Ok(());
        };
        let (new_phys, next_bleed) = rescale_x11_popup_rect_with_shadow(
            current_phys,
            (logical_rect.width(), logical_rect.height()),
            old_scale,
            scale,
            max_dim,
            old_bleed,
            req_bleed,
        );
        let effects = {
            let Some(entry) = self.popups.get_mut(&id) else {
                return Ok(());
            };
            entry.effective_shadow_insets = next_bleed;
            step_lifecycle(
                &mut entry.state,
                X11PopupEvent::ScaleChanged {
                    physical_rect: new_phys,
                    scale_factor: scale,
                },
            )
        };
        for effect in effects {
            if let X11PopupEffect::ConfigureGeometry { rect } = effect
                && !self.display_dead
                && let Some(conn) = self.conn.as_ref()
            {
                conn.configure_geometry(xwindow, rect, is_open);
            }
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

    fn destroy(&mut self, id: PopupId) {
        self.teardown_popup(id, false);
    }

    fn drain_events(&mut self) -> Vec<BackendEvent> {
        let mut raw = Vec::new();
        if !self.display_dead
            && let Some(conn) = self.conn.as_ref()
            && conn.poll_events(&mut raw).is_err()
        {
            self.display_dead = true;
            self.push_event(BackendEvent::DisplayLost);
        }
        for ev in raw {
            self.dispatch_xevent(ev);
        }
        let out: Vec<BackendEvent> = self.pending.drain(..).collect();
        if self.pending.capacity() > 64 {
            self.pending.shrink_to(16);
        }
        out
    }

    fn shutdown(&mut self) {
        let ids: Vec<PopupId> = self.creation_order.iter().copied().rev().collect();
        for id in ids {
            self.teardown_popup(id, false);
        }
        self.apply_grab_event(X11GrabEvent::ReleaseAll);
        self.release_serial_guard();
        self.conn = None;
        self.parent_waker = None;
        self.custom_waker = None;
        self.pending.clear();
    }
}

impl Drop for X11PopupBackend {
    fn drop(&mut self) {
        self.shutdown();
    }
}
