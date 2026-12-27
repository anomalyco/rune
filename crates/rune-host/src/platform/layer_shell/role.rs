//! Wayland surface role abstraction for [`LayerSurface`]: `zwlr_layer_surface_v1` vs
//! `ext_session_lock_surface_v1`.

use rune_wayland::ext::session_lock::v1::client::ext_session_lock_surface_v1::{
    self, ExtSessionLockSurfaceV1,
};

use super::*;
use crate::platform::session_lock::AttachError;

/// Role-specific state for an `ext_session_lock_surface_v1` bound to the active session lock.
#[doc(hidden)] pub struct LockRole {
    #[doc(hidden)] pub lock_surface: ExtSessionLockSurfaceV1,
    #[doc(hidden)] pub surface_id: u64,
    #[doc(hidden)] pub alive: Arc<AtomicBool>,
    #[doc(hidden)] pub refused: Arc<AtomicBool>,
    /// Set once at least one buffer has been presented after the first `ack_configure`.
    #[doc(hidden)] pub presented: bool,
}

/// Underlying Wayland role object owned by a [`LayerSurface`].
#[doc(hidden)] pub enum SurfaceRole {
    Layer(ZwlrLayerSurfaceV1),
    SessionLock(LockRole),
}

impl SurfaceRole {
    #[doc(hidden)] pub fn is_session_lock(&self) -> bool {
        matches!(self, Self::SessionLock(_))
    }

    #[doc(hidden)] pub fn layer(&self) -> Option<&ZwlrLayerSurfaceV1> {
        match self {
            Self::Layer(layer) => Some(layer),
            Self::SessionLock(_) => None,
        }
    }

    /// True while a session-lock surface's lock is still alive (or for any layer surface).
    #[doc(hidden)] pub fn lock_is_alive(&self) -> bool {
        match self {
            Self::Layer(_) => true,
            Self::SessionLock(lock) => lock.alive.load(Ordering::Acquire),
        }
    }

    /// True when a bufferless `wl_surface.commit()` is protocol-valid for this role.
    ///
    /// `ext_session_lock_surface_v1` forbids committing before the first `ack_configure`
    /// (`commit_before_first_ack`) and forbids committing with a null buffer (`null_buffer`),
    /// so a lock surface only allows bufferless commits once its first frame has presented and
    /// while its lock remains alive.
    #[doc(hidden)] pub fn can_commit_bufferless(&self, configured: bool) -> bool {
        match self {
            Self::Layer(_) => true,
            Self::SessionLock(lock) => configured && lock.presented && lock.alive.load(Ordering::Acquire),
        }
    }

    #[doc(hidden)] pub fn note_presented(&mut self) {
        if let Self::SessionLock(lock) = self {
            lock.presented = true;
        }
    }

    /// Destroys the role proxy and detaches any session-lock surface registration.
    ///
    /// When a lock was refused (`finished` before `locked`) and this lock surface never received
    /// `configure`, some compositors (such as Hyprland) created no server-side object for it, so
    /// we drop the client proxy locally via `backend.destroy_object` without sending a wire
    /// `destroy` request.
    #[doc(hidden)] pub fn destroy(&self, globals: &globals::SharedGlobals, lock_configured: bool) {
        match self {
            Self::Layer(layer) => layer.destroy(),
            Self::SessionLock(lock) => {
                globals.session_lock().detach_surface(lock.surface_id);
                if lock.refused.load(Ordering::Acquire) && !lock_configured {
                    globals.conn().backend().destroy_object(&lock.lock_surface.id()).ok();
                } else {
                    lock.lock_surface.destroy();
                }
            }
        }
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, ()> for State {
    fn event(
        state: &mut Self,
        lock_surface: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        _: &(),
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let ext_session_lock_surface_v1::Event::Configure { serial, width, height } = event else {
            return;
        };
        if state.readiness.closed() || state.readiness.closing() {
            return;
        }
        let Some(alive) = state.lock_alive.as_ref() else { return };
        if !alive.load(Ordering::Acquire) {
            return;
        }
        let ack = match (&state.lock_shared, state.lock_surface_id) {
            (Some(shared), Some(surface_id)) => shared.note_configured(surface_id, serial, width, height),
            _ => width > 0 && height > 0,
        };
        if ack {
            lock_surface.ack_configure(serial);
            state.lock_configured = true;
            state.step_readiness(readiness::Event::Configure { width, height }, conn, qh);
        }
    }
}

