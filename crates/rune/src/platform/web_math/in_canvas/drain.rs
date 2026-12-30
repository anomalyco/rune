//! Request draining for [`InCanvasManager`]: global `open_window`, `WindowHandle`,
//! per-window `AppHandle`, overlay handle, and runtime frame/shell/focus requests.

use crate::app::{Activation, WindowRequest};
use crate::el::Shell;
use crate::overlay::options::local_rect_with_pointer;
use crate::window::WakeEvent;
use crate::window::frame::FrameRequest;
use crate::windows::PlaceRequest;
use crate::TitlebarAction;

use super::host::InCanvasManager;
use super::slot::Slot;
use super::{anchored_outer_rect, center_origin, clamp_content_size, sanitize_coord};

/// Upper bound on cascaded drain rounds per host turn to prevent re-entrant open/close loops.
const MAX_DRAIN_ROUNDS: usize = 8;

#[derive(Default)]
pub(crate) struct DrainResult {
    pub(crate) changed: bool,
    pub(crate) should_quit: bool,
    pub(crate) focus_changed: bool,
    pub(crate) primary_focused: bool,
    pub(crate) removed_slots: Vec<usize>,
    pub(crate) unhandled_focus: Option<(std::num::NonZeroU64, String)>,
}

impl InCanvasManager {
    fn apply_frame_request(&mut self, idx: usize, req: FrameRequest) -> bool {
        let canvas = self.canvas_size;
        let scale = self.scale;
        let Some(Slot::Window(win)) = self.slots.get_mut(idx).and_then(Option::as_mut) else {
            return false;
        };
        let mut outer = win.outer();
        let metrics = win.metrics();
        let mut changed = false;
        if let Some(raw_size) = req.size {
            let clamped = clamp_content_size(
                raw_size,
                win.min_content(),
                win.max_content(),
                win.aspect_ratio(),
            );
            let next = anchored_outer_rect(outer, clamped, win.resize_anchor(), metrics.titled);
            if next != outer {
                outer = next;
                changed = true;
            }
        }
        if req.center {
            let (cx, cy) = center_origin((outer[2], outer[3]), canvas);
            if outer[0] != cx || outer[1] != cy {
                outer[0] = cx;
                outer[1] = cy;
                changed = true;
            }
        }
        if changed {
            win.set_outer_rect(outer, canvas, scale);
            self.dirty_composite = true;
        }
        if let Some(edge) = req.resize_drag
            && let Some(pos) = self.last_pointer
        {
            self.start_resize_drag(idx, edge, pos);
            changed = true;
        }
        changed
    }

    fn apply_place_request(&mut self, idx: usize, req: &PlaceRequest) {
        let canvas = self.canvas_size;
        let scale = self.scale;
        let ptr = self.last_pointer;
        let Some(Slot::Window(win)) = self.slots.get_mut(idx).and_then(Option::as_mut) else {
            return;
        };
        let metrics = win.metrics();
        let content = metrics.content_from_outer(win.outer());
        let local = local_rect_with_pointer(PlaceRequest::at((content[2], content[3])), Some(req.placement), canvas, ptr);
        let size = clamp_content_size((local[2], local[3]), win.min_content(), win.max_content(), win.aspect_ratio());
        let outer_size = metrics.outer_from_content(size);
        win.set_outer_rect([sanitize_coord(local[0]), sanitize_coord(local[1]), outer_size.0, outer_size.1], canvas, scale);
        self.dirty_composite = true;
    }

    fn focus_by_key(&mut self, key: &str) -> bool {
        if key.is_empty() {
            return false;
        }
        if key == self.primary_key {
            return self.set_focus(None);
        }
        let target = self.slots.iter().enumerate().find_map(|(idx, slot)| {
            let s = slot.as_ref()?;
            (s.key() == Some(key) && s.visible()).then_some(idx)
        });
        if let Some(idx) = target {
            self.raise_slot(idx);
            return self.set_focus(Some(idx));
        }
        false
    }

