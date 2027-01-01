//! [`PopupBackend`] implementation for macOS using non-activating `NSPanel` child windows and
//! Metal `CAMetalLayer` surfaces sharing the parent window's live [`Gpu`](crate::render::Gpu).

use std::cell::RefCell;
use std::rc::Rc;

use rune_objc::app_kit::{NSApplication, NSEventType, NSWindow};
use rune_objc::foundation::NSThread;
use rune_objc::{Retained, Weak};
use rune_core::fx::FxHashMap;

use super::geometry::{
    MacScreenMetrics, ResolvedMacPopupFrame, parent_local_to_screen_top_left,
    physical_drawable_size, pick_screen_for_anchor, resolve_macos_popup_frame,
};
use super::input::{MacPopupMailbox, MacPopupMonitors, PanelHitEntry, ParentWindowObservers};
use super::lifecycle::{self, PanelEffect, PanelEvent, PanelLifecycle};
use super::panel::{NativePopupPanel, query_screen_metrics, window_content_origin_top_left};
use super::surface::{MacPopupSurface, has_surface_renderer};
use crate::WindowHandle;
use crate::platform::macos::geometry::rune_ns_window;
use crate::popup::{
    BackendEvent, BackendOpenRequest, PopupAnchorRect, PopupBackend, PopupFallbackReason, PopupId,
    PopupInputKind, PopupPlacement, PresentOutcome, sanitize_scale_factor, sanitize_shadow_insets,
};
use crate::runtime::RuntimeCore;

struct MacPopupEntry {
    // Field declaration order guarantees `surface` is dropped strictly before `panel` even on
    // implicit drop, mirroring the explicit `PanelLifecycle` teardown order.
    lifecycle: PanelLifecycle,
    surface: Option<MacPopupSurface>,
    panel: NativePopupPanel,
    parent_window: Retained<NSWindow>,
    parent_popup: Option<PopupId>,
    resolved: ResolvedMacPopupFrame,
    shadow_insets: f32,
    grab_attached: bool,
    dismiss_on_escape: bool,
    drop_target: Option<crate::platform::macos::drop::DropTarget>,
}

/// Native macOS `NSPanel` + Metal [`PopupBackend`] owned by [`crate::popup::PopupHost`].
#[doc(hidden)] pub struct MacPopupBackend {
    _host_id: u64,
    next_configure_serial: u32,
    last_input_serial: Option<(u32, u32, PopupInputKind)>,
    custom_waker: Option<Rc<dyn Fn()>>,
    parent_observers: Option<ParentWindowObservers>,
    monitors: Option<MacPopupMonitors>,
    mailbox: Rc<RefCell<MacPopupMailbox>>,
    /// Keyed by trusted internal `PopupId`s (`u64`), so Fx-hashed.
    entries: FxHashMap<PopupId, MacPopupEntry>,
    order: Vec<PopupId>,
}