impl LayerSurface {
    /// Creates a Wayland `ext_session_lock_surface_v1` bound to the active session lock on
    /// `output_id`, without committing `wl_surface` before the compositor's first `configure`.
    pub fn new_session_lock(
        display: RawDisplayHandle,
        namespace: &str,
        interactive: bool,
        options: &OverlayOptions,
        output_id: u32,
    ) -> Result<LayerSurface, NewError> {
        let RawDisplayHandle::Wayland(display) = display else { return Err(NewError::Unavailable) };
        compose::warm();
        let globals = globals::SharedGlobals::acquire_display(display).ok_or(NewError::Unavailable)?;
        let queue = globals.conn().new_event_queue::<State>();
        let qh = queue.handle();
        let want_overlay_pointer = options.input.resolved(interactive) != OverlayInput::None;
        // Lock surfaces receive compositor keyboard focus directly without `KeyPolicy`.
        let want_keys = true;
        let surface = globals.compositor().create_surface(&qh, ());
        let attached = match globals.session_lock().attach_surface(&globals, &surface, output_id, &qh) {
            Ok(attached) => attached,
            Err(AttachError::OutputGone) => {
                surface.destroy();
                queue.flush().ok();
                return Err(NewError::OutputGone);
            }
            Err(AttachError::DuplicateOutput) => {
                surface.destroy();
                queue.flush().ok();
                return Err(NewError::DuplicateOutput);
            }
            Err(AttachError::NoActiveLock) => {
                surface.destroy();
                queue.flush().ok();
                return Err(NewError::NoActiveLock);
            }
        };
        let (seat_token, seat_pending) =
            globals.register_seat_surface(surface.clone(), want_overlay_pointer, want_keys);
        let mut idle_inhibit = idle_inhibit_machine::State::Idle;
        let mut idle_inhibitor = None;
        if options.inhibit_idle
            && let Some(manager) = globals.idle_inhibit_manager()
        {
            for effect in idle_inhibit_machine::step(
                &mut idle_inhibit,
                idle_inhibit_machine::Event::Set { inhibit: true, manager_available: true },
            ) {
                if effect == idle_inhibit_machine::Effect::Create {
                    idle_inhibitor = Some(manager.create_inhibitor(&surface, &qh, ()));
                }
            }
        }
        let (scale, current_scale, fractional_scale, viewport) =
            if let Some((frac_mgr, viewporter)) = globals.fractional_scale_globals() {
                (
                    scale_machine::State::fractional(),
                    scale_machine::SurfaceScale::Fractional(scale_machine::FRACTIONAL_DENOMINATOR),
                    Some(frac_mgr.get_fractional_scale(&surface, &qh, ())),
                    Some(viewporter.get_viewport(&surface, &qh, ())),
                )
            } else {
                (
                    scale_machine::State::integer(),
                    scale_machine::SurfaceScale::Integer(1),
                    None,
                    None,
                )
            };
        let state = State {
            output: output_machine::SurfaceOutput::new(Some(attached.output_id)),
            released_outputs: Some(globals.released_outputs()),
            surface: Some(surface.clone()),
            want_overlay_pointer,
            want_catcher_pointer: false,
            want_keys,
            idle_inhibit,
            idle_inhibitor,
            scale,
            fractional_scale,
            viewport,
            display_key: display.display.as_ptr() as usize,
            lock_alive: Some(Arc::clone(&attached.alive)),
            lock_shared: Some(Arc::clone(globals.session_lock())),
            lock_surface_id: Some(attached.surface_id),
            lock_configured: false,
            ..State::default()
        };
        let seen_drain_gen = globals.inner_drain_gen();
        let role = SurfaceRole::SessionLock(LockRole {
            lock_surface: attached.lock_surface,
            surface_id: attached.surface_id,
            alive: attached.alive,
            refused: attached.refused,
            presented: false,
        });
        let mut this = LayerSurface {
            namespace: namespace.to_owned(),
            regions: std::cell::RefCell::new(None),
            seat_token,
            seat_pending,
            options: options.clone(),
            pointer_edge: crate::PointerEdgePolicy::Clamp,
            layer_config: crate::overlay::wayland_layer::WaylandLayerConfig::default(),
            output_area: None,
            pointer_anchor: None,
            queue,
            state,
            role,
            surface,
            current_scale,
            staged: placement::StagedSurfaceState::default(),
            display: display.display,
            seen_drain_gen,
            close_reason: None,
            wake: None,
            secure_focus: false,
            popup_parent: None,
            key_watchdog: None,
            #[cfg(any(test, feature = "test-hooks"))]
            key_watchdog_stall: key_watchdog::STALL_TIMEOUT,
            globals,
        };
        // Per ext-session-lock-v1: do NOT commit `wl_surface` before the first `ack_configure`.
        this.flush_checked();
        if this.state.readiness.closed() {
            return Err(NewError::Unavailable);
        }
        Ok(this)
    }
}

