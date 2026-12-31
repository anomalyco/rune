//! Runtime Wayland / X11 [`PopupBackend`] selector for [`super::PopupHost`] on Linux and BSD
//! builds with the `x11` feature enabled.

use std::rc::Rc;

use crate::WindowHandle;
use crate::runtime::RuntimeCore;

use super::super::placement::PopupPlacement;
use super::super::types::{PopupAnchorRect, PopupFallbackReason, PopupId, PopupInputKind};
use super::super::x11::{X11PopupBackend, is_supported_for_window};
use super::backend::{
    BackendEvent, BackendOpenRequest, PopupBackend, PresentOutcome, WaylandBackend,
};

enum UnixActiveBackend {
    Wayland(WaylandBackend),
    X11(X11PopupBackend),
}

impl UnixActiveBackend {
    fn as_ref(&self) -> &dyn PopupBackend {
        match self {
            Self::Wayland(b) => b,
            Self::X11(b) => b,
        }
    }

    fn as_mut(&mut self) -> &mut dyn PopupBackend {
        match self {
            Self::Wayland(b) => b,
            Self::X11(b) => b,
        }
    }
}

/// Switches lazily between [`WaylandBackend`] and [`X11PopupBackend`] based on the bound parent
/// [`WindowHandle`]'s native windowing backend.
#[doc(hidden)] pub struct UnixDesktopBackend {
    host_id: u64,
    active: UnixActiveBackend,
    custom_waker: Option<Rc<dyn Fn()>>,
}

impl UnixDesktopBackend {
    #[doc(hidden)] pub fn new(host_id: u64) -> Self {
        Self {
            host_id,
            active: UnixActiveBackend::Wayland(WaylandBackend::new(host_id)),
            custom_waker: None,
        }
    }

    fn ensure_backend_for_parent(&mut self, parent: &WindowHandle) {
        let is_x11 = parent
            .native_window()
            .is_some_and(|w| crate::platform::x11::window_ids(&w).is_some());
        match (&self.active, is_x11) {
            (UnixActiveBackend::Wayland(_), true) => {
                self.active.as_mut().shutdown();
                let mut x11 = X11PopupBackend::new(self.host_id);
                if let Some(waker) = self.custom_waker.clone() {
                    x11.set_waker(Some(parent), Some(waker));
                }
                self.active = UnixActiveBackend::X11(x11);
            }
            (UnixActiveBackend::X11(_), false) => {
                self.active.as_mut().shutdown();
                let mut wl = WaylandBackend::new(self.host_id);
                if let Some(waker) = self.custom_waker.clone() {
                    wl.set_waker(Some(parent), Some(waker));
                }
                self.active = UnixActiveBackend::Wayland(wl);
            }
            _ => {}
        }
    }
}

impl PopupBackend for UnixDesktopBackend {
    fn is_supported(&self, parent: Option<&WindowHandle>, scale_factor: f32) -> bool {
        if let Some(window) = parent.and_then(WindowHandle::native_window)
            && crate::platform::x11::window_ids(&window).is_some()
        {
            return is_supported_for_window(&window);
        }
        self.active.as_ref().is_supported(parent, scale_factor)
    }

    fn needs_runtime(&self) -> bool {
        self.active.as_ref().needs_runtime()
    }

    fn attach_parent(&mut self, parent: &WindowHandle) {
        self.ensure_backend_for_parent(parent);
        self.active.as_mut().attach_parent(parent);
    }

    fn attach_overlay(&mut self, overlay: std::sync::Arc<rune_host::overlay::SharedCore>) {
        if matches!(self.active, UnixActiveBackend::X11(_)) {
            self.active.as_mut().shutdown();
            let mut wl = WaylandBackend::new(self.host_id);
            if let Some(waker) = self.custom_waker.clone() {
                wl.set_waker(None, Some(waker));
            }
            self.active = UnixActiveBackend::Wayland(wl);
        }
        self.active.as_mut().attach_overlay(overlay);
    }

