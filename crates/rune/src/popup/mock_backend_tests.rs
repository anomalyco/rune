//! Shared deterministic `MockBackend` and helpers for `PopupHost` unit tests.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use rune_core::fx::{FxHashMap, FxHashSet};

use crate::WindowHandle;
use crate::runtime::RuntimeCore;
use crate::time::Instant;

use super::super::host::{BackendEvent, BackendOpenRequest, PopupBackend, PresentOutcome};
use super::super::{
    PopupAnchorRect, PopupFallbackReason, PopupHost, PopupId, PopupInputKind, PopupPlacement,
};

#[derive(Clone, Debug, PartialEq)]
pub(super) enum MockOp {
    Open {
        id: PopupId,
        parent_popup: Option<PopupId>,
        scale: f32,
        grab: Option<(u32, u32)>,
        passive: bool,
        native_shadow: bool,
        shadow_insets: f32,
    },
    CommitConfigured {
        id: PopupId,
        serial: u32,
        width: f32,
        height: f32,
        scale: f32,
        instances: usize,
    },
    PresentFrame {
        id: PopupId,
        width: f32,
        height: f32,
        scale: f32,
        instances: usize,
    },
    Reposition {
        id: PopupId,
        token: u32,
        size: (f32, f32),
        scale: f32,
    },
    SetBufferScale {
        id: PopupId,
        scale: f32,
    },
    ReleaseSerialGuard,
    SurfaceDropped(PopupId),
    Destroy(PopupId),
    Shutdown,
}

#[derive(Default)]
pub(super) struct MockShared {
    pub(super) supported: bool,
    pub(super) supports_transparency: bool,
    pub(super) effective_insets: FxHashMap<PopupId, f32>,
    pub(super) needs_runtime: bool,
    pub(super) ops: Vec<MockOp>,
    pub(super) destroyed: Vec<PopupId>,
    pub(super) pending_events: VecDeque<BackendEvent>,
    pub(super) latest_wire_serial: Option<(u32, u32, PopupInputKind)>,
    pub(super) peek_wire_serial: Option<(u32, u32, PopupInputKind)>,
    pub(super) force_open_error: Option<PopupFallbackReason>,
    pub(super) force_commit_error: Option<PopupFallbackReason>,
    pub(super) force_present_error: Option<PopupFallbackReason>,
    pub(super) force_scale_error: Option<PopupFallbackReason>,
    pub(super) defer_commit: bool,
    pub(super) defer_present: bool,
    pub(super) defer_for_frame_cb: bool,
    pub(super) frame_pending: FxHashSet<PopupId>,
    pub(super) last_families: Option<(String, String)>,
    pub(super) last_system_dark: Option<bool>,
    pub(super) last_srgb_blend: Option<bool>,
    pub(super) last_env_scale: Option<f32>,
    pub(super) last_instances: usize,
    pub(super) last_first_rect: Option<[f32; 4]>,
    pub(super) drop_grab_on_open: bool,
    pub(super) compositor_manages_grab_dismiss: bool,
    pub(super) reposition_error: Option<PopupFallbackReason>,
    pub(super) waker_set_count: usize,
    pub(super) has_waker: bool,
    pub(super) serial_guard_held: bool,
    pub(super) serial_guard_releases: usize,
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    pub(super) drop_interests: Vec<(PopupId, super::super::host::backend::PopupDropInterest)>,
}

pub(super) struct MockBackend {
    shared: Rc<RefCell<MockShared>>,
}

impl MockBackend {
    pub(super) fn create() -> (Box<dyn PopupBackend>, Rc<RefCell<MockShared>>) {
        let shared = Rc::new(RefCell::new(MockShared {
            supported: true,
            supports_transparency: true,
            ..Default::default()
        }));
        (
            Box::new(Self {
                shared: shared.clone(),
            }),
            shared,
        )
    }
}

