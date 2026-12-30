//! Dispatch browser DOM events and commit activation-sensitive input inside its handler.

use crate::platform::web::app::WebAppExt as _;
#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use std::sync::Arc;

use rune_window::keyboard::ModifiersState;
use rune_window::window::Window;

use super::{hide_menu, sync_field_copy, sync_gesture, sync_key, sync_tab_exit, sync_visual_viewport, sync_wheel};
use crate::platform::web::{Draw, INSETS, LARGE_VIEWPORT, PRIMARY_POINTER, Running, file_dialog, hover_none};
use crate::platform::web_math::{self, platform_events::PrimaryPointer};

// Direct typed numeric bridge tags matching `platform/web/bridge.js`.
const FAST_MODS: u8 = 1;
const FAST_POINTER_CANCEL: u8 = 2;
const FAST_A11Y_SETTLE: u8 = 3;
const FAST_A11Y_IDLE: u8 = 4;
const FAST_A11Y_FLUSH: u8 = 5;
const FAST_POINTER_MOTION: u8 = 6;
const FAST_HOVER: u8 = 7;
const FAST_SCROLL: u8 = 8;
const FAST_TOUCH_HANDLE_DRAG: u8 = 9;
const FAST_TOUCH_HOLD_CONFIRM: u8 = 10;

/// Stack-parsed `viewport` snapshot emitted by `platform.js`, bypassing `rune_json::Value`
/// tree allocations on high-frequency `visualViewport` resize/scroll bursts.
pub(super) struct FastViewport {
    h: f32,
    insets: [f32; 4],
    visual: Option<web_math::viewport_keyboard::WebVisualViewport>,
    pinch_scale: f32,
}

fn parse_opt_nonneg_f32(token: &str) -> Option<f32> {
    if token == "null" {
        Some(0.0)
    } else {
        Some(token.parse::<f64>().ok()?.max(0.0) as f32)
    }
}