    fn drain_handle_event(&mut self, ev: WakeEvent, out: &mut DrainResult) {
        match ev {
            WakeEvent::Window(idx, req) => {
                out.changed = true;
                match req {
                    WindowRequest::Open(_) => {
                        if self.show_window_slot(idx, true) {
                            out.focus_changed = true;
                        }
                    }
                    WindowRequest::Show => {
                        if self.show_window_slot(idx, false) {
                            out.focus_changed = true;
                        }
                    }
                    WindowRequest::Hide => {
                        if self.hide_window_slot(idx, false) {
                            out.focus_changed = true;
                        }
                    }
                    WindowRequest::Close => {
                        if self.close_window_slot(idx, false, &mut out.removed_slots) {
                            out.focus_changed = true;
                        }
                    }
                }
            }
            WakeEvent::Focus(idx) => {
                if self.slots.get(idx).and_then(Option::as_ref).is_some_and(Slot::visible) {
                    self.raise_slot(idx);
                    if self.set_focus(Some(idx)) {
                        out.focus_changed = true;
                    }
                    out.changed = true;
                }
            }
            WakeEvent::Level(idx, on) => {
                if let Some(Slot::Window(win)) = self.slots.get_mut(idx).and_then(Option::as_mut)
                    && win.always_on_top() != on
                {
                    win.set_always_on_top(on);
                    self.resort_z_order();
                    out.changed = true;
                }
            }
            WakeEvent::Position(idx, (px, py)) => {
                let s = self.scale;
                let canvas = self.canvas_size;
                if let Some(Slot::Window(win)) = self.slots.get_mut(idx).and_then(Option::as_mut) {
                    let cur = win.outer();
                    win.set_outer_rect([px as f32 / s, py as f32 / s, cur[2], cur[3]], canvas, s);
                    self.dirty_composite = true;
                    out.changed = true;
                }
            }
            WakeEvent::LogicalPosition(idx, (lx, ly)) => {
                let s = self.scale;
                let canvas = self.canvas_size;
                if (lx as f32).is_finite()
                    && (ly as f32).is_finite()
                    && let Some(Slot::Window(win)) = self.slots.get_mut(idx).and_then(Option::as_mut)
                {
                    let cur = win.outer();
                    win.set_outer_rect([lx as f32, ly as f32, cur[2], cur[3]], canvas, s);
                    self.dirty_composite = true;
                    out.changed = true;
                }
            }
            WakeEvent::OuterFrame(idx, (lx, ly), size) => {
                let s = self.scale;
                let canvas = self.canvas_size;
                if (lx as f32).is_finite()
                    && (ly as f32).is_finite()
                    && let Some(Slot::Window(win)) = self.slots.get_mut(idx).and_then(Option::as_mut)
                {
                    let metrics = win.metrics();
                    let raw_content = (size.0, (size.1 - metrics.titlebar_height()).max(1.0));
                    let content = clamp_content_size(
                        raw_content,
                        win.min_content(),
                        win.max_content(),
                        win.aspect_ratio(),
                    );
                    let outer_size = metrics.outer_from_content(content);
                    win.set_outer_rect([lx as f32, ly as f32, outer_size.0, outer_size.1], canvas, s);
                    self.dirty_composite = true;
                    out.changed = true;
                }
            }
            WakeEvent::Place(idx, req) => {
                self.apply_place_request(idx, &req);
                out.changed = true;
            }
            WakeEvent::ResizeAnchor(idx, anchor) => {
                if let Some(Slot::Window(win)) = self.slots.get_mut(idx).and_then(Option::as_mut) {
                    win.set_resize_anchor(anchor);
                }
            }
            WakeEvent::SizeLimits(idx, limits) => {
                if let Some(Slot::Window(win)) = self.slots.get_mut(idx).and_then(Option::as_mut) {
                    let (min, max) = limits.as_tuple();
                    win.set_size_limits(min, max);
                }
            }
            WakeEvent::AspectRatio(idx, ratio) => {
                if let Some(Slot::Window(win)) = self.slots.get_mut(idx).and_then(Option::as_mut) {
                    win.set_aspect_ratio(ratio);
                }
            }
            WakeEvent::KeepAwake(idx, on) => {
                if let Some(Slot::Window(win)) = self.slots.get_mut(idx).and_then(Option::as_mut) {
                    win.handle().set_keep_awake_state(on);
                    if let Some(rt) = win.rt_mut() {
                        let _ = rt.set_keep_awake(on);
                    }
                }
            }
            WakeEvent::InhibitShortcuts(idx, on) => {
                if let Some(Slot::Window(win)) = self.slots.get_mut(idx).and_then(Option::as_mut) {
                    win.handle().set_inhibit_shortcuts_state(on);
                    if let Some(rt) = win.rt_mut() {
                        let _ = rt.set_inhibit_shortcuts(on);
                    }
                }
            }
            WakeEvent::SystemChrome(idx, chrome) => {
                if let Some(Slot::Window(win)) = self.slots.get_mut(idx).and_then(Option::as_mut) {
                    win.handle().set_system_chrome_state(chrome);
                    if let Some(rt) = win.rt_mut() {
                        let _ = rt.set_system_chrome(chrome);
                        let _ = rt.host.system_chrome.take_change();
                    }
                }
            }
            WakeEvent::Frame(idx, req) => {
                if self.apply_frame_request(idx, req) {
                    out.changed = true;
                }
            }
            _ => {}
        }
    }