impl MacPopupBackend {
    #[doc(hidden)] pub fn new(host_id: u64) -> Self {
        Self {
            _host_id: host_id,
            next_configure_serial: 1,
            last_input_serial: None,
            custom_waker: None,
            parent_observers: None,
            monitors: None,
            mailbox: Rc::new(RefCell::new(MacPopupMailbox::default())),
            entries: FxHashMap::default(),
            order: Vec::new(),
        }
    }

    fn alloc_configure_serial(&mut self) -> u32 {
        let s = self.next_configure_serial;
        self.next_configure_serial = self.next_configure_serial.wrapping_add(1).max(1);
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

    fn sync_monitors(&mut self) {
        let has_panels = self.mailbox.borrow().has_live_panels();
        if has_panels && self.monitors.is_none() {
            self.monitors = Some(MacPopupMonitors::install(self.mailbox.clone()));
        } else if !has_panels {
            self.monitors = None;
        }
    }

    fn resolve_parent_context(
        &self,
        parent: Option<&WindowHandle>,
        parent_popup: Option<PopupId>,
    ) -> Result<(Retained<NSWindow>, (f32, f32)), PopupFallbackReason> {
        if let Some(parent_id) = parent_popup {
            let entry = self
                .entries
                .get(&parent_id)
                .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
            let origin = (
                entry.resolved.global_top_left.x(),
                entry.resolved.global_top_left.y(),
            );
            return Ok((entry.panel.retained_ns_window(), origin));
        }
        let handle = parent.ok_or(PopupFallbackReason::ParentNotAvailable)?;
        let winit_win = handle
            .native_window()
            .ok_or(PopupFallbackReason::ParentNotAvailable)?;
        let ns_win = rune_ns_window(&winit_win).ok_or(PopupFallbackReason::ParentNotAvailable)?;
        let origin = window_content_origin_top_left(&ns_win)
            .ok_or(PopupFallbackReason::ParentNotAvailable)?;
        Ok((ns_win, origin))
    }

    fn pick_screen(
        parent_window: &NSWindow,
        anchor_global_top_left: PopupAnchorRect,
        fallback_scale: f32,
    ) -> Option<MacScreenMetrics> {
        let screens = query_screen_metrics();
        if let Some(picked) = pick_screen_for_anchor(anchor_global_top_left, &screens) {
            return Some(picked);
        }
        let screen = parent_window.screen()?;
        let primary_height = screens
            .first()
            .map_or_else(|| screen.frame().size.height, |s| s.primary_height);
        let scale = sanitize_scale_factor(screen.backing_scale_factor() as f32);
        let backing_scale = if scale > 0.0 {
            scale
        } else {
            sanitize_scale_factor(fallback_scale)
        };
        Some(MacScreenMetrics {
            primary_height,
            frame: super::panel::ns_rect_to_appkit(screen.frame()),
            visible_frame: super::panel::ns_rect_to_appkit(screen.visible_frame()),
            backing_scale,
        })
    }

    fn run_close_lifecycle(&mut self, id: PopupId) {
        let Some(mut entry) = self.entries.remove(&id) else {
            return;
        };
        self.order.retain(|live| *live != id);
        self.mailbox.borrow_mut().unregister_panel(id);
        if entry.drop_target.take().is_some() {
            entry.panel.clear_drag_destination();
        }

        // Drive explicit `PanelLifecycle` teardown strictly in order:
        // `DropGpuSurface` -> `DetachChildWindow` (if attached) -> `OrderOutAndClosePanel`.
        let mut effects = lifecycle::step(&mut entry.lifecycle, PanelEvent::BeginClose);
        while let Some(effect) = effects.into_iter().next() {
            effects = match effect {
                PanelEffect::DropGpuSurface => {
                    if let Some(mut surface) = entry.surface.take() {
                        surface.teardown();
                    }
                    lifecycle::step(&mut entry.lifecycle, PanelEvent::SurfaceDropped)
                }
                PanelEffect::DetachChildWindow => {
                    entry.panel.detach_from_parent(&entry.parent_window);
                    lifecycle::step(&mut entry.lifecycle, PanelEvent::ChildDetached)
                }
                PanelEffect::OrderOutAndClosePanel => {
                    entry.panel.order_out_and_close();
                    lifecycle::step(&mut entry.lifecycle, PanelEvent::PanelClosed)
                }
                _ => crate::machine::Effects::none(),
            };
        }
        debug_assert!(entry.surface.is_none());
        debug_assert!(entry.lifecycle.is_closed());
        self.sync_monitors();
    }

    #[allow(unsafe_code)]
    fn current_appkit_press_serial(&mut self) -> Option<(u32, u32, PopupInputKind)> {
        // SAFETY: Caller verified `NSThread::is_main_thread()`.
        let app = unsafe { NSApplication::shared_application() };
        let ev = app.current_event()?;
        let kind = match ev.event_type() {
            NSEventType::LeftMouseDown
            | NSEventType::RightMouseDown
            | NSEventType::OtherMouseDown
            | NSEventType::LeftMouseUp
            | NSEventType::RightMouseUp
            | NSEventType::OtherMouseUp => PopupInputKind::Pointer,
            NSEventType::KeyDown | NSEventType::KeyUp => PopupInputKind::Keyboard,
            _ => return self.last_input_serial,
        };
        let ts_bits = ev.timestamp().to_bits();
        let raw = ((ts_bits ^ (ts_bits >> 32)) as u32).max(1);
        let serial = (0, raw, kind);
        self.last_input_serial = Some(serial);
        Some(serial)
    }
}

impl PopupBackend for MacPopupBackend {
    fn is_supported(&self, parent: Option<&WindowHandle>, _scale_factor: f32) -> bool {
        if !NSThread::is_main_thread() {
            return false;
        }
        let Some(winit_win) = parent.and_then(WindowHandle::native_window) else {
            return false;
        };
        rune_ns_window(&winit_win).is_some() && has_surface_renderer()
    }

