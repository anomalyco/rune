//! Display-free simulated [`PopupHost`] constructors, synthetic input helpers, and retained
//! tree/pixel inspection methods.

use std::cell::Cell;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::Ordering;

use crate::a11y::{A11yAuditOptions, A11yIssue};
use crate::frame::capture::FramePixels;
use crate::input::host_events::{CompactOptF32, WheelInput, WheelSourceKind};
use crate::render::{Instance, SpatialNode};
use crate::runtime::{ClickError, ElementInfo, RoleQueryError};
use crate::time::Instant;
use crate::{GesturePhase, KeyEvent, KeyModifierState, Mods, PointerButton};

#[cfg(not(target_arch = "wasm32"))]
use super::super::placement::sanitize_scale_factor;
use super::super::types::{PopupAnchorRect, PopupDismissReason, PopupId, PopupInputKind};
use super::backend::{BackendEvent, BackendKeyEvent, HostBackend};
use super::motion::PopupClock;
use super::{NEXT_HOST_ID, PopupHost, expand_surface_rect};

mod backend;
#[doc(hidden)] pub use backend::SimulatedBackend;
use backend::{SIM_SEAT, paint_popup_core_rgba8};

/// Read-only view of an open popup's last painted frame, returned by [`PopupHost::popup_scene`].
///
/// Mirrors the window-level paint readbacks on `Runtime` (`instances`, `spatial_nodes()`,
/// `env.scale`, `clear_color()`, and `srgb_blend()`).
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct PopupScene<'a> {
    /// Laid-out primitive instances emitted for the popup's last painted frame.
    pub instances: &'a [Instance],
    /// Flattened per-frame spatial node table referenced by [`Self::instances`] (`&[]` when
    /// inactive or disabled).
    pub spatial_nodes: &'a [SpatialNode],
    /// Device-pixel scale factor the popup's last frame was laid out and painted at.
    pub scale: f32,
    /// Clear colour for the popup's last painted frame (`Runtime::clear_color`).
    pub clear_color: [f32; 4],
    /// Whether the popup's last painted frame blends in sRGB space (`Runtime::srgb_blend`).
    pub srgb_blend: bool,
}