/// Snapshot of a live Wayland `zwlr_layer_surface_v1` published into `overlay::SharedCore` so
/// `PopupHost::bind_overlay` can parent `xdg_popup` menus to it on the owning UI thread.
///
/// Raw Wayland pointers are stored with exposed provenance as `usize` so `SharedCore` remains
/// `Send + Sync`; `PopupHost` verifies the owning display thread before reconstructing them, and
/// `LayerSurface::drop` clears the slot and tears down child popups before destroying the surface.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct LayerPopupParent {
    pub display_ptr: usize,
    pub layer_surface_ptr: usize,
    pub surface_id: u32,
    pub logical_size: (i32, i32),
    pub scale: f32,
    /// Latest `(seat_global_name, serial, kind_tag)` press observed on this layer surface
    /// (`0` = pointer, `1` = touch, `2` = keyboard).
    pub last_press: Option<(u32, u32, u8)>,
}

/// Shared slot holding the current [`LayerPopupParent`] for one overlay, if live.
#[doc(hidden)] pub type LayerPopupSlot = Arc<std::sync::Mutex<Option<LayerPopupParent>>>;

impl LayerSurface {
    /// Connects this layer surface to its overlay's shared popup-parent slot and publishes the
    /// initial snapshot.
    #[doc(hidden)] pub fn set_popup_parent_slot(&mut self, slot: LayerPopupSlot, logical_size: (f32, f32)) {
        let w = (logical_size.0.round() as i64).clamp(1, i64::from(i32::MAX)) as i32;
        let h = (logical_size.1.round() as i64).clamp(1, i64::from(i32::MAX)) as i32;
        self.popup_parent = Some((slot, (w, h)));
        self.publish_popup_parent();
    }

    /// Updates the published [`LayerPopupParent`] snapshot (or clears it once closing/closed).
    #[doc(hidden)] pub fn publish_popup_parent(&self) {
        let Some((slot, logical_size)) = &self.popup_parent else { return };
        let next = if self.globals.is_dead()
            || self.state.readiness.closed()
            || self.state.readiness.closing()
        {
            None
        } else {
            self.role.layer().map(|layer| LayerPopupParent {
                display_ptr: self.display.as_ptr().expose_provenance(),
                layer_surface_ptr: layer.id().as_ptr().expose_provenance(),
                surface_id: self.surface.id().protocol_id(),
                logical_size: *logical_size,
                scale: self.current_scale.as_f32(),
                last_press: self.state.last_press,
            })
        };
        *crate::sync::lock_unpoisoned(slot) = next;
    }

    /// Clears the published [`LayerPopupParent`] slot before the underlying proxies are destroyed.
    #[doc(hidden)] pub fn clear_popup_parent(&mut self) {
        if let Some((slot, _)) = self.popup_parent.take() {
            *crate::sync::lock_unpoisoned(&slot) = None;
        }
    }
}