    fn needs_runtime(&self) -> bool {
        true
    }

    fn attach_parent(&mut self, parent: &WindowHandle) {
        self.parent_observers = None;
        let waker = self.effective_waker(Some(parent));
        self.mailbox.borrow_mut().set_waker(waker);
        if !NSThread::is_main_thread() {
            return;
        }
        if let Some(winit_win) = parent.native_window()
            && let Some(ns_win) = rune_ns_window(&winit_win)
        {
            self.parent_observers = Some(ParentWindowObservers::install(
                &ns_win,
                self.mailbox.clone(),
            ));
        }
    }

    fn release_serial_guard(&mut self) {
        self.parent_observers = None;
        self.last_input_serial = None;
    }

    fn set_waker(&mut self, parent: Option<&WindowHandle>, waker: Option<Rc<dyn Fn()>>) {
        self.custom_waker = waker;
        let effective = self.effective_waker(parent);
        self.mailbox.borrow_mut().set_waker(effective);
    }

    fn peek_input_serial(
        &self,
        _parent: Option<&WindowHandle>,
    ) -> Option<(u32, u32, PopupInputKind)> {
        self.last_input_serial
    }

    fn latest_input_serial(
        &mut self,
        _parent: Option<&WindowHandle>,
    ) -> Option<(u32, u32, PopupInputKind)> {
        if !NSThread::is_main_thread() {
            return None;
        }
        self.current_appkit_press_serial()
    }

    #[allow(unsafe_code)]
    fn open(
        &mut self,
        parent: Option<&WindowHandle>,
        req: BackendOpenRequest<'_>,
    ) -> Result<bool, PopupFallbackReason> {
        if let Some(parent_id) = req.parent_popup {
            if !self.entries.contains_key(&parent_id) {
                return Err(PopupFallbackReason::ParentPopupNotMapped);
            }
        } else if parent.and_then(WindowHandle::native_window).is_none() {
            return Err(PopupFallbackReason::ParentNotAvailable);
        }
        if !NSThread::is_main_thread() {
            return Err(PopupFallbackReason::OffUiThread);
        }
        if !has_surface_renderer() {
            return Err(PopupFallbackReason::NoSurfaceRenderer);
        }
        let (parent_window, parent_origin) =
            self.resolve_parent_context(parent, req.parent_popup)?;
        let anchor_global =
            parent_local_to_screen_top_left(parent_origin, req.placement.anchor_rect());
        let screen = Self::pick_screen(&parent_window, anchor_global, req.scale_factor)
            .ok_or(PopupFallbackReason::ParentNotAvailable)?;
        let max_dim = crate::window::max_surface_dim(crate::render::live_surface_gpu().as_deref());
        let shadow_insets = sanitize_shadow_insets(req.shadow_insets);
        let resolved = resolve_macos_popup_frame(
            req.placement,
            parent_origin,
            screen,
            max_dim,
            shadow_insets,
        )
        .ok_or(PopupFallbackReason::InvalidPlacement)?;

        let panel = NativePopupPanel::new(resolved.appkit_frame, req.passive, req.native_shadow)
            .ok_or(PopupFallbackReason::BackendError)?;

        // SAFETY: `panel.view()` is a live layer-backed `NSView` on the AppKit main thread, and
        // `MacPopupEntry` + `run_close_lifecycle` guarantee `surface.teardown()` runs strictly
        // before `removeChildWindow` / `orderOut` / `close`.
        let surface = match unsafe { MacPopupSurface::try_create(panel.view(), resolved.scale_factor) } {
            Ok(surface) => surface,
            Err(reason) => {
                panel.order_out_and_close();
                return Err(reason);
            }
        };

        let configure_serial = self.alloc_configure_serial();
        let mut lc = PanelLifecycle::Closed;
        let effects = lifecycle::step(
            &mut lc,
            PanelEvent::Open {
                configure_serial,
                passive: req.passive,
            },
        );

        let waker = self.effective_waker(parent);
        {
            let mut mb = self.mailbox.borrow_mut();
            mb.set_waker(waker);
            for effect in effects {
                if let PanelEffect::EmitConfigured { serial } = effect {
                    mb.push(BackendEvent::Configured {
                        id: req.id,
                        serial,
                        rect: resolved.parent_local_rect,
                    });
                    mb.push(BackendEvent::PreferredScale {
                        id: req.id,
                        scale_factor: resolved.scale_factor,
                    });
                }
            }
            mb.wake();
        }

        let grab_attached = req.grab.is_some();
        self.entries.insert(
            req.id,
            MacPopupEntry {
                lifecycle: lc,
                surface: Some(surface),
                panel,
                parent_window,
                parent_popup: req.parent_popup,
                resolved,
                shadow_insets,
                grab_attached,
                dismiss_on_escape: req.dismiss_on_escape,
                drop_target: None,
            },
        );
        self.order.push(req.id);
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
        let entry = self
            .entries
            .get_mut(&id)
            .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
        let is_initial = entry.lifecycle.is_opening();
        let surface = entry
            .surface
            .as_mut()
            .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
        let max_dim = surface.max_texture_dim();
        let pad = entry.shadow_insets * 2.0;
        let phys_size =
            physical_drawable_size(rect.width() + pad, rect.height() + pad, scale_factor, max_dim)
                .ok_or(PopupFallbackReason::InvalidPlacement)?;

        if !is_initial {
            entry.panel.set_frame(entry.resolved.appkit_frame);
        }
        let outcome = surface.configure_and_present(phys_size, scale_factor, rt, is_initial)?;
        if outcome != PresentOutcome::Presented {
            return Ok(outcome);
        }

        let effects = lifecycle::step(
            &mut entry.lifecycle,
            PanelEvent::FrameCommitted {
                configure_serial: serial,
            },
        );
        let mut attached_now = false;
        for effect in effects {
            match effect {
                PanelEffect::AttachChildAndOrderFront => {
                    entry.panel.attach_and_show(&entry.parent_window);
                    attached_now = true;
                }
                PanelEffect::ApplyPanelFrame => {
                    entry.panel.set_frame(entry.resolved.appkit_frame);
                }
                _ => {}
            }
        }
        if attached_now {
            let win_retained = entry.panel.retained_ns_window();
            let hit_entry = PanelHitEntry {
                id,
                window_number: entry.panel.window_number(),
                window: Weak::from_retained(&win_retained),
                passive: entry.panel.is_passive(),
                grabbed: entry.grab_attached,
                dismiss_on_escape: entry.dismiss_on_escape,
            };
            self.mailbox.borrow_mut().register_panel(hit_entry);
            self.sync_monitors();
        }
        Ok(PresentOutcome::Presented)
    }