impl PopupHost {
    /// Adopts the current thread's headless simulated viewport when this host is still an unbound
    /// native host (for example one constructed before `App::run` / `App::try_run` and passed via
    /// `App::with_state`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn adopt_headless_viewport_if_unbound(&mut self) {
        if self.parent.is_some() || self.has_live_popups() || !self.backend.is_native() {
            return;
        }
        if let Some((w, h, scale)) = rune_host::app::headless_run::headless_popup_viewport() {
            self.bind_simulated(PopupAnchorRect::new(0.0, 0.0, w, h));
            self.scale_factor = sanitize_scale_factor(scale);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn from_simulated_viewport(host_id: u64, size: (f32, f32), scale: f32) -> Self {
        let bounds = PopupAnchorRect::new(0.0, 0.0, size.0, size.1);
        let mut host =
            Self::from_backend(HostBackend::Simulated(Box::new(SimulatedBackend::new(host_id, bounds))));
        host.scale_factor = sanitize_scale_factor(scale);
        host
    }

    /// Creates a [`PopupHost`] backed by a display-free simulated backend whose usable placement
    /// area is `(0, 0, size.0, size.1)` in logical points.
    ///
    /// Popups resolve through [`PopupPlacement::resolve_in_bounds`], accept synthetic input via
    /// the `simulate_*` methods, expose their retained element tree via [`Self::popup_elements`],
    /// and can be rasterized on the CPU via [`Self::capture_popup`].
    pub fn simulated(size: (f32, f32)) -> Self {
        let host_id = NEXT_HOST_ID.fetch_add(1, Ordering::Relaxed);
        let bounds = PopupAnchorRect::new(0.0, 0.0, size.0, size.1);
        Self::from_backend(HostBackend::Simulated(Box::new(SimulatedBackend::new(
            host_id, bounds,
        ))))
    }

    /// Switches (or rebinds) this host to the display-free simulated backend with usable placement
    /// `bounds` in root parent-window content-local logical points, dismissing any prior live
    /// popups and invalidating stale input serials.
    pub fn bind_simulated(&mut self, bounds: PopupAnchorRect) {
        if self.has_live_popups() {
            self.dismiss_all(PopupDismissReason::ParentClosed);
        }
        self.serials.invalidate_all();
        self.last_observed_wire_serial = None;
        self.parent = None;
        self.backend.as_mut().shutdown();
        let host_id = NEXT_HOST_ID.fetch_add(1, Ordering::Relaxed);
        self.backend = HostBackend::Simulated(Box::new(SimulatedBackend::new(host_id, bounds)));
    }

    /// Pins this host's monotonic clock to `clock` for deterministic headless tests.
    ///
    /// Overrides both the system clock and any parent-runtime clock inherited through
    /// `App::popup_host`. Advance the [`Cell`] between simulated events and
    /// [`Self::poll_events`] / [`Self::poll_shared`] calls to drive popup animations, timers, and
    /// multi-click intervals deterministically.
    pub fn set_clock(&mut self, clock: Rc<Cell<Instant>>) {
        self.clock = PopupClock::Pinned(clock);
    }

    /// True when this host is currently backed by the display-free simulated backend.
    pub fn is_simulated(&self) -> bool {
        matches!(self.backend, HostBackend::Simulated(_))
    }

    /// Current usable placement bounds when backed by the simulated backend, or `None` otherwise.
    pub fn simulated_bounds(&self) -> Option<PopupAnchorRect> {
        match &self.backend {
            HostBackend::Simulated(sim) => Some(sim.bounds),
            _ => None,
        }
    }

    /// Updates the usable placement bounds for future opens and repositions on a simulated host.
    /// Returns `false` if this host is not simulated or `bounds` is not finite and non-empty.
    pub fn set_simulated_bounds(&mut self, bounds: PopupAnchorRect) -> bool {
        if !bounds.is_non_empty() {
            return false;
        }
        match &mut self.backend {
            HostBackend::Simulated(sim) => {
                sim.bounds = bounds;
                true
            }
            _ => false,
        }
    }

    fn simulated_mut(&mut self) -> Option<&mut SimulatedBackend> {
        match &mut self.backend {
            HostBackend::Simulated(sim) => Some(sim),
            _ => None,
        }
    }

    /// Drains queued simulated backend events and flushes dirty popups while leaving accumulated
    /// [`PopupNotification`](super::super::PopupNotification)s buffered for the app's next
    /// [`Self::poll_events`] or [`Self::take_notifications`].
    fn flush_simulated_events(&mut self) {
        let now = self.clock.now();
        let deferred = self.drain_backend_events(now);
        self.poll_clipboard(now);
        self.poll_a11y_receive(now);
        self.flush_dirty_popups(&deferred, now);
        self.sync_a11y();
        self.sync_drop_targets();
        if !self.has_retryable_frames() {
            self.reset_frame_retry();
        }
    }

    /// Sends a simulated pointer move at popup surface-local logical coordinates `(x, y)` and
    /// immediately steps the popup's input handlers and frame.
    ///
    /// Returns `false` if this host is not simulated or `id` is not open.
    pub fn simulate_pointer_move(&mut self, id: PopupId, x: f32, y: f32) -> bool {
        if !self.entries.get(&id).is_some_and(|e| e.state.is_open()) {
            return false;
        }
        let Some(sim) = self.simulated_mut() else {
            return false;
        };
        sim.push_event(BackendEvent::PointerMotion { id, x, y });
        self.flush_simulated_events();
        true
    }

    /// Sends a simulated pointer leave to popup `id` and immediately steps the popup.
    ///
    /// Returns `false` if this host is not simulated or `id` is not open.
    pub fn simulate_pointer_leave(&mut self, id: PopupId) -> bool {
        if !self.entries.get(&id).is_some_and(|e| e.state.is_open()) {
            return false;
        }
        let Some(sim) = self.simulated_mut() else {
            return false;
        };
        sim.push_event(BackendEvent::PointerLeave { id });
        self.flush_simulated_events();
        true
    }

    /// Sends a simulated pointer button press or release at popup surface-local logical
    /// coordinates `(x, y)` and immediately steps the popup.
    ///
    /// Returns `false` if this host is not simulated or `id` is not open.
    pub fn simulate_pointer_button(
        &mut self,
        id: PopupId,
        x: f32,
        y: f32,
        button: PointerButton,
        pressed: bool,
    ) -> bool {
        if !self.entries.get(&id).is_some_and(|e| e.state.is_open()) {
            return false;
        }
        let Some(sim) = self.simulated_mut() else {
            return false;
        };
        let serial = if pressed {
            sim.alloc_input_serial(PopupInputKind::Pointer)
        } else {
            sim.last_input_serial.1
        };
        sim.push_event(BackendEvent::PointerButton {
            id,
            seat: SIM_SEAT,
            serial,
            button,
            pressed,
            x,
            y,
        });
        self.flush_simulated_events();
        true
    }

    /// Sends a simulated primary pointer move, press, and release at popup surface-local logical
    /// coordinates `(x, y)` and immediately steps the popup.
    ///
    /// Returns `false` if this host is not simulated or `id` is not open.
    pub fn simulate_click(&mut self, id: PopupId, x: f32, y: f32) -> bool {
        if !self.entries.get(&id).is_some_and(|e| e.state.is_open()) {
            return false;
        }
        let Some(sim) = self.simulated_mut() else {
            return false;
        };
        let serial = sim.alloc_input_serial(PopupInputKind::Pointer);
        sim.push_event(BackendEvent::PointerMotion { id, x, y });
        sim.push_event(BackendEvent::PointerButton {
            id,
            seat: SIM_SEAT,
            serial,
            button: PointerButton::Primary,
            pressed: true,
            x,
            y,
        });
        sim.push_event(BackendEvent::PointerButton {
            id,
            seat: SIM_SEAT,
            serial,
            button: PointerButton::Primary,
            pressed: false,
            x,
            y,
        });
        self.flush_simulated_events();
        true
    }

    /// Flushes any pending configure/paint on a simulated popup `id`, locates the visible centre of
    /// the element matching `key`, and clicks it with [`Self::simulate_click`].
    pub fn simulate_click_key(&mut self, id: PopupId, key: &str) -> Result<(), ClickError> {
        if !self.is_simulated() {
            return Err(ClickError::NotFound {
                key: key.to_owned(),
            });
        }
        self.flush_simulated_events();
        let (vx, vy, zoom) = {
            let Some(content) = self
                .entries
                .get(&id)
                .filter(|e| e.state.is_open())
                .and_then(|e| e.content.as_deref())
            else {
                return Err(ClickError::NotFound {
                    key: key.to_owned(),
                });
            };
            let core = content.core();
            let (x, y) = core.find_click_point(key)?;
            (x, y, core.zoom())
        };
        let (sx, sy) = if zoom.is_finite() && zoom > 0.0 && (zoom - 1.0).abs() > f32::EPSILON {
            (vx * zoom, vy * zoom)
        } else {
            (vx, vy)
        };
        if !self.simulate_click(id, sx, sy) {
            return Err(ClickError::NotFound {
                key: key.to_owned(),
            });
        }
        Ok(())
    }

    /// Sends a simulated scroll-wheel delta `(dx, dy)` in logical points at popup surface-local
    /// coordinates `(x, y)` and immediately steps the popup.
    ///
    /// Returns `false` if this host is not simulated or `id` is not open.
    pub fn simulate_wheel(&mut self, id: PopupId, x: f32, y: f32, dx: f32, dy: f32) -> bool {
        if !self.entries.get(&id).is_some_and(|e| e.state.is_open()) {
            return false;
        }
        let Some(sim) = self.simulated_mut() else {
            return false;
        };
        let wheel = WheelInput {
            dx,
            dy,
            ticks: CompactOptF32::NONE,
            ticks_x: CompactOptF32::NONE,
            unrouted_dy: None,
            page: false,
            mods: Mods::default(),
            phase: GesturePhase::Moved,
            cancelled: false,
            precise: true,
            notch: false,
            pinch: false,
            source: WheelSourceKind::Unknown,
        };
        sim.push_event(BackendEvent::PointerWheel { id, x, y, wheel });
        self.flush_simulated_events();
        true
    }

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    fn push_simulated_file_drop(&mut self, id: PopupId, step: crate::window::FileStep) -> bool {
        if !self
            .entries
            .get(&id)
            .is_some_and(|e| e.state.is_open() && !e.passive)
        {
            return false;
        }
        let Some(sim) = self.simulated_mut() else {
            return false;
        };
        sim.push_event(BackendEvent::FileDrop {
            id,
            step: Box::new(step),
        });
        self.flush_simulated_events();
        true
    }

    /// Sends a simulated external file drag enter or move carrying `paths` to popup `id`, at
    /// popup surface-local logical coordinates `at` (or `None` to fall back to the popup's
    /// current pointer position), mirroring `Runtime::drag_files`.
    ///
    /// Standalone popups step immediately; shared-state popups opened with [`Self::open_shared`]
    /// deliver the event on the next parent `Runtime::frame` or [`Self::poll_shared`].
    ///
    /// Returns `false` if this host is not simulated, `id` is not open, or `id` is passive.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    pub fn simulate_drag_files(
        &mut self,
        id: PopupId,
        paths: Vec<PathBuf>,
        at: Option<(f32, f32)>,
    ) -> bool {
        self.push_simulated_file_drop(id, crate::window::FileStep::Enter(paths, at))
    }