impl PopupBackend for MockBackend {
    fn is_supported(&self, _: Option<&WindowHandle>, _: f32) -> bool {
        self.shared.borrow().supported
    }
    fn needs_runtime(&self) -> bool {
        self.shared.borrow().needs_runtime
    }
    fn attach_parent(&mut self, _: &WindowHandle) {
        self.shared.borrow_mut().serial_guard_held = false;
    }
    fn release_serial_guard(&mut self) {
        let mut s = self.shared.borrow_mut();
        s.serial_guard_held = false;
        s.serial_guard_releases += 1;
        s.ops.push(MockOp::ReleaseSerialGuard);
    }
    fn set_waker(&mut self, _: Option<&WindowHandle>, waker: Option<Rc<dyn Fn()>>) {
        let mut s = self.shared.borrow_mut();
        s.waker_set_count += 1;
        s.has_waker = waker.is_some();
    }
    fn peek_input_serial(&self, _: Option<&WindowHandle>) -> Option<(u32, u32, PopupInputKind)> {
        self.shared.borrow().peek_wire_serial
    }
    fn latest_input_serial(
        &mut self,
        _: Option<&WindowHandle>,
    ) -> Option<(u32, u32, PopupInputKind)> {
        let mut s = self.shared.borrow_mut();
        if s.latest_wire_serial.is_some() {
            s.serial_guard_held = true;
        }
        s.latest_wire_serial
    }
    fn open(
        &mut self,
        _: Option<&WindowHandle>,
        req: BackendOpenRequest<'_>,
    ) -> Result<bool, PopupFallbackReason> {
        let mut s = self.shared.borrow_mut();
        s.ops.push(MockOp::Open {
            id: req.id,
            parent_popup: req.parent_popup,
            scale: req.scale_factor,
            grab: req.grab,
            passive: req.passive,
            native_shadow: req.native_shadow,
            shadow_insets: req.shadow_insets,
        });
        if let Some(err) = s.force_open_error {
            return Err(err);
        }
        let eff = if s.supports_transparency {
            super::super::sanitize_shadow_insets(req.shadow_insets)
        } else {
            0.0
        };
        s.effective_insets.insert(req.id, eff);
        if req.grab.is_some() {
            s.serial_guard_held = true;
        }
        Ok(req.grab.is_some() && !s.drop_grab_on_open)
    }
    fn commit_configured(
        &mut self,
        id: PopupId,
        serial: u32,
        rect: PopupAnchorRect,
        scale_factor: f32,
        rt: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        let mut s = self.shared.borrow_mut();
        let instances = if let Some(r) = rt {
            let (sans, mono) = r.text.families();
            s.last_families = Some((sans.to_owned(), mono.to_owned()));
            s.last_system_dark = Some(r.env.system_dark);
            s.last_srgb_blend = Some(r.srgb_blend());
            s.last_env_scale = Some(r.env.scale);
            s.last_instances = r.instances.len();
            s.last_first_rect = r.instances.first().map(|i| i.rect);
            r.instances.len()
        } else {
            0
        };
        s.ops.push(MockOp::CommitConfigured {
            id,
            serial,
            width: rect.width(),
            height: rect.height(),
            scale: scale_factor,
            instances,
        });
        if let Some(err) = s.force_commit_error {
            return Err(err);
        }
        if s.defer_commit {
            return Ok(if s.defer_for_frame_cb {
                PresentOutcome::DeferredForFrameCallback
            } else {
                PresentOutcome::Deferred
            });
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
        let mut s = self.shared.borrow_mut();
        let instances = if let Some(r) = rt {
            let (sans, mono) = r.text.families();
            s.last_families = Some((sans.to_owned(), mono.to_owned()));
            s.last_system_dark = Some(r.env.system_dark);
            s.last_srgb_blend = Some(r.srgb_blend());
            s.last_env_scale = Some(r.env.scale);
            s.last_instances = r.instances.len();
            s.last_first_rect = r.instances.first().map(|i| i.rect);
            r.instances.len()
        } else {
            0
        };
        s.ops.push(MockOp::PresentFrame {
            id,
            width: rect.width(),
            height: rect.height(),
            scale: scale_factor,
            instances,
        });
        if let Some(err) = s.force_present_error {
            return Err(err);
        }
        if s.defer_present {
            return Ok(if s.defer_for_frame_cb {
                PresentOutcome::DeferredForFrameCallback
            } else {
                PresentOutcome::Deferred
            });
        }
        Ok(PresentOutcome::Presented)
    }
    fn reposition(
        &mut self,
        _: Option<&WindowHandle>,
        id: PopupId,
        placement: &PopupPlacement,
        scale_factor: f32,
        token: u32,
    ) -> Result<(), PopupFallbackReason> {
        let mut s = self.shared.borrow_mut();
        s.ops.push(MockOp::Reposition {
            id,
            token,
            size: placement.size(),
            scale: scale_factor,
        });
        if let Some(err) = s.reposition_error {
            return Err(err);
        }
        Ok(())
    }
    fn set_buffer_scale(
        &mut self,
        id: PopupId,
        scale_factor: f32,
    ) -> Result<(), PopupFallbackReason> {
        let mut s = self.shared.borrow_mut();
        s.ops.push(MockOp::SetBufferScale {
            id,
            scale: scale_factor,
        });
        if let Some(err) = s.force_scale_error {
            return Err(err);
        }
        Ok(())
    }
    fn compositor_manages_grab_dismiss(&self) -> bool {
        self.shared.borrow().compositor_manages_grab_dismiss
    }
    fn is_frame_pending(&self, id: PopupId) -> bool {
        let s = self.shared.borrow();
        s.frame_pending.contains(&id) || s.defer_for_frame_cb
    }
    fn supports_transparency(&self, id: PopupId) -> bool {
        let s = self.shared.borrow();
        s.supports_transparency && s.effective_insets.contains_key(&id)
    }
    fn effective_shadow_insets(&self, id: PopupId) -> f32 {
        self.shared
            .borrow()
            .effective_insets
            .get(&id)
            .copied()
            .unwrap_or(0.0)
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    fn set_drop_interest(
        &mut self,
        id: PopupId,
        interest: super::super::host::backend::PopupDropInterest,
        _wake: Option<crate::Waker>,
    ) {
        self.shared.borrow_mut().drop_interests.push((id, interest));
    }
    fn destroy(&mut self, id: PopupId) {
        let mut s = self.shared.borrow_mut();
        s.frame_pending.remove(&id);
        s.effective_insets.remove(&id);
        s.ops.push(MockOp::SurfaceDropped(id));
        s.ops.push(MockOp::Destroy(id));
        s.destroyed.push(id);
    }
    fn drain_events(&mut self) -> Vec<BackendEvent> {
        self.shared.borrow_mut().pending_events.drain(..).collect()
    }
    fn shutdown(&mut self) {
        let mut s = self.shared.borrow_mut();
        s.effective_insets.clear();
        s.ops.push(MockOp::Shutdown);
    }
}

pub(super) fn sample_placement() -> PopupPlacement {
    PopupPlacement::below(
        PopupAnchorRect::new(40.0, 20.0, 120.0, 32.0),
        (180.0, 120.0),
        4.0,
    )
}

/// Creates a `PopupHost` paired with a deterministic `MockBackend` and a pinned clock so
/// non-motion tests (including default 100 ms `hover_fill` exit fades) never race wall-clock
/// ticks between consecutive `poll_events()` calls.
pub(super) fn host_with_mock() -> (PopupHost, Rc<RefCell<MockShared>>) {
    let (host, shared, _) = host_with_mock_and_clock();
    (host, shared)
}

pub(super) fn host_with_mock_and_clock() -> (PopupHost, Rc<RefCell<MockShared>>, Rc<Cell<Instant>>) {
    let (backend, shared) = MockBackend::create();
    let clock = Rc::new(Cell::new(crate::time::now()));
    (
        PopupHost::with_mock_backend_and_clock(backend, Rc::clone(&clock)),
        shared,
        clock,
    )
}

pub(super) fn map_popup(
    host: &mut PopupHost,
    shared: &Rc<RefCell<MockShared>>,
    id: PopupId,
    rect: PopupAnchorRect,
    serial: u32,
) {
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::Configured { id, serial, rect });
    let _ = host.poll_events();
}
