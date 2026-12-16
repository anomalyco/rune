//! Single-canvas multi-window and overlay coordinator (`InCanvasManager`).
//!
//! Owns every dynamically opened [`crate::WindowSpec`] (`open_window` / `App::window` without
//! `canvas_id`) and [`crate::OverlaySpec`] (`App::overlay` / `AppHandle::overlay`), managing
//! banded z-order, click-to-focus routing, interactive drag/resize/close chrome via
//! [`super::machine`], `WindowHandle` requests, and bounds clamping inside one web canvas.

use std::sync::{Arc, Mutex};

use crate::app::{CloseResponse, OnWindow};
use crate::el::Shell;
use crate::runtime::{AppDriver, RuntimeCore};
use crate::window::WakeEvent;
use crate::windows::AnyWindowSpec;
use crate::{Env, Waker};

use super::compose::ChromeStyle;
use super::machine::{self, InteractionEvent, InteractionState};
use super::overlay::PendingWebOverlay;
use super::slot::Slot;
use super::window::PendingInCanvasWindow;
use super::{ZBand, clamp_origin, sanitize_dim, sanitize_scale};

/// Summary returned by [`InCanvasManager::step_all`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct StepSummary {
    pub(crate) animating: bool,
    pub(crate) live_pending: bool,
    pub(crate) wants_redraw: bool,
    pub(crate) earliest_deadline: Option<f64>,
}

/// Coordinates all in-canvas windows and overlays layered over one web canvas.
pub(crate) struct InCanvasManager {
    pub(super) slots: Vec<Option<Slot>>,
    /// Bottom-to-top stacking order of live (usually visible) slot indices.
    pub(super) z_order: Vec<usize>,
    /// Slot holding keyboard focus (`None` means the primary canvas app holds focus).
    pub(super) focused: Option<usize>,
    /// Slot currently holding pointer hover.
    pub(super) hovered: Option<usize>,
    /// Slot holding pointer capture during an in-progress content press/drag.
    pub(super) pointer_capture: Option<usize>,
    /// Slot whose close button is currently hovered.
    pub(super) close_hovered: Option<usize>,
    /// Active chrome drag / resize / close-press state machine.
    pub(super) interaction: InteractionState,
    /// Queued `WindowHandle` requests pushed via `WindowHandle::bind_callback`.
    pub(super) handle_events: Arc<Mutex<Vec<WakeEvent>>>,
    pub(super) primary_key: String,
    pub(super) canvas_size: (f32, f32),
    pub(super) scale: f32,
    pub(super) dark: bool,
    pub(super) host_focused: bool,
    pub(super) last_pointer: Option<(f32, f32)>,
    pub(super) cascade: u32,
    pub(super) dirty_composite: bool,
    pub(super) had_visible_last_draw: bool,
    pub(super) pending_hidden_slots: Vec<usize>,
    pub(super) waker: Waker,
    pub(super) live_waker: Waker,
    /// Shared wall-clock origin passed to every started in-canvas window and overlay so child
    /// wake deadlines share one consistent timeline with the hosting canvas.
    pub(super) wall_start: crate::time::Instant,
}


impl Default for InCanvasManager {
    fn default() -> Self {
        Self::new(
            "main",
            (800.0, 600.0),
            1.0,
            true,
            Arc::new(|| {}),
            Arc::new(|| {}),
        )
    }
}

impl InCanvasManager {
    pub(crate) fn new(
        primary_key: impl Into<String>,
        canvas_size: (f32, f32),
        scale: f32,
        dark: bool,
        waker: Waker,
        live_waker: Waker,
    ) -> Self {
        Self {
            slots: Vec::new(),
            z_order: Vec::new(),
            focused: None,
            hovered: None,
            pointer_capture: None,
            close_hovered: None,
            interaction: InteractionState::Idle,
            handle_events: Arc::new(Mutex::new(Vec::new())),
            primary_key: primary_key.into(),
            canvas_size: (sanitize_dim(canvas_size.0), sanitize_dim(canvas_size.1)),
            scale: sanitize_scale(scale),
            dark,
            host_focused: true,
            last_pointer: None,
            cascade: 0,
            dirty_composite: false,
            had_visible_last_draw: false,
            pending_hidden_slots: Vec::new(),
            waker,
            live_waker,
            wall_start: crate::time::now(),
        }
    }