    /// Sends a simulated external file drag leave/cancel to popup `id`, mirroring
    /// `Runtime::drag_files_leave`.
    ///
    /// Standalone popups step immediately; shared-state popups opened with [`Self::open_shared`]
    /// deliver the event on the next parent `Runtime::frame` or [`Self::poll_shared`].
    ///
    /// Returns `false` if this host is not simulated, `id` is not open, or `id` is passive.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    pub fn simulate_drag_files_leave(&mut self, id: PopupId) -> bool {
        self.push_simulated_file_drop(id, crate::window::FileStep::Leave)
    }

    /// Sends a simulated external file drop carrying `paths` to popup `id`, at popup
    /// surface-local logical coordinates `at` (or `None` to fall back to the popup's current
    /// pointer position), mirroring `Runtime::drop_files`.
    ///
    /// Standalone popups step immediately; shared-state popups opened with [`Self::open_shared`]
    /// deliver the event on the next parent `Runtime::frame` or [`Self::poll_shared`].
    ///
    /// Returns `false` if this host is not simulated, `id` is not open, or `id` is passive.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    pub fn simulate_drop_files(
        &mut self,
        id: PopupId,
        paths: Vec<PathBuf>,
        at: Option<(f32, f32)>,
    ) -> bool {
        self.push_simulated_file_drop(id, crate::window::FileStep::Drop(paths, at))
    }

    /// Sends a simulated keyboard-focus change to popup `id` and immediately steps the popup.
    ///
    /// Returns `false` if this host is not simulated or `id` is not open.
    pub fn simulate_keyboard_focus(&mut self, id: PopupId, focused: bool) -> bool {
        if !self.entries.get(&id).is_some_and(|e| e.state.is_open()) {
            return false;
        }
        let Some(sim) = self.simulated_mut() else {
            return false;
        };
        sim.push_event(BackendEvent::KeyboardFocus { id, focused });
        self.flush_simulated_events();
        true
    }

    /// Sends a simulated key press and release to popup `id` and immediately steps the popup.
    /// Unhandled plain `Escape` dismisses `id` when `dismiss_on_escape` is enabled.
    ///
    /// Returns `false` if this host is not simulated or `id` is not open.
    pub fn simulate_key(&mut self, id: PopupId, event: KeyEvent) -> bool {
        if !self.entries.get(&id).is_some_and(|e| e.state.is_open()) {
            return false;
        }
        let Some(sim) = self.simulated_mut() else {
            return false;
        };
        let serial = sim.alloc_input_serial(PopupInputKind::Keyboard);
        for pressed in [true, false] {
            sim.push_event(BackendEvent::KeyboardKey(Box::new(BackendKeyEvent {
                id,
                seat: SIM_SEAT,
                serial,
                physical: None,
                logical: Some(event.clone()),
                text: None,
                consumed_mods: Mods::default(),
                logical_modifier: None,
                mods: event.mods,
                modifier_state: KeyModifierState::default(),
                pressed,
                repeat: false,
            })));
        }
        self.flush_simulated_events();
        true
    }

    /// Sends a simulated pointer press outside all open popup surfaces, dismissing popups that opt
    /// into outside-click dismissal in topmost-first order.
    ///
    /// Returns `false` if this host is not simulated.
    pub fn simulate_outside_click(&mut self) -> bool {
        let Some(sim) = self.simulated_mut() else {
            return false;
        };
        let _ = sim.alloc_input_serial(PopupInputKind::Pointer);
        sim.push_event(BackendEvent::OutsidePointerPress);
        self.flush_simulated_events();
        true
    }

    /// Returns the retained element tree from popup `id`'s last rendered frame, or an empty `Vec`
    /// when `id` is not open or has no retained content yet.
    pub fn popup_elements(&self, id: PopupId) -> Vec<ElementInfo> {
        self.entries
            .get(&id)
            .filter(|e| e.state.is_open())
            .and_then(|e| e.content.as_deref())
            .map_or_else(Vec::new, |c| c.core().elements())
    }

    /// Returns a read-only view of popup `id`'s last painted frame (instances, spatial nodes,
    /// scale, clear colour, and blend mode), or `None` when `id` is not open or has no retained
    /// content yet.
    pub fn popup_scene(&self, id: PopupId) -> Option<PopupScene<'_>> {
        let core = self
            .entries
            .get(&id)
            .filter(|e| e.state.is_open())
            .and_then(|e| e.content.as_deref())?
            .core();
        Some(PopupScene {
            instances: core.instances(),
            spatial_nodes: core.spatial_nodes(),
            scale: core.env.scale,
            clear_color: core.clear_color(),
            srgb_blend: core.srgb_blend(),
        })
    }

    /// Returns the centre of the element matching `key` inside popup `id` (in popup view points),
    /// or `None` when `id` is not open or `key` is absent.
    pub fn popup_find(&self, id: PopupId, key: &str) -> Option<(f32, f32)> {
        self.entries
            .get(&id)
            .filter(|e| e.state.is_open())
            .and_then(|e| e.content.as_deref())
            .and_then(|c| c.core().find(key))
    }

    /// Finds the single live accessible element matching `role` and `name` inside popup `id`.
    pub fn popup_find_by_role(
        &self,
        id: PopupId,
        role: &str,
        name: &str,
    ) -> Result<ElementInfo, RoleQueryError> {
        let Some(content) = self
            .entries
            .get(&id)
            .filter(|e| e.state.is_open())
            .and_then(|e| e.content.as_deref())
        else {
            return Err(RoleQueryError::NotFound {
                role: role.to_owned(),
                name: name.to_owned(),
                within: None,
            });
        };
        content.core().find_by_role(role, name)
    }

    /// Returns popup `id`'s current accessibility tree as nested JSON (matching
    /// `Runtime::accessibility_json`), or `None` when `id` is not open or has no retained content
    /// yet.
    ///
    /// Reads the popup's retained semantic tree directly without contacting any OS accessibility
    /// service.
    #[cfg(any(feature = "json", target_arch = "wasm32", test, feature = "test-hooks"))]
    pub fn popup_accessibility_json(&self, id: PopupId) -> Option<rune_json::Value> {
        self.entries
            .get(&id)
            .filter(|e| e.state.is_open())
            .and_then(|e| e.content.as_deref())
            .map(|c| c.core().accessibility_json())
    }

    /// Audits popup `id`'s current accessibility tree using the default WCAG 2.2 AA structural
    /// rules (matching `Runtime::a11y_audit`), or returns `None` when `id` is not open or has no
    /// retained content yet.
    ///
    /// Reads the popup's retained semantic tree directly without contacting any OS accessibility
    /// service.
    pub fn popup_a11y_audit(&self, id: PopupId) -> Option<Vec<A11yIssue>> {
        self.entries
            .get(&id)
            .filter(|e| e.state.is_open())
            .and_then(|e| e.content.as_deref())
            .map(|c| c.core().a11y_audit())
    }

    /// Audits popup `id`'s current accessibility tree with explicit [`A11yAuditOptions`]
    /// (matching `Runtime::a11y_audit_with`), or returns `None` when `id` is not open or has no
    /// retained content yet.
    ///
    /// Reads the popup's retained semantic tree directly without contacting any OS accessibility
    /// service.
    pub fn popup_a11y_audit_with(
        &self,
        id: PopupId,
        options: &A11yAuditOptions,
    ) -> Option<Vec<A11yIssue>> {
        self.entries
            .get(&id)
            .filter(|e| e.state.is_open())
            .and_then(|e| e.content.as_deref())
            .map(|c| c.core().a11y_audit_with(options))
    }

    /// Renders open popup `id`'s retained tree on the CPU into straight sRGB RGBA8
    /// [`FramePixels`] (including any active `shadow_insets` bleed), without requiring a display.
    ///
    /// On a simulated host, any queued configure or dirty frame is flushed first while keeping
    /// accumulated notifications buffered for [`Self::poll_events`].
    pub fn capture_popup(&mut self, id: PopupId) -> Result<FramePixels, String> {
        if self.is_simulated() {
            self.flush_simulated_events();
        }
        let bleed = self.effective_shadow_insets(id);
        let default_scale = self.scale_factor;
        let dark = self.system_dark;
        let srgb = self.srgb_blend;
        let now = self.clock.now();
        let Some(entry) = self.entries.get_mut(&id).filter(|e| e.state.is_open()) else {
            return Err(format!("{id} is not open"));
        };
        let Some(rect) = entry.state.rect() else {
            return Err(format!("{id} has not been configured yet"));
        };
        let scale = entry.effective_scale(default_scale);
        let surface_rect = expand_surface_rect(rect, bleed);
        let Some(content) = entry.content.as_deref_mut() else {
            return Err(format!("{id} has no retained content"));
        };
        content.ensure_laid_out(surface_rect, scale, dark, srgb, now);
        paint_popup_core_rgba8(content.core_mut(), surface_rect, scale)
    }
}