/// Parses `platform.js`'s canonical `{"kind":"viewport","h":...,"insets":[...],"visual":...}`
/// payload directly off `raw` without heap allocations; returns `None` to fall back to
/// `rune_json` on any unexpected shape.
pub(super) fn parse_fast_viewport(raw: &str) -> Option<FastViewport> {
    let rest = raw.strip_prefix(r#"{"kind":"viewport","h":"#)?;
    let (h_str, rest) = rest.split_once(r#","insets":["#)?;
    let h = parse_opt_nonneg_f32(h_str)?;
    let (insets_str, rest) = rest.split_once(r#"],"visual":"#)?;
    let mut insets = [0.0f32; 4];
    let mut parts = insets_str.split(',');
    for slot in &mut insets {
        *slot = parse_opt_nonneg_f32(parts.next()?)?;
    }
    if parts.next().is_some() {
        return None;
    }
    let visual_str = rest.strip_suffix('}')?;
    let (visual, pinch_scale) = if visual_str == "null" {
        (None, 1.0)
    } else {
        let inner = visual_str.strip_prefix('[')?.strip_suffix(']')?;
        let mut vp = inner.split(',');
        let top = vp.next()?.parse::<f64>().ok()? as f32;
        let bottom = vp.next()?.parse::<f64>().ok()? as f32;
        let layout_h = vp.next()?.parse::<f64>().ok()? as f32;
        let scale = match vp.next() {
            None => 1.0,
            Some(s) => s.parse::<f64>().ok()? as f32,
        };
        if vp.next().is_some() {
            return None;
        }
        (
            web_math::viewport_keyboard::resolve_scaled_visual_viewport(top, bottom, layout_h, scale),
            web_math::viewport_keyboard::sanitize_pinch_scale(scale),
        )
    };
    Some(FastViewport { h, insets, visual, pinch_scale })
}

impl Running {
    fn apply_viewport_values(
        &mut self,
        insets: [f32; 4],
        h: f32,
        parsed: Option<web_math::viewport_keyboard::WebVisualViewport>,
        pinch_scale: f32,
        window: &Arc<Window>,
    ) -> bool {
        let visual_moved = self.input.visual_viewport != parsed;
        self.input.visual_viewport = parsed;
        let pinch_scale = web_math::viewport_keyboard::sanitize_pinch_scale(pinch_scale);
        let pinch_moved = pinch_scale != self.input.pinch_scale;
        self.input.pinch_scale = pinch_scale;
        let (phys, scale) = (window.inner_size(), self.current_device_scale(window));
        let text_focused = self.app.rt().web_has_text_proxy_focus();
        let applied = web_math::viewport_keyboard::apply_web_viewport(self.app.rt_mut(), &mut self.input.viewport_kb, web_math::viewport_keyboard::WebViewportSample {
            layout_w: phys.width as f32 / scale, layout_h: phys.height as f32 / scale, large_h: h,
            visual: parsed.map(|v| v.band), embedded: self.input.embedded_viewport, hover_none: hover_none(), text_focused,
        });
        let (moved, insets_moved) = if self.doc_scope.is_foreign() { (false, false) } else { (LARGE_VIEWPORT.replace(h) != h, INSETS.replace(insets) != insets) };
        if moved {
            self.resize_surface(window, phys, scale);
            self.app.rt_mut().invalidate();
            return true;
        }
        let mut pinch_resized = false;
        if pinch_moved && self.pinch_zoom_eligible() {
            pinch_resized = self.resize_surface_changed(window, phys, scale);
            if pinch_resized {
                self.frame_touch.mark_full();
                self.app.rt_mut().invalidate();
                if self.is_doc_visible() && !self.raf_wake.is_occluded() {
                    self.frame_cap.arm_urgent();
                    self.resize_redraw.resized();
                } else {
                    self.note_covered_dirty();
                }
            }
        }
        if insets_moved {
            self.app.rt_mut().invalidate();
            return true;
        }
        if !visual_moved && !applied.needs_frame {
            return false;
        }
        let displaced_unzoomed = parsed.is_some_and(|v| !v.zoomed && v.displaced);
        if !displaced_unzoomed && (applied.needs_frame || text_focused) {
            return !pinch_resized;
        }
        let bridge_visual = parsed.filter(|v| !v.zoomed).map(|v| (v.band, v.displaced));
        let app_handles_keyboard = self.app.rt().app_handles_keyboard();
        if bridge_visual != self.input.visual_viewport_sent
            || self.input.app_handles_keyboard_sent != app_handles_keyboard
        {
            self.input.visual_viewport_sent = bridge_visual;
            self.input.app_handles_keyboard_sent = app_handles_keyboard;
            let ([top, bottom, layout_h], displaced) = bridge_visual.unwrap_or(([0.0; 3], false));
            sync_visual_viewport(&self.input.handle, top, bottom, layout_h, app_handles_keyboard, displaced);
        }
        !pinch_resized && (applied.needs_frame || text_focused)
    }

    fn apply_viewport(&mut self, event: &rune_json::Value, window: &Arc<Window>) -> bool {
        let insets = std::array::from_fn(|i| event["insets"][i].as_f64().unwrap_or(0.0).max(0.0) as f32);
        let h = event["h"].as_f64().unwrap_or(0.0).max(0.0) as f32;
        let parsed = web_math::viewport_keyboard::parse_web_visual_viewport(&event["visual"]);
        let pinch_scale = web_math::viewport_keyboard::parse_web_pinch_scale(&event["visual"]);
        self.apply_viewport_values(insets, h, parsed, pinch_scale, window)
    }

    /// Dispatches a stack-parsed `viewport` event without `rune_json::Value` allocations.
    pub(super) fn apply_fast_viewport(&mut self, vp: FastViewport, window: &Arc<Window>) -> bool {
        if matches!(self.draw, Draw::TerminalFailed) { return false; }
        let redraw = self.apply_viewport_values(vp.insets, vp.h, vp.visual, vp.pinch_scale, window);
        if redraw { self.frame_touch.mark_full(); }
        redraw
    }

    fn apply_mods_bits(&mut self, bits: u32) -> bool {
        let next = crate::input::host_events::modifiers_from_web_flags(
            (bits & 1) != 0,
            (bits & 2) != 0,
            (bits & 4) != 0,
            (bits & 8) != 0,
            (bits & 16) != 0,
            (bits & 32) != 0,
            (bits & 64) != 0,
            (bits & 128) != 0,
            (bits & 256) != 0,
        );
        let redraw = self.app.sync_modifiers(&mut self.input.mods, next);
        if redraw { self.frame_touch.mark_full(); }
        redraw
    }

    fn apply_pointer_cancel(&mut self, lost_capture: bool, window: &Arc<Window>) -> bool {
        if !crate::input::host_events::pointer_cancel(self.app.rt_mut(), &mut self.input.control_click, lost_capture) {
            return false;
        }
        self.frame_touch.mark_full();
        self.cursor.apply(window, crate::el::Cursor::Default, false);
        self.commit_dom_frame(window, false);
        true
    }

    fn apply_a11y_timer(&mut self, idle: bool, attempt: u32) {
        let attempt = crate::machine::Attempt(attempt);
        let (rt, now) = (self.app.rt(), crate::time::Instant::now());
        let ev = if idle { rt.web_a11y_idle_event(attempt, now) } else { rt.web_a11y_settle_event(attempt, now) };
        self.run_a11y_schedule(ev);
    }

    fn apply_touch_hold_confirm(&mut self, attempt: u32, window: &Arc<Window>) -> bool {
        if !self.app.confirm_touch_hold(crate::machine::Attempt(attempt)) { return false; }
        self.input.touch_selection.note_touch_selection();
        self.frame_touch.mark_full();
        self.commit_dom_frame(window, false);
        true
    }

    fn apply_touch_handle_drag(&mut self, x: f32, y: f32, window: &Arc<Window>) -> bool {
        let changed = self.app.touch_handle_drag(x, y);
        if !changed && !self.input.touch_selection.is_dragging() { return false; }
        self.frame_touch.mark_full();
        self.commit_dom_frame(window, false);
        true
    }

    fn apply_pointer_motion(&mut self, dx: f32, dy: f32) -> bool {
        if !self.app.rt().pointer_locked() || (dx == 0.0 && dy == 0.0) { return false; }
        self.app.rt_mut().pointer_motion(dx, dy);
        true
    }

    pub(in crate::platform::web) fn apply_scroll(&mut self, y: f32, window: &Window) -> bool {
        let (moved, hover) = {
            let rt = self.app.rt_mut();
            let before = rt.page_scroll_y();
            let moved = rt.set_page_scroll(y);
            // The pointer keeps its place on screen while the band moves under it.
            let turned = rt.page_scroll_y() - before;
            let hover = (turned != 0.0).then(|| rt.pointer().filter(|_| !rt.touching()).map(|(x, y)| (x, y + turned))).flatten();
            (moved, hover)
        };
        if let Some((x, y)) = hover {
            self.app.pointer_move(x, y);
        }
        let _ = self.sync_occluded_document_band(window);
        moved
    }

    fn apply_hover(&mut self, wx: f32, wy: f32) -> bool {
        if self.app.rt().touching() { return false; }
        let Some((x, y)) = self.app.map_window_point(wx, wy) else { return self.app.rt_mut().observe_pointer_leave(); };
        let offset = self.app.rt().page_window().0;
        // The mirror's pointer is in window points; the canvas draws the band.
        self.app.observe_pointer(x, y + offset)
    }

    fn enter_fast_dom_input(&mut self, window: &Arc<Window>) -> crate::input::time::Scope {
        self.frame_touch.mark_full();
        let scope = crate::input::time::arrived_now();
        self.frame_reports.note_input_now();
        if let Some(at) = crate::input::time::current() {
            self.note_frame_cap_input(window, at);
        }
        scope
    }

    /// Handles one high-frequency non-text DOM event delivered over the direct typed numeric
    /// bridge, bypassing `JSON.stringify`, `Zeroizing<String>`, and `rune_json::parse_owned`.
    pub(super) fn input_fast_event(&mut self, tag: u8, arg0: u32, x: f32, y: f32, window: &Arc<Window>) -> bool {
        if matches!(self.draw, Draw::TerminalFailed) { return false; }
        match tag {
            FAST_MODS => self.apply_mods_bits(arg0),
            FAST_POINTER_CANCEL => self.apply_pointer_cancel(arg0 != 0, window),
            FAST_A11Y_SETTLE => { self.apply_a11y_timer(false, arg0); false }
            FAST_A11Y_IDLE => { self.apply_a11y_timer(true, arg0); false }
            FAST_A11Y_FLUSH => {
                self.run_a11y_schedule(crate::runtime::web_a11y::schedule::ScheduleEvent::ConsumerDemand);
                false
            }
            FAST_POINTER_MOTION => {
                let _input = self.enter_fast_dom_input(window);
                self.apply_pointer_motion(x, y)
            }
            FAST_HOVER => {
                let _input = self.enter_fast_dom_input(window);
                self.apply_hover(x, y)
            }
            FAST_SCROLL => {
                self.frame_touch.mark_full();
                self.apply_scroll(x, window)
            }
            FAST_TOUCH_HANDLE_DRAG => self.apply_touch_handle_drag(x, y, window),
            FAST_TOUCH_HOLD_CONFIRM => self.apply_touch_hold_confirm(arg0, window),
            _ => false,
        }
    }

    fn apply_primary_pointer(&mut self, event: &rune_json::Value) -> bool {
        let pointer = web_math::platform_events::parse_primary_pointer(event);
        if PRIMARY_POINTER.replace(pointer) == pointer { return false; }
        if pointer == PrimaryPointer::Hover && self.input.viewport_kb.reset_for_hover() { self.app.rt_mut().clear_web_resized_viewport(); }
        self.app.rt_mut().invalidate();
        true
    }

    fn clear_touch_handles(&mut self) {
        self.app.touch_handle_release();
        if let Some(pose) = self.input.touch_selection.on_hide_or_blur() {
            super::sync_touch_handles(
                &self.input.handle,
                pose.visible,
                pose.start.x,
                pose.start.top,
                pose.start.bottom,
                pose.start.visible,
                pose.end.x,
                pose.end.top,
                pose.end.bottom,
                pose.end.visible,
            );
        }
    }

    fn finish_focus(&mut self, focus: web_math::platform_events::FocusChange, window: &Arc<Window>) {
        if !focus.focused {
            self.input.mods = ModifiersState::empty();
            self.app.rt_mut().set_key_modifier_state(crate::KeyModifierState::default());
            self.input.control_click = false;
            self.clear_touch_handles();
            if focus.changed {
                self.cursor.apply(window, crate::el::Cursor::Default, false);
            }
        }
    }

    fn commit_dom_frame(&mut self, window: &Arc<Window>, activate: bool) {
        self.commit_event_frame();
        self.commit_requests(window);
        self.sync_input(activate);
        self.sync_native_views();
    }

    fn commit_hidden(&mut self, window: &Arc<Window>) {
        crate::input::host_events::hide_reset(self.app.rt_mut(), &mut self.input.mods, &mut self.input.control_click);
        hide_menu(&self.input.handle);
        self.clear_touch_handles();
        self.app.resolve_popup(None).ok();
        self.cursor.apply(window, crate::el::Cursor::Default, false);
        // Commit cancellation, FocusLost, FinishIme and poll now: browsers pause rAF while hidden.
        self.commit_dom_frame(window, false);
        // Mirror native `window/host/lifecycle/close/release.rs`: clear pending confirmations and
        // shut down `PresentBridge` before `rt.release_hidden()` so retained `base_instances` /
        // `contents` free immediately, hidden `InlinePresenter` momentum wakes stop, and no stale
        // retained hit target or property splice can reference dropped atlas/image handles.
        self.frame_cap.reset_timing();
        let _ = crate::window::rest::step(&mut self.rest, crate::window::RestEvent::Unseen);
        let caches_before = self.app.rt().text.atlas.resident_caches.len();
        let tiles_before = self.app.rt().text.atlas.resident_cache_tiles.len();
        {
            let rt = self.app.rt_mut();
            rt.drop_images();
            rt.rest();
            rt.release_hidden();
        }
        let _ = self.app.trim_compositor_caches(crate::compose::CacheTrim::Rest { all: true });
        if let Some(cpu) = self.draw.cpu_mut() {
            let outcome = cpu.give_back(true, &mut self.app.rt_mut().text.atlas.resident_caches);
            if outcome.evicted_caches {
                self.app.rt_mut().invalidate();
            }
            if outcome.cleared_backing {
                self.frame_touch.mark_full();
                self.last_presented = None;
            }
        }
        if let Some(side) = self.draw.gpu_mut() {
            side.damage.reset();
            let rt = self.app.rt_mut();
            side.renderer.core.sync_outline_used_rows(rt.text.atlas.outlines.rows());
            let _ = side.renderer.give_back(true, &mut rt.text.atlas.resident_caches, &rt.images);
            let _ = side.renderer.core.shrink_empty_glyph_atlas(&rt.text.atlas);
            side.renderer.trim_uploads();
            let atlas = &mut rt.text.atlas;
            let resident = &atlas.resident_caches;
            atlas.resident_cache_tiles.retain(|node, _| resident.contains_key(node));
            let evicted = atlas.resident_caches.len() != caches_before
                || atlas.resident_cache_tiles.len() != tiles_before;
            if evicted {
                rt.invalidate();
            }
            if crate::platform::web::gpu::unconfigure_surface(side) {
                self.frame_touch.mark_full();
                self.last_presented = None;
            }
        }
        self.reset_idle_surface();
        self.in_canvas.give_back_cpu();
        self.in_canvas.give_back_gpu();
    }

    /// Handles one DOM event. Returns whether a frame must be drawn: a page's scroll only draws
    /// when it moves the band (the browser's compositor scrolls the pixels Rune already drew).
    pub(in crate::platform::web) fn input_event(&mut self, event: &mut rune_json::Value, window: &Arc<Window>) -> bool {
        if matches!(self.draw, Draw::TerminalFailed) { return false; }
        let focus_ev = (event["kind"].as_str() == Some("focus"))
            .then(|| event["focused"].as_bool().unwrap_or(false));
        if let Some(focused) = focus_ev {
            self.on_window_focus_changed(focused, crate::time::Instant::now());
        }
        if let Some(redraw) = self.in_canvas_bridge_event(event, window) {
            if let Some(focused) = focus_ev { let _ = self.frame_cap.set_focused(focused); }
            return redraw;
        }
        use web_math::platform_events::{self as pe, InitAction, VisibilityAction};
        if event["kind"].as_str() == Some("mods") {
            let flag = |k: &str| u32::from(event[k].as_bool().unwrap_or(false));
            let bits = flag("shift")
                | (flag("ctrl") << 1)
                | (flag("alt") << 2)
                | (flag("meta") << 3)
                | (flag("capsLock") << 4)
                | (flag("numLock") << 5)
                | (flag("scrollLock") << 6)
                | (flag("altGraph") << 7)
                | (flag("hyper") << 8);
            return self.apply_mods_bits(bits);
        }
        if event["kind"].as_str() == Some("pointer_cancel") {
            return self.apply_pointer_cancel(event["lost_capture"].as_bool().unwrap_or(false), window);
        }
        match event["kind"].as_str() {
            Some(kind @ ("a11y_settle" | "a11y_idle")) => {
                self.apply_a11y_timer(kind == "a11y_idle", event["attempt"].as_u64().unwrap_or(0) as u32);
                return false;
            }
            Some("a11y_flush") => { self.run_a11y_schedule(crate::runtime::web_a11y::schedule::ScheduleEvent::ConsumerDemand); return false; }
            Some("native_view_focus") => {
                use crate::native_view::focus::{KeyboardOwner, PlatformFocusEvent};
                use crate::native_view::web::plan::{WebFocusSignal, parse_focus_event};
                let Some(signal) = parse_focus_event(event) else {
                    return false;
                };
                let is_tab_out = matches!(
                    signal,
                    WebFocusSignal::Platform(PlatformFocusEvent::TabbedOut { .. })
                );
                let changed = match signal {
                    WebFocusSignal::Platform(ev) => self.app.apply_native_view_focus_events(vec![ev]),
                    WebFocusSignal::Blurred { view } => {
                        if matches!(
                            self.app.rt().native_view_focus_owner(),
                            KeyboardOwner::Hosted { view: cur, .. } if cur == view
                        ) {
                            self.app.rt_mut().web_canvas_blur()
                        } else {
                            false
                        }
                    }
                };
                if let Some(cmd) = self.app.rt_mut().take_native_view_focus_command() {
                    self.native_views.schedule_focus(cmd);
                }
                if !changed {
                    return false;
                }
                self.frame_touch.mark_full();
                self.commit_event_frame();
                self.commit_requests(window);
                if self.app.rt_mut().take_tab_exit().is_some() {
                    sync_tab_exit(&self.input.handle);
                }
                let activate = is_tab_out
                    && self.app.rt().native_view_focus_owner() == KeyboardOwner::Rune
                    && (!self.input.preserve_host_focus || web_math::focus_policy::has_rune_focus(self.app.rt()));
                self.sync_input(activate);
                self.sync_native_views();
                return true;
            }
            Some("file_dialog") => { let ok = file_dialog::handle_event(self.app.rt_mut(), event); if ok { self.frame_touch.mark_full(); } return ok; }
            Some("gesture_start") => {
                let point = event["x"].as_f64().zip(event["y"].as_f64())
                    .and_then(|(x, y)| self.app.map_window_point(x as f32, y as f32));
                let used = crate::input::host_events::web_gesture_start(self.app.rt(), point, self.input.document, self.input.fit_height);
                sync_gesture(&self.input.handle, used);
                return false;
            }
            Some("touch_hold_confirm") => {
                return self.apply_touch_hold_confirm(event["attempt"].as_u64().unwrap_or(0) as u32, window);
            }
            Some("touch_hold") => {
                let id = event["id"].as_u64().unwrap_or(0);
                {
                    let now = crate::time::now();
                    let _input = crate::input::time::scope(Some(now));
                    if !self.app.host_touch_hold(id) { return false; }
                    crate::input::time::record_last(now);
                    self.frame_reports.note_input_dispatch(now);
                    self.note_frame_cap_input(window, now);
                }
                self.input.touch_selection.note_touch_selection();
                self.frame_touch.mark_full();
                self.commit_dom_frame(window, false);
                return true;
            }
            Some("touch_handle_grab") => {
                let Some(handle) = event["handle"].as_str().and_then(web_math::touch_selection::parse_handle) else { return false };
                let x = event["x"].as_f64().unwrap_or(0.0) as f32;
                let y = event["y"].as_f64().unwrap_or(0.0) as f32;
                hide_menu(&self.input.handle);
                self.app.rt_mut().dismiss_front_text_menu();
                if !self.app.touch_handle_grab(handle, x, y) { return false; }
                self.input.touch_selection.on_handle_grab(handle);
                self.frame_touch.mark_full();
                self.sync_touch_handles(true);
                return true;
            }
            Some("touch_handle_drag") => {
                return self.apply_touch_handle_drag(
                    event["x"].as_f64().unwrap_or(0.0) as f32,
                    event["y"].as_f64().unwrap_or(0.0) as f32,
                    window,
                );
            }
            Some("touch_handle_release") => {
                let cancelled = event["cancelled"].as_bool().unwrap_or(false);
                self.app.touch_handle_release();
                let was_dragging = self.input.touch_selection.on_handle_release();
                if !cancelled && was_dragging {
                    let anchor = {
                        let rt = self.app.rt();
                        rt.touch_selection_snapshot()
                            .map(|snap| web_math::touch_selection::menu_anchor_view(&snap, rt.zoom()))
                    };
                    if let Some(anchor) = anchor {
                        let _ = self.app.open_selection_text_menu_at(anchor);
                    }
                }
                self.frame_touch.mark_full();
                self.commit_dom_frame(window, false);
                return true;
            }
            _ => {}
        }
        if event["kind"].as_str() != Some("wheel_page") { self.frame_touch.mark_full(); }
        let (mut activate, mut a11y_press, mut flush_a11y, mut escape_blur) = (false, false, false, false);
        let is_key = event["kind"].as_str() == Some("key");
        let is_nv_key = is_key && event["native_view"].as_bool() == Some(true);
        // What a person typed, scrolled, hovered, pasted or activated through the page's own
        // elements is live input too: stamp its arrival time (`Tx::input_time`) and `last_input`.
        let _input = event["kind"].as_str().is_some_and(crate::input::time::is_web_dom_input)
            .then(crate::input::time::arrived_now);
        if _input.is_some() {
            self.frame_reports.note_input_now();
            if let Some(at) = crate::input::time::current() {
                self.note_frame_cap_input(window, at);
            }
        }
        match event["kind"].as_str() {
            // Startup snapshot combining viewport, motion, primary pointer, contrast, focus and
            // visibility so cold boot runs at most one synchronous `app.frame(0.0)` pass.
            Some("init") => {
                let pointer_changed = self.apply_primary_pointer(event);
                let viewport_changed = self.apply_viewport(event, window);
                let init = self.app.apply_init(&self.shared, self.doc_scope.visible.as_mut(), event, viewport_changed, pointer_changed);
                let _ = self.frame_cap.set_focused(init.focus.focused);
                self.on_window_focus_changed(init.focus.focused, crate::time::Instant::now());
                self.finish_focus(init.focus, window);
                if init.clear_presented { self.last_presented = None; }
                match init.action {
                    InitAction::CommitHidden => { self.commit_hidden(window); return false; }
                    InitAction::CommitFrame => {}
                    InitAction::NoOp => return false,
                }
            }
            // Coalesce viewport and visualViewport resize/scroll updates onto the next rAF
            // instead of running a synchronous frame inside the DOM event (avoids 2x work
            // per vsync during iOS virtual keyboard animations).
            Some("viewport") => return self.apply_viewport(event, window),
            Some("dpr") => {
                let size = window.inner_size();
                let scale = event["scale"].as_f64().unwrap_or_else(|| window.scale_factor()).max(0.5) as f32;
                if let Some(side) = self.draw.gpu_mut() { side.damage.reset(); }
                self.resize_surface(window, size, scale);
                self.frame_cap.arm_urgent();
                self.resize_redraw.resized();
                return false;
            }
            Some("motion") => if !pe::apply_motion(self.app.rt_mut(), event) { return false; },
            Some("transparency") => if !pe::apply_transparency(self.app.rt_mut(), event) { return false; },
            Some("fullscreen") => if !pe::apply_fullscreen(self.app.rt_mut(), event) { return false; },
            Some("shortcuts_inhibit") => if !pe::apply_shortcuts_inhibit(self.app.rt_mut(), event) { return false; },
            Some("languages") => if !pe::apply_languages(self.app.rt_mut(), event) { return false; },
            Some("clock_change") => if !self.app.apply_clock_change(event) { return false; },
            Some("hour_cycle") => if !pe::apply_hour_cycle(self.app.rt_mut(), event) { return false; },
            Some("caret_blink") => {
                let mut changed = pe::apply_caret_blink(self.app.rt_mut(), event);
                let timing = self.app.rt().host.system_caret_blink;
                self.in_canvas.manager.for_each_rt_mut(|c| changed |= c.set_system_caret_blink(timing));
                if !changed { return false; }
            }
            // The primary pointer can or can't hover (a mouse or a touch screen), read by views
            // through `Cx::hover_none`.
            Some("primary_pointer") => if !self.apply_primary_pointer(event) { return false; },
            // The browser's `forced-colors` system colours and `prefers-contrast: more` preference.
            Some("contrast") => if !pe::apply_contrast(self.app.rt_mut(), event) { return false; },
            // The browser's default font size (root `font-size` / 16px), for `Cx::system_text_scale`.
            Some("text_scale") => {
                if !pe::apply_text_scale(self.app.rt_mut(), event) { return false; }
                self.input.wheel_line_px = None;
            }
            Some("focus") => {
                let focus = self.app.apply_focus(event);
                let cap_wake = self.frame_cap.set_focused(focus.focused);
                if focus.changed {
                    self.observability.report_focus(event["focused"].as_bool().unwrap_or(false));
                }
                self.finish_focus(focus, window);
                let covered = web_math::web_surface_covered(
                    self.is_doc_hidden(),
                    self.suspended,
                    self.raf_wake.is_occluded(),
                );
                if !focus.changed {
                    return !covered && cap_wake;
                }
                if !focus.focused && covered {
                    self.commit_dom_frame(window, false);
                    self.note_covered_dirty();
                    return false;
                }
            }
            Some("visibility") => match self.app.apply_visibility(&self.shared, self.doc_scope.visible.as_mut(), event) {
                VisibilityAction::NoOp => return false,
                VisibilityAction::Redraw => {
                    let focused = event["focused"].as_bool().unwrap_or_else(|| self.document_has_focus());
                    self.on_window_focus_changed(focused, crate::time::Instant::now());
                    return true;
                }
                VisibilityAction::Hide => { self.frame_reports.clear_input(); self.last_presented = None; self.commit_hidden(window); return false; }
                VisibilityAction::Show => {
                    self.last_presented = None;
                    self.frame_cap.reset_timing();
                    self.frame_cap.arm_urgent();
                    if self.resume_if_laid_out(window) {
                        self.frame_touch.mark_full();
                    }
                    self.sync_occluded_document_scroll(window);
                    self.ensure_webgpu_surface_configured();
                    let focused = event["focused"].as_bool().unwrap_or_else(|| self.document_has_focus());
                    self.on_window_focus_changed(focused, crate::time::Instant::now());
                    return true;
                }
            },
            Some("leave") => {
                if self.app.rt().touching() || self.app.rt().pointer_locked() { return false; }
                self.app.rt_mut().pointer_leave();
                self.cursor.apply(window, crate::el::Cursor::Default, false);
                return true;
            }
            Some("pointer_motion") => {
                return self.apply_pointer_motion(
                    event["dx"].as_f64().unwrap_or(0.0) as f32,
                    event["dy"].as_f64().unwrap_or(0.0) as f32,
                );
            }
            Some("pointer_lock") => {
                let locked = event["locked"].as_bool().unwrap_or(false);
                let changed = if locked { self.app.rt_mut().pointer_lock_granted() } else { self.app.rt_mut().pointer_lock_lost() };
                self.sync_pointer_lock();
                if !changed { return false; }
                flush_a11y = true;
            }
            Some(kind @ ("edit" | "selection" | "preedit")) => {
                self.app.web_edit(event, &mut self.input.mirror);
                // A typed edit is in the model and the page's field: the display's next frame
                // draws it, one frame for every key and press that came before it.
                if kind == "edit" && self.sync_live_edit() { return true; }
            }
            Some(kind @ ("field_copy" | "field_cut")) => {
                if let Some(text) = self.app.web_field_clipboard(event["key"].as_str().unwrap_or_default(), kind == "field_cut", &mut self.input.mirror) {
                    sync_field_copy(&self.input.handle, &text);
                }
            }
            Some("sync") => self.input.mirror.invalidate(), // Composition's final sync was deferred by the DOM.
            Some("field_blur") => {
                let escape = event["escape"].as_bool().unwrap_or(false);
                if !self.app.rt_mut().web_field_blur_with_escape(event["key"].as_str().unwrap_or_default(), escape) { return false; }
                escape_blur = escape;
            }
            Some("canvas_blur") => {
                let escape = event["escape"].as_bool().unwrap_or(false);
                if !self.app.rt_mut().web_canvas_blur_with_escape(escape) { return false; }
                escape_blur = escape;
            }
            Some("tab_enter") => {
                let backward = event["backward"].as_bool().unwrap_or(false);
                if !self.app.web_tab_enter(backward) { return false; }
                activate = true;
            }
            Some("file_drag_over" | "file_drag_leave" | "file_drop" | "text_drag_over" | "text_drop") => return self.handle_file_drop(event, window),
            Some("paste") => {
                let content = super::take_paste_content(event);
                let image = (event["image"].as_bool() == Some(true)).then_some(&self.input.handle);
                self.app.paste_event(&self.clipboard, content, image);
            }
            Some(kind @ ("secure" | "secure_replace" | "autofill")) => {
                // A `Copy` tag, so `kind`'s borrow of `event` ends before the text is taken.
                let op = match kind { "secure" => 0u8, "secure_replace" => 1, _ => 2 };
                let text = match event.get_mut("text") {
                    Some(rune_json::Value::String(s)) => Some(std::mem::take(s)),
                    _ => None,
                };
                if let Some(text) = text {
                    let key = event["key"].as_str().unwrap_or_default();
                    let secure = event["secure"].as_bool() == Some(true);
                    match op {
                        0 => self.app.rt_mut().web_secure(key, text),
                        1 => self.app.web_secure_replace(key, text),
                        _ => self.app.web_autofill(key, text, secure),
                    }
                }
            }
            Some("ime") => if !self.app.web_ime(event, &mut self.input.mirror) { return false; },
            Some("key") => {
                {
                    let rt = self.app.rt_mut();
                    rt.take_key_consumed();
                    rt.take_tab_exit();
                }
                activate = self.app.web_key(event);
                if is_nv_key && !activate { return false; }
            }
            Some("a11y_press" | "a11y_link" | "a11y_custom" | "a11y_value") => {
                let _ = self.app.rt_mut().web_a11y_action(event);
                a11y_press = matches!(event["kind"].as_str(), Some("a11y_press" | "a11y_custom" | "a11y_value"));
                flush_a11y = true;
            }
            // The page's menu (`showMenu`) was picked from or dismissed.
            Some("menu") => {
                if self.app.resolve_popup(event["id"].as_str()).is_err() { self.app.resolve_popup(None).ok(); }
            }
            // The browser's menu takes this right-click (bridge.js): its release opens none of Rune's.
            Some("secondary_browser") => { self.app.rt_mut().secondary_abandon(); return false; }
            // The page scrolled: draw the band in view, and hover what is now under the pointer.
            // The redraw that follows the event draws it; nothing commits.
            Some("scroll") => return self.apply_scroll(event["y"].as_f64().unwrap_or(0.0) as f32, window),
            // A page's horizontal viewport scrolled natively, by the browser's own compositor.
            Some("scroll_x") => {
                let path = event["path"].as_str().unwrap_or_default();
                let x = event["x"].as_f64().unwrap_or(0.0) as f32;
                return self.app.rt_mut().set_page_scroll_x(path, x);
            }
            // `WheelEvent.DOM_DELTA_PAGE` (deltaMode === 2), which winit's web backend drops.
            Some("wheel_page") => {
                let mods = crate::input::key_table::web_mods(
                    event["shift"].as_bool().unwrap_or(false),
                    event["ctrl"].as_bool().unwrap_or(false),
                    event["alt"].as_bool().unwrap_or(false),
                    event["meta"].as_bool().unwrap_or(false),
                );
                let dx_pages = event["dx"].as_f64().unwrap_or(0.0) as f32;
                let dy_pages = event["dy"].as_f64().unwrap_or(0.0) as f32;
                let shift = !self.input.is_mac && mods.shift && !mods.ctrl;
                let raw_pt = event["x"].as_f64().zip(event["y"].as_f64()).map(|(x, y)| (x as f32, y as f32));
                let Ok(point) = self.resolve_wheel_point(raw_pt) else {
                    if !self.input.fit_height { sync_wheel(&self.input.handle, false); }
                    return false;
                };
                let input = crate::input::host_events::wheel_page_input(self.app.rt(), dx_pages, dy_pages, mods, shift);
                let (redraw, wheel_used) = crate::input::host_events::web_wheel_at(self.app.rt_mut(), input, self.input.document, self.input.fit_height, None, point);
                if let Some(used) = wheel_used { sync_wheel(&self.input.handle, used); }
                if redraw { self.frame_touch.mark_wheel(); }
                return redraw;
            }
            // The pointer is over mirrored text or a link, which takes it from the canvas.
            Some("hover") => {
                return self.apply_hover(
                    event["x"].as_f64().unwrap_or(0.0) as f32,
                    event["y"].as_f64().unwrap_or(0.0) as f32,
                );
            }
            _ => {}
        }
        // Commit within the DOM event: clipboard, link and soft-keyboard APIs need activation.
        self.commit_event_frame();
        if is_key {
            let rt = self.app.rt_mut();
            let consumed = rt.take_key_consumed();
            sync_key(&self.input.handle, consumed);
            if rt.take_tab_exit().is_some() {
                sync_tab_exit(&self.input.handle);
            }
            if is_nv_key && !consumed { return false; }
        } else if escape_blur && web_math::focus_policy::has_rune_focus(self.app.rt()) {
            sync_key(&self.input.handle, true);
            activate = true;
        }
        self.commit_requests(window);
        let activate = web_math::focus_policy::should_activate_dom_event(activate, a11y_press, self.app.rt(), self.input.preserve_host_focus);
        self.sync_input(activate);
        self.sync_native_views();
        if flush_a11y {
            self.run_a11y_schedule(crate::runtime::web_a11y::schedule::ScheduleEvent::ConsumerDemand);
        }
        true
    }
}