    fn present_frame(
        &mut self,
        id: PopupId,
        rect: PopupAnchorRect,
        scale_factor: f32,
        rt: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        let rt = rt.ok_or(PopupFallbackReason::NoSurfaceRenderer)?;
        let entry = self
            .entries
            .get_mut(&id)
            .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
        let surface = entry
            .surface
            .as_mut()
            .ok_or(PopupFallbackReason::SurfaceCreationFailed)?;
        let max_dim = surface.max_texture_dim();
        let pad = entry.shadow_insets * 2.0;
        let phys_size =
            physical_drawable_size(rect.width() + pad, rect.height() + pad, scale_factor, max_dim)
                .ok_or(PopupFallbackReason::InvalidPlacement)?;
        surface.configure_and_present(phys_size, scale_factor, rt, false)
    }

    fn reposition(
        &mut self,
        parent: Option<&WindowHandle>,
        id: PopupId,
        placement: &PopupPlacement,
        scale_factor: f32,
        token: u32,
    ) -> Result<(), PopupFallbackReason> {
        if !NSThread::is_main_thread() {
            return Err(PopupFallbackReason::OffUiThread);
        }
        let (parent_popup, max_dim, shadow_insets) = {
            let entry = self
                .entries
                .get(&id)
                .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
            let dim = entry
                .surface
                .as_ref()
                .map_or(8192, MacPopupSurface::max_texture_dim);
            (entry.parent_popup, dim, entry.shadow_insets)
        };
        let (parent_window, parent_origin) =
            self.resolve_parent_context(parent, parent_popup)?;
        let anchor_global = parent_local_to_screen_top_left(parent_origin, placement.anchor_rect());
        let screen = Self::pick_screen(&parent_window, anchor_global, scale_factor)
            .ok_or(PopupFallbackReason::ParentNotAvailable)?;
        let resolved =
            resolve_macos_popup_frame(placement, parent_origin, screen, max_dim, shadow_insets)
                .ok_or(PopupFallbackReason::InvalidPlacement)?;

        let configure_serial = self.alloc_configure_serial();
        let entry = self
            .entries
            .get_mut(&id)
            .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
        entry.resolved = resolved;
        let effects = lifecycle::step(
            &mut entry.lifecycle,
            PanelEvent::Reposition {
                token,
                configure_serial,
            },
        );
        let mut mb = self.mailbox.borrow_mut();
        for effect in effects {
            if let PanelEffect::EmitRepositionedAndConfigured { token, serial } = effect {
                mb.push(BackendEvent::Repositioned { id, token });
                mb.push(BackendEvent::Configured {
                    id,
                    serial,
                    rect: resolved.parent_local_rect,
                });
            }
        }
        mb.wake();
        Ok(())
    }