    /// Shared wall-clock origin assigned to every started in-canvas window and overlay.
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) fn wall_start(&self) -> crate::time::Instant {
        self.wall_start
    }

    /// Updates the shared wall-clock origin for future and already-started in-canvas slots.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn set_wall_start(&mut self, start: crate::time::Instant) {
        self.wall_start = start;
        self.for_each_rt_mut(|rt| rt.wall_start = Some(start));
    }

    #[inline]
    pub(crate) fn env(&self) -> Env {
        Env::new(self.dark, self.scale)
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.slots.iter().all(Option::is_none)
    }

    #[inline]
    pub(crate) fn has_visible(&self) -> bool {
        self.z_order
            .iter()
            .any(|&idx| self.slots.get(idx).and_then(Option::as_ref).is_some_and(Slot::visible))
    }

    /// True when the canvas must redraw because visible overlays exist or one just hid/closed.
    #[inline]
    pub(crate) fn needs_composite_redraw(&self) -> bool {
        self.dirty_composite || self.has_visible() || self.had_visible_last_draw
    }

    pub(crate) fn take_hidden_slots(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.pending_hidden_slots)
    }

    #[inline]
    pub(crate) fn focused_slot(&self) -> Option<usize> {
        self.focused
    }

    #[inline]
    pub(crate) fn has_active_pointer(&self) -> bool {
        self.interaction.is_active() || self.pointer_capture.is_some() || self.hovered.is_some()
    }

    /// Appends interactive bounds for all visible non-click-through in-canvas windows and overlays
    /// into `out` (`[x0, y0, x1, y1, ...]`) and returns `true` when any active chrome or content
    /// capture requires keeping the host canvas in `pointer-events: auto`.
    pub(crate) fn collect_click_through(&self, out: &mut Vec<f32>) -> bool {
        let mut capture = self.interaction.is_active() || self.pointer_capture.is_some();
        for &idx in &self.z_order {
            if let Some(slot) = self.slots.get(idx).and_then(Option::as_ref) {
                capture |= slot.collect_click_through(out);
            }
        }
        capture
    }

    #[inline]
    pub(crate) fn primary_should_have_focus(&self) -> bool {
        self.host_focused && self.focused.is_none()
    }

    #[inline]
    pub(crate) fn last_pointer(&self) -> Option<(f32, f32)> {
        self.last_pointer
    }

    #[inline]
    pub(crate) fn has_live_key(&self, key: &str) -> bool {
        if key == self.primary_key {
            return true;
        }
        self.slots
            .iter()
            .flatten()
            .any(|slot| slot.key() == Some(key))
    }

    #[cfg(test)]
    pub(crate) fn visible_window_keys(&self) -> Vec<&str> {
        self.z_order
            .iter()
            .filter_map(|&idx| {
                let slot = self.slots.get(idx)?.as_ref()?;
                slot.visible().then(|| slot.key()).flatten()
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn focused_key(&self) -> Option<&str> {
        let idx = self.focused?;
        self.slots.get(idx)?.as_ref()?.key()
    }

    #[cfg(test)]
    pub(crate) fn window_frame(&self, key: &str) -> Option<[f32; 4]> {
        self.slots
            .iter()
            .flatten()
            .find(|s| s.key() == Some(key))
            .map(Slot::outer)
    }

    #[cfg(test)]
    pub(crate) fn interaction_state(&self) -> InteractionState {
        self.interaction
    }

    #[cfg(test)]
    pub(crate) fn z_order_slots(&self) -> &[usize] {
        &self.z_order
    }

    pub(crate) fn focused_rt(&self) -> Option<(&RuntimeCore, [f32; 4])> {
        let idx = self.focused?;
        let slot = self.slots.get(idx)?.as_ref()?;
        Some((slot.rt()?, slot.content()))
    }

    pub(crate) fn focused_rt_mut(&mut self) -> Option<(&mut RuntimeCore, [f32; 4])> {
        let idx = self.focused?;
        let slot = self.slots.get_mut(idx)?.as_mut()?;
        let content = slot.content();
        Some((slot.rt_mut()?, content))
    }

    pub(crate) fn with_focused_driver<R>(
        &mut self,
        f: impl FnOnce(&mut RuntimeCore, &mut dyn AppDriver, [f32; 4]) -> R,
    ) -> Option<R> {
        let idx = self.focused?;
        let slot = self.slots.get_mut(idx)?.as_mut()?;
        let content = slot.content();
        let mut f = Some(f);
        let mut out = None;
        slot.with_driver(&mut |rt, app| {
            if let Some(cb) = f.take() {
                out = Some(cb(rt, app, content));
            }
        });
        out
    }

    /// Opens an [`AnyWindowSpec`] as an in-canvas window, rejecting empty/duplicate keys cleanly.
    pub(crate) fn open_spec(&mut self, spec: AnyWindowSpec) -> Option<usize> {
        let key = spec.key();
        if key.is_empty() || self.has_live_key(key) {
            let reason = format!("empty or duplicate window key: {key:?}");
            spec.reject(reason);
            return None;
        }
        match spec.into_web_in_canvas() {
            Ok(pending) => Some(self.insert_window(pending)),
            Err(_) => None,
        }
    }

    pub(super) fn alloc_slot(&mut self, slot: Slot) -> usize {
        if let Some(pos) = self.slots.iter().position(Option::is_none) {
            self.slots[pos] = Some(slot);
            pos
        } else {
            let pos = self.slots.len();
            self.slots.push(Some(slot));
            pos
        }
    }

    /// Inserts a pre-validated [`PendingInCanvasWindow`] into the canvas stack.
    pub(crate) fn insert_window(&mut self, pending: PendingInCanvasWindow) -> usize {
        let mut win = pending.0;
        let used_cascade = win.resolve_initial_frame(self.canvas_size, self.scale, self.cascade);
        if used_cascade {
            self.cascade = self.cascade.wrapping_add(1);
        }
        let start_visible = win.start_visible();
        let open_inactive = win.open_inactive();
        win.connect_shared(self.waker.clone());
        let handle = win.handle().clone();
        let idx = self.alloc_slot(Slot::Window(win));
        let queue = Arc::clone(&self.handle_events);
        let wake = self.waker.clone();
        handle.bind_callback(
            Arc::new(move |ev| {
                crate::sync::lock_unpoisoned(&queue).push(ev);
                wake();
            }),
            idx,
        );
        if start_visible {
            self.show_window_slot(idx, !open_inactive);
        }
        idx
    }

    /// Inserts an in-canvas [`PendingWebOverlay`] (starts hidden until `OverlayHandle::show`).
    pub(crate) fn add_overlay(&mut self, pending: PendingWebOverlay) -> usize {
        let mut ov = pending.0;
        ov.connect(
            self.canvas_size,
            self.last_pointer,
            self.env(),
            self.waker.clone(),
            self.live_waker.clone(),
            self.wall_start,
        );
        self.alloc_slot(Slot::Overlay(ov))
    }

    /// Drains any windows queued globally via [`crate::open_window`].
    pub(crate) fn drain_opened(&mut self) -> bool {
        let opened = crate::windows::take_opened();
        if opened.is_empty() {
            return false;
        }
        let mut any = false;
        for spec in opened {
            if self.open_spec(spec).is_some() {
                any = true;
            }
        }
        if any {
            self.dirty_composite = true;
        }
        any
    }

    pub(super) fn raise_slot(&mut self, idx: usize) {
        let Some(band) = self.slots.get(idx).and_then(Option::as_ref).map(Slot::z_band) else {
            return;
        };
        self.z_order.retain(|&s| s != idx);
        let insert_at = self
            .z_order
            .iter()
            .position(|&s| {
                self.slots
                    .get(s)
                    .and_then(Option::as_ref)
                    .is_some_and(|other| other.z_band() > band)
            })
            .unwrap_or(self.z_order.len());
        self.z_order.insert(insert_at, idx);
        self.dirty_composite = true;
    }

    pub(super) fn resort_z_order(&mut self) {
        let slots = &self.slots;
        rune_core::sort::sort_by_u64_key_stable(&mut self.z_order, |&idx| {
            slots
                .get(idx)
                .and_then(Option::as_ref)
                .map_or(ZBand::NormalWindow, Slot::z_band) as u64
        });
        self.dirty_composite = true;
    }

    pub(super) fn set_focus(&mut self, next: Option<usize>) -> bool {
        let next = next.filter(|&idx| {
            self.slots
                .get(idx)
                .and_then(Option::as_ref)
                .is_some_and(Slot::accepts_focus)
        });
        if self.focused == next {
            return false;
        }
        if let Some(prev) = self.focused
            && let Some(slot) = self.slots.get_mut(prev).and_then(Option::as_mut)
        {
            let _ = slot.set_window_focus(false);
        }
        self.focused = next;
        if let Some(cur) = self.focused
            && self.host_focused
            && let Some(slot) = self.slots.get_mut(cur).and_then(Option::as_mut)
            && slot.rt().is_some_and(|rt| rt.semantic_view().commits() > 0)
        {
            let _ = slot.set_window_focus(true);
        }
        self.dirty_composite = true;
        true
    }

    pub(super) fn fallback_focus_after_hide(&mut self, hidden: usize) -> bool {
        if self.focused != Some(hidden) {
            return false;
        }
        let next = self
            .z_order
            .iter()
            .rev()
            .copied()
            .find(|&idx| {
                idx != hidden
                    && self
                        .slots
                        .get(idx)
                        .and_then(Option::as_ref)
                        .is_some_and(Slot::accepts_focus)
            });
        self.set_focus(next)
    }

    pub(super) fn show_window_slot(&mut self, idx: usize, focus: bool) -> bool {
        let env = self.env();
        let canvas = self.canvas_size;
        let wake = self.waker.clone();
        let live_wake = self.live_waker.clone();
        let wall_start = self.wall_start;
        let Some(Slot::Window(win)) = self.slots.get_mut(idx).and_then(Option::as_mut) else {
            return false;
        };
        win.ensure_started(canvas, env, wake, live_wake, wall_start);
        let was_visible = win.visible();
        win.set_visible_flag(true);
        win.sync_handle_placement(canvas, env.scale);
        if let Some(rt) = win.rt_mut() {
            rt.invalidate();
        }
        self.raise_slot(idx);
        let mut focus_changed = false;
        if focus {
            focus_changed = self.set_focus(Some(idx));
        }
        if !was_visible {
            self.dirty_composite = true;
        }
        focus_changed
    }

    pub(super) fn hide_window_slot(&mut self, idx: usize, run_on_close: bool) -> bool {
        let canvas = self.canvas_size;
        let scale = self.scale;
        let _ = machine::step(&mut self.interaction, InteractionEvent::WindowRemoved { slot: idx });
        if self.hovered == Some(idx) {
            self.hovered = None;
        }
        if self.pointer_capture == Some(idx) {
            self.pointer_capture = None;
        }
        if self.close_hovered == Some(idx) {
            self.close_hovered = None;
        }
        let Some(Slot::Window(win)) = self.slots.get_mut(idx).and_then(Option::as_mut) else {
            return false;
        };
        if let Some(rt) = win.rt_mut() {
            rt.pointer_leave();
        }
        win.set_visible_flag(false);
        win.sync_handle_placement(canvas, scale);
        if run_on_close {
            win.run_on_close();
        }
        self.z_order.retain(|&s| s != idx);
        self.dirty_composite = true;
        let focus_changed = self.fallback_focus_after_hide(idx);
        let outcome = self.step_rest_slot(idx, crate::window::RestEvent::Unseen);
        if !outcome.actions.is_empty() {
            self.pending_hidden_slots.push(idx);
        }
        focus_changed
    }

    pub(super) fn close_window_slot(&mut self, idx: usize, user_requested: bool, removed: &mut Vec<usize>) -> bool {
        let (keep_running, deferred) = {
            let Some(Slot::Window(win)) = self.slots.get_mut(idx).and_then(Option::as_mut) else {
                return false;
            };
            let deferred = if user_requested && win.is_started() {
                match win.run_on_close_request() {
                    Some(CloseResponse::Defer) => {
                        let forced = win
                            .rt_mut()
                            .is_some_and(|rt| matches!(rt.shell_request, Some(Shell::Close)));
                        if forced {
                            if let Some(rt) = win.rt_mut() {
                                rt.shell_request = None;
                            }
                            false
                        } else {
                            true
                        }
                    }
                    Some(CloseResponse::Close) | None => false,
                }
            } else {
                false
            };
            (win.keep_running(), deferred)
        };
        if deferred {
            self.dirty_composite = true;
            return false;
        }
        if keep_running {
            return self.hide_window_slot(idx, true);
        }
        let _ = machine::step(&mut self.interaction, InteractionEvent::WindowRemoved { slot: idx });
        if self.hovered == Some(idx) {
            self.hovered = None;
        }
        if self.pointer_capture == Some(idx) {
            self.pointer_capture = None;
        }
        if self.close_hovered == Some(idx) {
            self.close_hovered = None;
        }
        if let Some(Slot::Window(mut win)) = self.slots.get_mut(idx).and_then(Option::take) {
            win.run_on_close();
            win.finish_close(None);
            removed.push(idx);
        }
        self.z_order.retain(|&s| s != idx);
        self.dirty_composite = true;
        self.fallback_focus_after_hide(idx)
    }

    /// reachable and repositioning overlays.
    pub(crate) fn set_canvas_size(&mut self, size: (f32, f32), scale: f32) {
        let size = (sanitize_dim(size.0), sanitize_dim(size.1));
        let scale = sanitize_scale(scale);
        if self.canvas_size == size && self.scale == scale {
            return;
        }
        self.canvas_size = size;
        self.scale = scale;
        let ptr = self.last_pointer;
        for slot in self.slots.iter_mut().flatten() {
            match slot {
                Slot::Window(win) => {
                    let cur = win.outer();
                    let metrics = win.metrics();
                    let (nx, ny) = clamp_origin((cur[0], cur[1]), (cur[2], cur[3]), size, metrics.titled);
                    win.set_outer_rect([nx, ny, cur[2], cur[3]], size, scale);
                }
                Slot::Overlay(ov) => {
                    let _ = ov.reposition(size, ptr, scale);
                }
            }
        }
        if self.has_visible() {
            self.dirty_composite = true;
        }
    }

    pub(crate) fn set_system_dark(&mut self, dark: bool) {
        self.dark = dark;
        for slot in self.slots.iter_mut().flatten() {
            if let Some(rt) = slot.rt_mut() {
                rt.set_system_dark(dark);
            }
        }
        if self.has_visible() {
            self.dirty_composite = true;
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn sync_programmatic_url(&mut self, href: &str) -> bool {
        let mut changed = false;
        for slot in self.slots.iter_mut().flatten() {
            if let Some(rt) = slot.rt_mut()
                && rt.sync_programmatic_url(href)
            {
                changed = true;
            }
        }
        if changed && self.has_visible() {
            self.dirty_composite = true;
        }
        changed
    }

    /// Updates browser tab/canvas focus. Returns whether the primary canvas should change focus.
    pub(crate) fn set_host_focused(&mut self, focused: bool) -> bool {
        self.host_focused = focused;
        if !focused {
            let _ = machine::step(&mut self.interaction, InteractionEvent::Cancel);
            self.pointer_capture = None;
        }
        if let Some(idx) = self.focused {
            if let Some(slot) = self.slots.get_mut(idx).and_then(Option::as_mut) {
                let _ = slot.set_window_focus(focused);
            }
            self.dirty_composite = true;
            false
        } else {
            true
        }
    }

    /// Steps every visible in-canvas window and overlay runtime by `dt` seconds. Like the chrome and
    /// present walks below, it borrows `z_order` beside the disjoint `slots` field rather than
    /// cloning the order every frame.
    pub(crate) fn step_all(&mut self, dt: f64) -> StepSummary {
        let mut summary = StepSummary::default();
        for &idx in &self.z_order {
            let Some(slot) = self.slots.get_mut(idx).and_then(Option::as_mut) else {
                continue;
            };
            if !slot.visible() {
                continue;
            }
            let deliver_initial_focus = self.focused == Some(idx)
                && self.host_focused
                && slot.rt().is_some_and(|rt| rt.semantic_view().commits() == 0);
            let mut animating = false;
            slot.with_driver(&mut |rt, app| {
                animating = rt.frame(app, dt);
                if deliver_initial_focus {
                    let _ = rt.window_focus(app, true);
                }
            });
            if let Some(rt) = slot.rt() {
                summary.animating |= animating;
                summary.live_pending |= rt.live_pending();
                if animating || rt.has_pending_input() || rt.live_pending() || rt.stale() {
                    summary.wants_redraw = true;
                }
                if let Some(d) = rt.wake_deadline() {
                    summary.earliest_deadline = Some(match summary.earliest_deadline {
                        Some(best) => best.min(d),
                        None => d,
                    });
                }
            }
        }
        summary
    }



    /// Invokes `f` for every visible slot in bottom-to-top z-order with its [`ChromeStyle`] and
    /// mutable [`RuntimeCore`].
    pub(crate) fn for_each_visible_draw(
        &mut self,
        srgb_blend: bool,
        mut f: impl FnMut(usize, ChromeStyle, &mut RuntimeCore),
    ) {
        let scale = self.scale;
        let focused_slot = self.focused;
        let host_focused = self.host_focused;
        let close_hovered = self.close_hovered;
        let close_pressed = self.interaction.close_pressed_slot();
        for &idx in &self.z_order {
            let Some(slot) = self.slots.get_mut(idx).and_then(Option::as_mut) else {
                continue;
            };
            if !slot.visible() {
                continue;
            }
            let outer = slot.outer();
            let content = slot.content();
            let (titled, shadow, transparent) = match slot {
                Slot::Window(w) => (w.metrics().titled, w.shadow(), w.transparent()),
                Slot::Overlay(_) => (false, false, true),
            };
            let Some(rt) = slot.rt_mut() else { continue };
            let style = ChromeStyle {
                outer,
                content,
                scale,
                titled,
                shadow,
                transparent,
                focused: host_focused && focused_slot == Some(idx),
                dark: rt.surface_dark(),
                srgb_blend,
                close_hovered: close_hovered == Some(idx),
                close_pressed: close_pressed == Some(idx),
                clear_color: rt.clear_color(),
            };
            f(idx, style, rt);
        }
    }

    /// Marks visible windows/overlays as presented, clearing `dirty_composite` and returning any
    /// first-present `App::on_ready` callbacks to invoke asynchronously.
    pub(crate) fn mark_presented(&mut self) -> Vec<(crate::WindowHandle, OnWindow)> {
        let canvas = self.canvas_size;
        let scale = self.scale;
        let mut ready = Vec::new();
        let mut any_visible = false;
        for &idx in &self.z_order {
            let Some(slot) = self.slots.get_mut(idx).and_then(Option::as_mut) else {
                continue;
            };
            if !slot.visible() {
                continue;
            }
            any_visible = true;
            match slot {
                Slot::Window(w) => {
                    if let Some(cb) = w.mark_presented(canvas, scale) {
                        ready.push(cb);
                    }
                    if let Some(rt) = w.rt_mut() {
                        for id in rt.take_after_presented() {
                            rt.answer_after_presented(id, crate::PresentedOutcome::Presented(None));
                        }
                    }
                }
                Slot::Overlay(o) => {
                    o.mark_presented();
                    let rt = o.rt_mut();
                    for id in rt.take_after_presented() {
                        rt.answer_after_presented(id, crate::PresentedOutcome::Presented(None));
                    }
                }
            }
        }
        self.had_visible_last_draw = any_visible;
        self.dirty_composite = false;
        ready
    }

    /// Syncs live GPU adapter identity on each live in-canvas window's [`WindowHandle`], setting
    /// `info` only when `has_gpu(idx)` is true and clearing unattached/failed handles to `None`.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn sync_window_gpu_adapter_info(
        &self,
        info: Option<&std::sync::Arc<rune_gpu::AdapterInfo>>,
        has_gpu: impl Fn(usize) -> bool,
    ) {
        for (idx, slot) in self.slots.iter().enumerate() {
            if let Some(Slot::Window(w)) = slot {
                w.handle().set_gpu_adapter_info(info.filter(|_| has_gpu(idx)).cloned());
            }
        }
    }

    /// Invokes `f` on every live runtime's [`RuntimeCore`] (e.g. reattaching CPU/GPU text masks).
    pub(crate) fn for_each_rt_mut(&mut self, mut f: impl FnMut(&mut RuntimeCore)) {
        for slot in self.slots.iter_mut().flatten() {
            if let Some(rt) = slot.rt_mut() {
                f(rt);
            }
        }
    }

    /// Invokes `f` on every live slot's `(slot_index, &mut RuntimeCore)`.
    pub(crate) fn for_each_slot_rt_mut(&mut self, mut f: impl FnMut(usize, &mut RuntimeCore)) {
        for (idx, slot) in self.slots.iter_mut().enumerate() {
            if let Some(rt) = slot.as_mut().and_then(Slot::rt_mut) {
                f(idx, rt);
            }
        }
    }

    /// Permanently closes all live in-canvas windows and overlays during app teardown.
    pub(crate) fn shutdown(&mut self) {
        self.interaction = InteractionState::Idle;
        self.focused = None;
        self.hovered = None;
        self.pointer_capture = None;
        self.close_hovered = None;
        self.z_order.clear();
        self.pending_hidden_slots.clear();
        for slot in self.slots.iter_mut() {
            match slot.take() {
                Some(Slot::Window(mut w)) => {
                    if let Some(rt) = w.rt_mut() {
                        rt.host.window_frame = None;
                    }
                    w.finish_close(None);
                }
                Some(Slot::Overlay(mut o)) => o.close_now(),
                None => {}
            }
        }
    }
}