    /// Drains global `open_window` queues, `WindowHandle` requests, per-window `AppHandle`
    /// requests/updates, overlay handle requests/updates, and per-runtime shell/frame requests.
    pub(crate) fn drain_all(&mut self, primary_focus_req: Option<(std::num::NonZeroU64, String)>) -> DrainResult {
        let mut out = DrainResult::default();
        let mut latest_focus: Option<(std::num::NonZeroU64, String)> = primary_focus_req;
        for _ in 0..MAX_DRAIN_ROUNDS {
            let mut progress = false;
            if self.drain_opened() {
                progress = true;
                out.changed = true;
            }
            let handle_events = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.handle_events));
            if !handle_events.is_empty() {
                progress = true;
                for ev in handle_events {
                    self.drain_handle_event(ev, &mut out);
                }
            }
            let len = self.slots.len();
            for idx in 0..len {
                let is_window = matches!(self.slots.get(idx).and_then(Option::as_ref), Some(Slot::Window(_)));
                let is_overlay = matches!(self.slots.get(idx).and_then(Option::as_ref), Some(Slot::Overlay(_)));
                if is_window {
                    let (req, had_updates, frame_req, limits, ratio, anchor, shell, user_close, titlebar_act, focus_req) = {
                        let Some(Slot::Window(win)) = self.slots.get_mut(idx).and_then(Option::as_mut) else {
                            continue;
                        };
                        let req = win.take_window_requests();
                        let had_updates = win.drain_updates();
                        let (frame_req, limits, ratio, anchor, shell, user_close, titlebar_act, focus_req) =
                            if let Some(rt) = win.rt_mut() {
                                let _ = rt.host.window_title.take_change();
                                let _ = rt.host.window_backdrop_request.take();
                                let _ = rt.host.window_color_scheme.take();
                                let _ = rt.host.represented_file.take_change();
                                let _ = rt.host.document_edited.take_change(); let _ = rt.host.standard_undo_state.take_change();
                                rt.host.confirm_leave.take_change();
                                let _ = rt.host.system_chrome.take_change();
                                let _ = rt.host.window_keep_awake.take();
                                let _ = rt.host.window_inhibit_shortcuts.take();
                                rt.refuse_user_presence();
                                rt.refuse_auth_session("in-app authentication sessions are not supported on web");
                                rt.refuse_payment("payment sheets are unavailable on web");
                                (
                                    rt.host.window_frame.take(),
                                    rt.host.window_size_limits.take(),
                                    rt.host.window_aspect_ratio.take(),
                                    rt.host.window_resize_anchor.take(),
                                    rt.shell_request.take(),
                                    rt.take_user_close_request(),
                                    rt.take_titlebar_action(),
                                    rt.host.pending_focus_window.take(),
                                )
                            } else {
                                (None, None, None, None, None, false, None, None)
                            };
                        (req, had_updates, frame_req, limits, ratio, anchor, shell, user_close, titlebar_act, focus_req)
                    };
                    if let Some((ord, key)) = focus_req
                        && latest_focus.as_ref().is_none_or(|(prev, _)| ord >= *prev)
                    {
                        latest_focus = Some((ord, key));
                    }
                    if had_updates {
                        progress = true;
                        out.changed = true;
                    }
                    if let Some(scheme) = req.color_scheme {
                        crate::window::set_app_color_scheme_state(scheme);
                        out.changed = true;
                    }
                    if req.quit.is_some() {
                        out.should_quit = true;
                        out.changed = true;
                    }
                    if let Some(anchor) = anchor
                        && let Some(Slot::Window(win)) = self.slots.get_mut(idx).and_then(Option::as_mut)
                    {
                        win.set_resize_anchor(anchor);
                    }
                    if let Some(limits) = limits
                        && let Some(Slot::Window(win)) = self.slots.get_mut(idx).and_then(Option::as_mut)
                    {
                        let (min, max) = limits.as_tuple();
                        win.set_size_limits(min, max);
                    }
                    if let Some(ratio) = ratio
                        && let Some(Slot::Window(win)) = self.slots.get_mut(idx).and_then(Option::as_mut)
                    {
                        win.set_aspect_ratio(ratio);
                    }
                    if let Some(pos) = req.position {
                        self.drain_handle_event(WakeEvent::Position(idx, pos), &mut out);
                        progress = true;
                    }
                    if let Some(pos) = req.logical_position {
                        self.drain_handle_event(WakeEvent::LogicalPosition(idx, pos), &mut out);
                        progress = true;
                    }
                    if let Some(place) = req.place {
                        self.apply_place_request(idx, &place);
                        out.changed = true;
                        progress = true;
                    }
                    if let Some(frame_req) = frame_req
                        && self.apply_frame_request(idx, frame_req)
                    {
                        out.changed = true;
                        progress = true;
                    }
                    if matches!(titlebar_act, Some(TitlebarAction::Drag))
                        && let Some(pos) = self.last_pointer
                    {
                        self.start_titlebar_drag(idx, pos);
                        progress = true;
                    }
                    if let Some(wreq) = req.window {
                        self.drain_handle_event(WakeEvent::Window(idx, wreq), &mut out);
                        progress = true;
                        continue;
                    }
                    if req.activation == Some(Activation::Focus) {
                        self.drain_handle_event(WakeEvent::Focus(idx), &mut out);
                        progress = true;
                    }
                    match shell {
                        Some(Shell::Quit | Shell::Relaunch) => {
                            out.should_quit = true;
                            out.changed = true;
                        }
                        Some(Shell::Close) => {
                            if self.close_window_slot(idx, false, &mut out.removed_slots) {
                                out.focus_changed = true;
                            }
                            out.changed = true;
                            progress = true;
                        }
                        None if user_close => {
                            if self.close_window_slot(idx, true, &mut out.removed_slots) {
                                out.focus_changed = true;
                            }
                            out.changed = true;
                            progress = true;
                        }
                        None => {}
                    }
                } else if is_overlay {
                    let canvas = self.canvas_size;
                    let ptr = self.last_pointer;
                    let scale = self.scale;
                    let drain = {
                        let Some(Slot::Overlay(ov)) = self.slots.get_mut(idx).and_then(Option::as_mut) else {
                            continue;
                        };
                        ov.drain(canvas, ptr, scale)
                    };
                    if drain.changed {
                        self.dirty_composite = true;
                        out.changed = true;
                        progress = true;
                    }
                    if drain.closed {
                        if self.hovered == Some(idx) {
                            self.hovered = None;
                        }
                        if self.pointer_capture == Some(idx) {
                            self.pointer_capture = None;
                        }
                        self.slots[idx] = None;
                        self.z_order.retain(|&s| s != idx);
                        out.removed_slots.push(idx);
                        if self.fallback_focus_after_hide(idx) {
                            out.focus_changed = true;
                        }
                        self.dirty_composite = true;
                        out.changed = true;
                        progress = true;
                        continue;
                    }
                    if drain.became_visible {
                        self.raise_slot(idx);
                    }
                    if drain.became_hidden {
                        if self.hovered == Some(idx) {
                            self.hovered = None;
                        }
                        if self.pointer_capture == Some(idx) {
                            self.pointer_capture = None;
                        }
                        self.z_order.retain(|&s| s != idx);
                        if self.fallback_focus_after_hide(idx) {
                            out.focus_changed = true;
                        }
                    }
                    if drain.request_keys && self.set_focus(Some(idx)) {
                        out.focus_changed = true;
                    }
                    if drain.release_keys && self.focused == Some(idx) && self.fallback_focus_after_hide(idx) {
                        out.focus_changed = true;
                    }
                }
            }
            if !progress {
                break;
            }
        }
        if let Some((ord, key)) = latest_focus {
            if self.focus_by_key(&key) {
                out.focus_changed = true;
                out.changed = true;
            } else {
                out.unhandled_focus = Some((ord, key));
            }
        }
        out.primary_focused = self.primary_should_have_focus();
        out
    }

}