    fn set_buffer_scale(
        &mut self,
        id: PopupId,
        scale_factor: f32,
    ) -> Result<(), PopupFallbackReason> {
        let Some(entry) = self.entries.get_mut(&id) else {
            return Ok(());
        };
        let effects = lifecycle::step(
            &mut entry.lifecycle,
            PanelEvent::ScaleChanged { scale_factor },
        );
        for effect in effects {
            if let PanelEffect::SyncBackingScale(scale) = effect {
                entry.resolved.scale_factor = scale;
                if let Some(surface) = entry.surface.as_mut() {
                    surface.sync_scale(scale);
                }
            }
        }
        Ok(())
    }

    fn supports_transparency(&self, id: PopupId) -> bool {
        self.entries.contains_key(&id)
    }

    fn effective_shadow_insets(&self, id: PopupId) -> f32 {
        self.entries.get(&id).map_or(0.0, |e| e.shadow_insets)
    }

    fn create_a11y_adapter(
        &mut self,
        id: PopupId,
        wake: crate::Waker,
    ) -> Option<crate::a11y_host::Adapter> {
        if !NSThread::is_main_thread() {
            return None;
        }
        self.entries.get(&id)?.panel.create_a11y_adapter(wake)
    }

    fn set_drop_interest(
        &mut self,
        id: PopupId,
        interest: crate::popup::host::backend::PopupDropInterest,
        _wake: Option<crate::Waker>,
    ) {
        if !NSThread::is_main_thread() {
            return;
        }
        let Some(entry) = self.entries.get_mut(&id) else {
            return;
        };
        if interest.is_empty() || entry.panel.is_passive() {
            if entry.drop_target.take().is_some() {
                entry.panel.clear_drag_destination();
            }
            return;
        }
        if entry.drop_target.is_some() {
            return;
        }
        let mb = Rc::downgrade(&self.mailbox);
        let on_step: Rc<dyn Fn()> = Rc::new(move || {
            let waker = mb
                .upgrade()
                .and_then(|m| m.try_borrow().ok().and_then(|b| b.cloned_waker()));
            if let Some(w) = waker {
                w();
            }
        });
        entry.drop_target = entry.panel.install_drag_destination(Some(on_step));
    }

    fn set_drop_feedback(&mut self, id: PopupId, feedback: Option<&crate::el::DropFeedback>) {
        let Some(fb) = feedback else {
            return;
        };
        let Some(guard) = self.entries.get(&id).and_then(|e| e.drop_target.as_ref()) else {
            return;
        };
        crate::platform::macos::drop::set_feedback_for_key(
            guard.key,
            fb.accepted_operations(),
            fb.operation(),
        );
    }

    fn destroy(&mut self, id: PopupId) {
        self.run_close_lifecycle(id);
    }

    fn drain_events(&mut self) -> Vec<BackendEvent> {
        let mut events = self.mailbox.borrow_mut().drain();
        for &id in &self.order {
            let Some(guard) = self.entries.get(&id).and_then(|e| e.drop_target.as_ref()) else {
                continue;
            };
            for step in crate::platform::macos::drop::take_key(guard.key) {
                events.push(BackendEvent::FileDrop {
                    id,
                    step: Box::new(step),
                });
            }
        }
        events
    }

    fn shutdown(&mut self) {
        while let Some(id) = self.order.pop() {
            self.run_close_lifecycle(id);
        }
        self.monitors = None;
        self.parent_observers = None;
        self.custom_waker = None;
        self.mailbox.borrow_mut().set_waker(None);
    }
}

impl Drop for MacPopupBackend {
    fn drop(&mut self) {
        self.shutdown();
    }
}