    fn release_serial_guard(&mut self) {
        self.active.as_mut().release_serial_guard();
    }

    fn set_waker(&mut self, parent: Option<&WindowHandle>, waker: Option<Rc<dyn Fn()>>) {
        self.custom_waker = waker.clone();
        self.active.as_mut().set_waker(parent, waker);
    }

    fn peek_input_serial(
        &self,
        parent: Option<&WindowHandle>,
    ) -> Option<(u32, u32, PopupInputKind)> {
        self.active.as_ref().peek_input_serial(parent)
    }

    fn latest_input_serial(
        &mut self,
        parent: Option<&WindowHandle>,
    ) -> Option<(u32, u32, PopupInputKind)> {
        if let Some(handle) = parent {
            self.ensure_backend_for_parent(handle);
        }
        self.active.as_mut().latest_input_serial(parent)
    }

    fn open(
        &mut self,
        parent: Option<&WindowHandle>,
        req: BackendOpenRequest<'_>,
    ) -> Result<bool, PopupFallbackReason> {
        if let Some(handle) = parent {
            self.ensure_backend_for_parent(handle);
        }
        self.active.as_mut().open(parent, req)
    }

    fn commit_configured(
        &mut self,
        id: PopupId,
        serial: u32,
        rect: PopupAnchorRect,
        scale_factor: f32,
        rt: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        self.active
            .as_mut()
            .commit_configured(id, serial, rect, scale_factor, rt)
    }

    fn present_frame(
        &mut self,
        id: PopupId,
        rect: PopupAnchorRect,
        scale_factor: f32,
        rt: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        self.active
            .as_mut()
            .present_frame(id, rect, scale_factor, rt)
    }

    fn reposition(
        &mut self,
        parent: Option<&WindowHandle>,
        id: PopupId,
        placement: &PopupPlacement,
        scale_factor: f32,
        token: u32,
    ) -> Result<(), PopupFallbackReason> {
        self.active
            .as_mut()
            .reposition(parent, id, placement, scale_factor, token)
    }

    fn set_buffer_scale(
        &mut self,
        id: PopupId,
        scale_factor: f32,
    ) -> Result<(), PopupFallbackReason> {
        self.active.as_mut().set_buffer_scale(id, scale_factor)
    }

    fn compositor_manages_grab_dismiss(&self) -> bool {
        self.active.as_ref().compositor_manages_grab_dismiss()
    }

    fn is_frame_pending(&self, id: PopupId) -> bool {
        self.active.as_ref().is_frame_pending(id)
    }

    fn supports_transparency(&self, id: PopupId) -> bool {
        self.active.as_ref().supports_transparency(id)
    }

    fn effective_shadow_insets(&self, id: PopupId) -> f32 {
        self.active.as_ref().effective_shadow_insets(id)
    }

    fn create_a11y_adapter(
        &mut self,
        _id: PopupId,
        wake: crate::Waker,
    ) -> Option<crate::a11y_host::Adapter> {
        crate::a11y_host::Adapter::windowless(wake)
    }

    fn set_drop_interest(
        &mut self,
        id: PopupId,
        interest: super::backend::PopupDropInterest,
        wake: Option<crate::Waker>,
    ) {
        self.active.as_mut().set_drop_interest(id, interest, wake);
    }

    fn set_drop_feedback(&mut self, id: PopupId, feedback: Option<&crate::el::DropFeedback>) {
        self.active.as_mut().set_drop_feedback(id, feedback);
    }

    fn finish_drop(
        &mut self,
        id: PopupId,
        action: Option<rune_transfer::drag_out::DragOperation>,
    ) {
        self.active.as_mut().finish_drop(id, action);
    }

    fn destroy(&mut self, id: PopupId) {
        self.active.as_mut().destroy(id);
    }

    fn drain_events(&mut self) -> Vec<BackendEvent> {
        self.active.as_mut().drain_events()
    }

    fn shutdown(&mut self) {
        self.active.as_mut().shutdown();
        self.custom_waker = None;
    }
}
