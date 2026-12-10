use super::*;
use wasm_bindgen::{JsCast, JsValue, prelude::*};
use winit::event::{ElementState, TouchPhase, WindowEvent};
use winit::keyboard::ModifiersState;

#[wasm_bindgen(module = "/src/platform/web/bridge.js")]
extern "C" {
    #[wasm_bindgen(js_name = isMac)]
    fn is_mac() -> bool;
    fn mount(canvas: &web_sys::HtmlCanvasElement, callback: &js_sys::Function, embedded: bool, fit_height: bool, document: bool, test_id_attr: &str, automation: bool, click_through_empty: bool, preserve_host_focus: bool) -> JsValue;
    #[wasm_bindgen(js_name = syncClickThrough)]
    fn sync_click_through(handle: &JsValue, capture: bool, rects: &[f32]);
    #[wasm_bindgen(js_name = syncRuneFocus)]
    fn sync_rune_focus(handle: &JsValue, focused: bool);
    fn sync(handle: &JsValue, key: &str, text: &str, base: usize, anchor: u32, focus: u32, secure: bool, single_line: bool, input_mode: &str, autofill: &str, peer_key: &str, peer_secure: bool, peer_autofill: &str, peer_type: &str, test_id: &str, app_ime: bool);
    #[wasm_bindgen(js_name = syncCopy)]
    pub(super) fn sync_copy(handle: &JsValue, text: &str);
    #[wasm_bindgen(js_name = syncA11y)]
    fn sync_a11y(handle: &JsValue, json: &str);
    #[wasm_bindgen(js_name = syncScrollX)]
    fn sync_scroll_x(handle: &JsValue, path: &str, x: f32, rtl: bool);
    pub(super) fn activate(handle: &JsValue);
    #[wasm_bindgen(js_name = syncPage)]
    fn sync_page(handle: &JsValue, height: f32, focused: bool);
    #[wasm_bindgen(js_name = presented)]
    fn presented_js(handle: &JsValue);
    fn destroy(handle: &JsValue);
    #[wasm_bindgen(js_name = pastedImage)]
    fn pasted_image(handle: &JsValue, max: u32) -> js_sys::Promise;
    #[wasm_bindgen(js_name = announceA11y)]
    fn announce_a11y(handle: &JsValue, text: &str, assertive: bool);
    #[wasm_bindgen(js_name = focusA11y)]
    fn focus_a11y(handle: &JsValue, json: &str);
    #[wasm_bindgen(js_name = scheduleA11y)]
    fn schedule_a11y(handle: &JsValue, attempt: u32, delay_ms: u32);
    #[wasm_bindgen(js_name = scheduleA11yIdle)]
    fn schedule_a11y_idle(handle: &JsValue, attempt: u32, timeout_ms: u32);
    #[wasm_bindgen(js_name = cancelA11y)]
    pub(super) fn cancel_a11y(handle: &JsValue);
    #[wasm_bindgen(js_name = syncSecondary)]
    pub(super) fn sync_secondary(handle: &JsValue, claim: &str);
    #[wasm_bindgen(js_name = syncMediaKeys)]
    fn sync_media_keys(handle: &JsValue, enabled: bool);
    #[wasm_bindgen(js_name = syncKeepAwake)]
    pub(super) fn sync_keep_awake(handle: &JsValue, enabled: bool);
    #[wasm_bindgen(js_name = syncWheel)]
    pub(super) fn sync_wheel(handle: &JsValue, used: bool);
    #[wasm_bindgen(js_name = syncGesture)]
    fn sync_gesture(handle: &JsValue, used: bool);
    #[wasm_bindgen(js_name = syncKey)]
    pub(super) fn sync_key(handle: &JsValue, used: bool);
    #[wasm_bindgen(js_name = syncCaret)]
    pub(super) fn sync_caret(handle: &JsValue, x: f32, y: f32, w: f32, h: f32);
    #[wasm_bindgen(js_name = syncVisualViewport)]
    fn sync_visual_viewport(handle: &JsValue, top: f32, bottom: f32, layout_height: f32);
    #[wasm_bindgen(js_name = cancelIme)]
    pub(super) fn cancel_ime(handle: &JsValue);
    #[wasm_bindgen(js_name = syncFamilies)]
    fn sync_families(handle: &JsValue, sans: &str, mono: &str);
    #[wasm_bindgen(js_name = showMenu)]
    fn show_menu(handle: &JsValue, json: &str, x: f32, y: f32, min_width: f32, dark: bool);
    #[wasm_bindgen(js_name = hideMenu)]
    pub(super) fn hide_menu(handle: &JsValue);
    #[wasm_bindgen(js_name = performanceNow)]
    fn performance_now() -> f64;
    #[wasm_bindgen(js_name = scheduleTouchHoldConfirm)]
    fn schedule_touch_hold_confirm(handle: &JsValue, attempt: u32);
    #[wasm_bindgen(js_name = cancelTouchHoldConfirm)]
    pub(super) fn cancel_touch_hold_confirm(handle: &JsValue);
    #[wasm_bindgen(js_name = supportsLiveTouchContextMenu)]
    fn supports_live_touch_context_menu() -> bool;
    #[wasm_bindgen(js_name = navigatorPlatformHint)]
    fn navigator_platform_hint() -> String;
    #[wasm_bindgen(js_name = syncAutoscroll)]
    fn sync_autoscroll(handle: &JsValue, active: bool);
    #[wasm_bindgen(js_name = requestPointerLock)]
    fn request_pointer_lock(handle: &JsValue);
    #[wasm_bindgen(js_name = exitPointerLock)]
    pub(super) fn exit_pointer_lock(handle: &JsValue);
}

pub(super) fn configure_runtime_policies(rt: &mut crate::runtime::RuntimeCore) {
    rt.set_touch_hold_policy(web_math::web_touch_hold_policy(supports_live_touch_context_menu()));
    rt.set_autoscroll_enabled(web_math::web_autoscroll_enabled_from_hint(&navigator_platform_hint()));
}

/// How the canvas sits in the page.
#[derive(Clone, Copy)]
pub(super) struct Mode<'a> {
    pub embedded: bool, pub fit_height: bool, pub document: bool,
    pub test_id_attr: &'a str, pub automation: bool, pub click_through_empty: bool, pub preserve_host_focus: bool,
}

pub(super) struct Bridge {
    pub(super) handle: JsValue,
    _callback: Closure<dyn FnMut(String)>,
    dispose_viewport: js_sys::Function,
    pub(super) mods: ModifiersState, pub(super) is_mac: bool,
    pub(super) control_click: bool,
    pub(super) mirror: crate::runtime::web_runtime::Mirror,
    a11y: crate::runtime::web_a11y::A11yMirror,
    pub(super) copy_cache: String, pub(super) fit_height: bool, pub(super) document: bool,
    /// The page height and control focus the page last heard.
    page: Option<(f32, bool)>,
    /// The horizontal offsets and RTL flags the mirror's containers were last set to.
    scroll_x: Vec<(String, f32, bool)>,
    /// The IME area the page's text field was last put at.
    pub(super) caret: Option<[f32; 4]>,
    /// Latest unzoomed visual viewport band `[top, bottom, layout_h]`, last synced value, and keyboard tracker.
    visual_viewport: Option<[f32; 3]>, visual_viewport_sent: Option<[f32; 3]>,
    embedded_viewport: bool, viewport_kb: web_math::viewport_keyboard::WebViewportKeyboard,
    /// `Tx::announce`'s calls the page's live regions have said.
    announced: u32,
    /// Explicit state machine scheduling deferred/off-rAF mirror flushes.
    a11y_seq: crate::machine::Seq,
    a11y_schedule: crate::runtime::web_a11y::schedule::ScheduleState,
    /// The slot families the mirror's text was last set in.
    families: (String, String),
    /// Whether `bridge.js` currently forwards and prevents default on media keys.
    media_keys: bool, autoscroll: bool, pub(super) preserve_host_focus: bool, rune_focused: bool,
    pub(super) click_through: web_math::click_through::ClickThroughSync,
}

/// Reads the pasted image bytes from the page's clipboard bridge.
pub(super) fn pasted_image_promise(handle: &JsValue) -> js_sys::Promise {
    pasted_image(handle, crate::clipboard::MAX_IMAGE_BYTES as u32)
}

impl Bridge {
    pub(super) fn new(canvas: &web_sys::HtmlCanvasElement,
        running: std::rc::Weak<RefCell<Option<Running>>>, window: Arc<Window>,
        mode: Mode<'_>) -> Self {
        let Mode { embedded, fit_height, document, test_id_attr, automation, click_through_empty, preserve_host_focus } = mode;
        let callback = Closure::new(move |event: String| {
            let Some(running) = running.upgrade() else { return };
            let event = zeroize::Zeroizing::new(event);
            if let Ok(mut event) = serde_json::from_str(&event) {
                // A DOM event fired synchronously by page JavaScript Rune called mid-frame (a
                // same-tab router tearing the route down) is dropped rather than re-entering.
                let Ok(mut running) = running.try_borrow_mut() else { return };
                if let Some(r) = &mut *running && r.input_event(&mut event, &window) { window.request_redraw(); }
            }
        });
        // A page's canvas is sized by its style and reports no safe area: the page lays out
        // around the notch itself.
        let dispose_viewport = platform::viewport(canvas, callback.as_ref().unchecked_ref(), embedded || document);
        let click_through_empty = web_math::click_through::resolve_click_through_empty(click_through_empty, document);
        let preserve_host_focus = web_math::focus_policy::resolve_preserve_host_focus(preserve_host_focus, document);
        let handle = mount(canvas, callback.as_ref().unchecked_ref(), embedded, fit_height, document, test_id_attr, automation, click_through_empty, preserve_host_focus);
        Self { handle, _callback: callback, dispose_viewport, mods: ModifiersState::empty(), is_mac: is_mac(), control_click: false,
            mirror: Default::default(), a11y: Default::default(), copy_cache: String::new(), fit_height, document, page: None, scroll_x: Vec::new(), caret: None,
            visual_viewport: None, visual_viewport_sent: None, embedded_viewport: embedded || document, viewport_kb: Default::default(), announced: 0,
            a11y_seq: Default::default(), a11y_schedule: Default::default(), families: Default::default(), media_keys: false, autoscroll: false,
            preserve_host_focus, rune_focused: false, click_through: web_math::click_through::ClickThroughSync::new(click_through_empty) }
    }

    /// The first frame is on screen: a page swaps its static export for the live mirror.
    pub(super) fn presented(&self) { presented_js(&self.handle); }

    /// Opens `show` as the page's own menu, its top-left at its window point.
    pub(super) fn show_menu(&self, show: &crate::popup_menu::Show, dark: bool) {
        show_menu(&self.handle, &show.menu.to_json().to_string(), show.at.0, show.at.1, show.min_width, dark);
    }

    pub(super) fn sync_mirror(&self) {
        let m = &self.mirror;
        let (pk, ps, pa, pt) = m.peer.as_ref().map_or(("", false, "", ""), |p| (p.key.as_str(), p.secure, p.autofill, p.html_type));
        sync(&self.handle, &m.key, &m.text, m.base, m.anchor, m.focus, m.secure, m.single_line, m.input_mode.as_html(), m.autofill.map_or("", crate::Autofill::as_html), pk, ps, pa, pt, &m.test_id, m.app_ime);
    }
    pub(super) fn sync_rune_focus_state(&mut self, focused: bool) {
        if self.preserve_host_focus && self.rune_focused != focused { self.rune_focused = focused; sync_rune_focus(&self.handle, focused); }
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        self.dispose_viewport.call0(&JsValue::NULL).ok();
        destroy(&self.handle);
    }
}

impl Running {
    fn sync_touch_hold(&mut self) {
        match self.app.rt_mut().take_touch_hold_command() {
            Some(crate::runtime::TouchHoldCommand::Confirm(a)) => schedule_touch_hold_confirm(&self.input.handle, a.0),
            Some(crate::runtime::TouchHoldCommand::Cancel) => cancel_touch_hold_confirm(&self.input.handle),
            None => {}
        }
    }
    fn sync_pointer_lock(&mut self) {
        match self.app.rt_mut().take_pointer_lock_effect() {
            Some(crate::runtime::LockEffect::Grab) => request_pointer_lock(&self.input.handle),
            Some(crate::runtime::LockEffect::Ungrab) => exit_pointer_lock(&self.input.handle),
            None => {}
        }
    }
    fn sync_click_through_state(&mut self) {
        if let Some((capture, rects)) = self.input.click_through.sync(self.app.rt(), &self.in_canvas.manager) {
            sync_click_through(&self.input.handle, capture, rects);
        }
    }
    pub(super) fn sync_input(&mut self, focus: bool) {
        self.sync_click_through_state();
        if self.sync_focused_in_canvas_input(focus) { return; }
        self.input.sync_rune_focus_state(web_math::focus_policy::has_rune_focus(self.app.rt()));
        self.sync_touch_hold();
        let (reset, caret) = crate::input::host_events::ime_sync_state(self.app.rt_mut());
        if reset {
            cancel_ime(&self.input.handle);
        }
        // The page's text field sits at the caret in window points, so an input method's
        // candidates open beside it at any zoom (placed before `sync_mirror` focuses it).
        if self.input.caret != caret {
            self.input.caret = caret;
            if let Some([x, y, w, h]) = self.input.caret { sync_caret(&self.input.handle, x, y, w, h); }
        }
        // While a finger is still down, wait for the touch release (`TouchPhase::Ended`, which
        // calls `sync_input(true)` inside the `touchend` gesture) instead of focusing the hidden
        // input prematurely from a mid-tap `requestAnimationFrame` outside any user gesture.
        let defer_touch_sync = !focus && self.app.rt().touching();
        if !defer_touch_sync && (self.app.rt().web_context(&mut self.input.mirror) || reset) {
            self.input.sync_mirror();
        }
        let next_copy = self.app.copy_text().unwrap_or_default();
        if self.input.copy_cache != next_copy {
            self.input.copy_cache = next_copy;
            sync_copy(&self.input.handle, &self.input.copy_cache);
        }
        let rt = self.app.rt();
        let media_keys = rt.media_keys();
        if self.input.media_keys != media_keys {
            self.input.media_keys = media_keys;
            sync_media_keys(&self.input.handle, media_keys);
        }
        let autoscroll = rt.autoscroll_active();
        if self.input.autoscroll != autoscroll { self.input.autoscroll = autoscroll; sync_autoscroll(&self.input.handle, autoscroll); }
        if self.input.visual_viewport != self.input.visual_viewport_sent {
            self.input.visual_viewport_sent = self.input.visual_viewport;
            let [top, bottom, layout_h] = self.input.visual_viewport.unwrap_or([0.0; 3]);
            sync_visual_viewport(&self.input.handle, top, bottom, layout_h);
        }
        let (sans, mono) = rt.font_families();
        if !self.input.document && (self.input.families.0 != sans || self.input.families.1 != mono) {
            self.input.families = (sans.to_owned(), mono.to_owned());
            sync_families(&self.input.handle, sans, mono);
        }
        // Defer mirror builds while scrolling and flush off rAF in app mode; document mode keeps
        // synchronous first-frame and commit updates with incremental patches.
        let event = rt.web_a11y_frame_event(
            &mut self.input.a11y,
            crate::time::Instant::now(),
            self.input.document,
        );
        self.run_a11y_schedule(event);
        // An app's focus, for a reader: the browser's focus stays on the canvas or its text field.
        if !self.input.document && let Some(focus) = self.app.rt().web_a11y_focus(&mut self.input.a11y) {
            focus_a11y(&self.input.handle, focus);
        }
        // `Tx::announce`: the page's own live regions say it, as the native tree's announcer does.
        for (words, how) in self.app.rt_mut().host.announcement.drain_pending_for_cursor(&mut self.input.announced) {
            announce_a11y(&self.input.handle, &words, how == crate::LiveRegion::Assertive);
        }
        let rt = self.app.rt();
        if self.input.document {
            let page = (rt.page_height().ceil(), rt.has_focus());
            if self.input.page != Some(page) {
                self.input.page = Some(page);
                sync_page(&self.input.handle, page.0, page.1);
            }
            // A horizontal viewport Rune scrolled (a wheel or a key on desktop) moves the mirror's
            // container to match; one the browser scrolled already says where it is.
            let handle = &self.input.handle;
            let next = rt.page_scroll_x();
            for (path, x, rtl) in &next {
                let known = self.input.scroll_x.iter().find(|(p, _, _)| p == path).map(|(_, x, rtl)| (*x, *rtl));
                if known.is_none_or(|(kx, krtl)| (kx - x).abs() > 0.5 || krtl != *rtl) {
                    sync_scroll_x(handle, path, *x, *rtl);
                }
            }
            self.input.scroll_x = next;
        }
        if focus { activate(&self.input.handle); }
        self.sync_pointer_lock();
    }

    fn run_a11y_schedule(&mut self, event: crate::runtime::web_a11y::schedule::ScheduleEvent) {
        use crate::runtime::web_a11y::schedule::{ScheduleEffect, step};
        for effect in step(&mut self.input.a11y_seq, &mut self.input.a11y_schedule, event) {
            match effect {
                ScheduleEffect::FlushNow => {
                    if let Some(json) = self.app.rt().web_a11y_patch(&mut self.input.a11y) {
                        sync_a11y(&self.input.handle, json);
                    }
                }
                ScheduleEffect::ScheduleSettle { attempt, delay } => {
                    schedule_a11y(&self.input.handle, attempt.0, delay.as_millis().min(u32::MAX as u128) as u32);
                }
                ScheduleEffect::ScheduleIdle { attempt, timeout } => {
                    schedule_a11y_idle(&self.input.handle, attempt.0, timeout.as_millis().min(u32::MAX as u128) as u32);
                }
                ScheduleEffect::CancelTimers => {
                    cancel_a11y(&self.input.handle);
                }
            }
        }
    }

    /// The page's field takes the focused field's context from the model now (web_edit_context);
    /// false when a whole frame has to run inside this event instead.
    fn sync_live_edit(&mut self) -> bool {
        let Some(changed) = self.app.web_edit_context(&mut self.input.mirror) else { return false };
        if changed { self.input.sync_mirror(); }
        true
    }

    pub(super) fn set_surface_viewport(&mut self, viewport: (f32, f32), scale: f32) {
        self.app.rt_mut().set_viewport(viewport, scale); self.in_canvas.manager.set_canvas_size(viewport, scale);
        if self.input.viewport_kb.on_surface_resize(viewport.0, viewport.1) { self.app.rt_mut().clear_web_resized_viewport(); }
    }

    fn apply_viewport(&mut self, event: &serde_json::Value, window: &Arc<Window>) -> bool {
        let insets = std::array::from_fn(|i| event["insets"][i].as_f64().unwrap_or(0.0).max(0.0) as f32);
        let h = event["h"].as_f64().unwrap_or(0.0).max(0.0) as f32;
        let visual = web_math::platform_events::parse_visual_viewport(&event["visual"]);
        let visual_moved = self.input.visual_viewport != visual;
        self.input.visual_viewport = visual;
        let (phys, scale) = (window.inner_size(), (window.scale_factor() as f32).max(1e-3));
        let text_focused = self.app.rt().web_has_text_proxy_focus();
        let applied = web_math::viewport_keyboard::apply_web_viewport(self.app.rt_mut(), &mut self.input.viewport_kb, web_math::viewport_keyboard::WebViewportSample {
            layout_w: phys.width as f32 / scale, layout_h: phys.height as f32 / scale, large_h: h,
            visual, embedded: self.input.embedded_viewport, hover_none: hover_none(), text_focused,
        });
        let (moved, insets_moved) = (LARGE_VIEWPORT.replace(h) != h, INSETS.replace(insets) != insets);
        if !insets_moved && !moved {
            if !visual_moved && !applied.needs_frame { return false; }
            if text_focused && visual_moved && applied.has_visual_band { self.app.rt_mut().request_caret_follow(); }
            if applied.needs_frame || text_focused { return true; }
            self.input.visual_viewport_sent = visual;
            let [top, bottom, layout_h] = visual.unwrap_or([0.0; 3]); sync_visual_viewport(&self.input.handle, top, bottom, layout_h);
            return false;
        }
        if moved { self.resize_surface(window, phys, scale); }
        self.app.rt_mut().invalidate();
        true
    }

    fn apply_primary_pointer(&mut self, event: &serde_json::Value) -> bool {
        let pointer = web_math::platform_events::parse_primary_pointer(event);
        if PRIMARY_POINTER.replace(pointer) == pointer { return false; }
        if pointer == PrimaryPointer::Hover && self.input.viewport_kb.reset_for_hover() { self.app.rt_mut().clear_web_resized_viewport(); }
        self.app.rt_mut().invalidate();
        true
    }

    fn finish_focus(&mut self, focus: web_math::platform_events::FocusChange, window: &Arc<Window>) {
        if !focus.focused {
            self.input.mods = ModifiersState::empty();
            self.app.rt_mut().set_key_modifier_state(crate::KeyModifierState::default());
            self.input.control_click = false;
            if focus.changed {
                self.cursor.apply(window, crate::el::Cursor::Default, false);
            }
        }
    }

    fn commit_dom_frame(&mut self, window: &Arc<Window>, activate: bool) {
        self.app.frame(0.0);
        self.commit_requests(window);
        self.sync_input(activate);
    }

    fn commit_hidden(&mut self, window: &Arc<Window>) {
        crate::input::host_events::hide_reset(self.app.rt_mut(), &mut self.input.mods, &mut self.input.control_click);
        hide_menu(&self.input.handle);
        self.app.resolve_popup(None).ok();
        self.cursor.apply(window, crate::el::Cursor::Default, false);
        // Commit cancellation, FocusLost, FinishIme and poll now: browsers pause rAF while hidden.
        self.commit_dom_frame(window, false);
        self.app.rt_mut().drop_images();
        self.app.rt_mut().rest();
    }

    /// Handles one DOM event. Returns whether a frame must be drawn: a page's scroll only draws
    /// when it moves the band (the browser's compositor scrolls the pixels Rune already drew).
    pub(super) fn input_event(&mut self, event: &mut serde_json::Value, window: &Arc<Window>) -> bool {
        if matches!(self.draw, Draw::TerminalFailed) { return false; }
        if let Some(redraw) = self.in_canvas_bridge_event(event, window) { return redraw; }
        use web_math::platform_events::{self as pe, InitAction, VisibilityAction};
        if event["kind"].as_str() == Some("mods") {
            let flag = |k: &str| event[k].as_bool().unwrap_or(false);
            let next = crate::input::host_events::modifiers_from_web_flags(
                flag("shift"), flag("ctrl"), flag("alt"), flag("meta"),
                flag("capsLock"), flag("numLock"), flag("scrollLock"), flag("altGraph"), flag("hyper"),
            );
            let redraw = self.app.sync_modifiers(&mut self.input.mods, next);
            if redraw { self.full_redraw = true; }
            return redraw;
        }
        if event["kind"].as_str() == Some("pointer_cancel") {
            let lost_capture = event["lost_capture"].as_bool().unwrap_or(false);
            if !crate::input::host_events::pointer_cancel(self.app.rt_mut(), &mut self.input.control_click, lost_capture) {
                return false;
            }
            self.full_redraw = true;
            self.cursor.apply(window, crate::el::Cursor::Default, false);
            self.commit_dom_frame(window, false);
            return true;
        }
        match event["kind"].as_str() {
            Some("a11y_settle") => {
                let attempt = crate::machine::Attempt(event["attempt"].as_u64().unwrap_or(0) as u32);
                let ev = self.app.rt().web_a11y_settle_event(attempt, crate::time::Instant::now());
                self.run_a11y_schedule(ev); return false;
            }
            Some("a11y_idle") => {
                let attempt = crate::machine::Attempt(event["attempt"].as_u64().unwrap_or(0) as u32);
                let event = self.app.rt().web_a11y_idle_event(attempt, crate::time::Instant::now());
                self.run_a11y_schedule(event);
                return false;
            }
            Some("a11y_flush") => { self.run_a11y_schedule(crate::runtime::web_a11y::schedule::ScheduleEvent::ConsumerDemand); return false; }
            Some("file_dialog") => { let ok = super::file_dialog::handle_event(self.app.rt_mut(), event); if ok { self.full_redraw = true; } return ok; }
            Some("gesture_start") => {
                let point = event["x"].as_f64().zip(event["y"].as_f64())
                    .and_then(|(x, y)| self.app.map_window_point(x as f32, y as f32));
                let used = crate::input::host_events::web_gesture_start(self.app.rt(), point, self.input.document, self.input.fit_height);
                sync_gesture(&self.input.handle, used);
                return false;
            }
            Some("touch_hold_confirm") => {
                let attempt = crate::machine::Attempt(event["attempt"].as_u64().unwrap_or(0) as u32);
                if !self.app.confirm_touch_hold(attempt) { return false; }
                self.full_redraw = true;
                self.commit_dom_frame(window, false);
                return true;
            }
            Some("touch_hold") => {
                let id = event["id"].as_u64().unwrap_or(0);
                {
                    let now = crate::time::now();
                    let _input = crate::input::time::scope(Some(now));
                    if !self.app.host_touch_hold(id) { return false; }
                    crate::input::time::record_last(now);
                    self.frame_reports.note_input_dispatch(now);
                }
                self.full_redraw = true;
                self.commit_dom_frame(window, false);
                return true;
            }
            _ => {}
        }
        self.full_redraw = true;
        let (mut activate, mut a11y_press, mut flush_a11y) = (false, false, false);
        let is_key = event["kind"].as_str() == Some("key");
        // What a person typed, scrolled, hovered, pasted or activated through the page's own
        // elements is live input too: stamp its arrival time (`Tx::input_time`) and `last_input`.
        let _input = event["kind"].as_str().is_some_and(crate::input::time::is_web_dom_input)
            .then(crate::input::time::arrived_now);
        if _input.is_some() { self.frame_reports.note_input_now(); }
        match event["kind"].as_str() {
            // Startup snapshot combining viewport, motion, primary pointer, contrast, focus and
            // visibility so cold boot runs at most one synchronous `app.frame(0.0)` pass.
            Some("init") => {
                let pointer_changed = self.apply_primary_pointer(event);
                let viewport_changed = self.apply_viewport(event, window);
                let init = self.app.apply_init(&self.shared, event, viewport_changed, pointer_changed);
                self.finish_focus(init.focus, window);
                if init.clear_presented { self.last_presented = None; }
                match init.action {
                    InitAction::CommitHidden => { self.commit_hidden(window); return false; }
                    InitAction::CommitFrame => {}
                    InitAction::NoOp => return false,
                }
            }
            Some("viewport") => if !self.apply_viewport(event, window) { return false; },
            Some("dpr") => {
                let size = window.inner_size();
                let scale = event["scale"].as_f64().unwrap_or_else(|| window.scale_factor()).max(0.5) as f32;
                self.resize_surface(window, size, scale);
            }
            Some("motion") => if !pe::apply_motion(self.app.rt_mut(), event) { return false; },
            Some("transparency") => if !pe::apply_transparency(self.app.rt_mut(), event) { return false; },
            Some("fullscreen") => if !pe::apply_fullscreen(self.app.rt_mut(), event) { return false; },
            Some("languages") => if !pe::apply_languages(self.app.rt_mut(), event) { return false; },
            // The primary pointer can or can't hover (a mouse or a touch screen), read by views
            // through `Cx::hover_none`.
            Some("primary_pointer") => if !self.apply_primary_pointer(event) { return false; },
            // The browser's `forced-colors` system colours and `prefers-contrast: more` preference.
            Some("contrast") => if !pe::apply_contrast(self.app.rt_mut(), event) { return false; },
            // The browser's default font size (root `font-size` / 16px), for `Cx::system_text_scale`.
            Some("text_scale") => if !pe::apply_text_scale(self.app.rt_mut(), event) { return false; },
            Some("focus") => {
                let focus = self.app.apply_focus(event);
                if focus.changed {
                    self.observability.report_focus(event["focused"].as_bool().unwrap_or(false));
                }
                self.finish_focus(focus, window);
                if !focus.changed { return false; }
            }
            Some("visibility") => match self.app.apply_visibility(&self.shared, event) {
                VisibilityAction::NoOp => return false,
                VisibilityAction::Redraw => return true,
                VisibilityAction::Hide => { self.frame_reports.clear_input(); self.last_presented = None; self.commit_hidden(window); return false; }
                VisibilityAction::Show => { self.last_presented = None; return true; }
            },
            Some("leave") => {
                if self.app.rt().touching() || self.app.rt().pointer_locked() { return false; }
                self.app.rt_mut().pointer_leave();
                self.cursor.apply(window, crate::el::Cursor::Default, false);
                return true;
            }
            Some("pointer_motion") => {
                let dx = event["dx"].as_f64().unwrap_or(0.0) as f32;
                let dy = event["dy"].as_f64().unwrap_or(0.0) as f32;
                if !self.app.rt().pointer_locked() || (dx == 0.0 && dy == 0.0) {
                    return false;
                }
                self.app.rt_mut().pointer_motion(dx, dy);
                return true;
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
            Some("sync") => self.input.mirror.invalidate(), // Composition's final sync was deferred by the DOM.
            Some("field_blur") => if !self.app.rt_mut().web_field_blur(event["key"].as_str().unwrap_or_default()) { return false; },
            Some("canvas_blur") => if !self.app.rt_mut().web_canvas_blur() { return false; },
            Some("file_drag_over" | "file_drag_leave" | "file_drop" | "text_drag_over" | "text_drop") => return self.handle_file_drop(event, window),
            Some("paste") => {
                let text = match event["text"].take() {
                    serde_json::Value::String(s) => s,
                    _ => String::new(),
                };
                let mut content = crate::ClipboardContent::new(text);
                if let serde_json::Value::String(html) = event["html"].take() && !html.is_empty() {
                    content = content.with_html(html);
                }
                // Claim the page's file handles now, so dropping the paste releases them.
                let content = content.with_web_files(crate::clipboard::web_file::from_event(&event["files"]));
                let image = (event["image"].as_bool() == Some(true)).then_some(&self.input.handle);
                self.app.paste_event(&self.clipboard, content, image);
            }
            Some("secure") => {
                if let serde_json::Value::String(text) = event["text"].take() {
                    self.app.rt_mut().web_secure(event["key"].as_str().unwrap_or_default(), text);
                }
            }
            Some("secure_replace") => {
                if let serde_json::Value::String(text) = event["text"].take() {
                    self.app.web_secure_replace(event["key"].as_str().unwrap_or_default(), text);
                }
            }
            Some("autofill") => {
                if let serde_json::Value::String(text) = event["text"].take() {
                    self.app.web_autofill(event["key"].as_str().unwrap_or_default(), text, event["secure"].as_bool() == Some(true));
                }
            }
            Some("ime") => if !self.app.web_ime(event) { return false; },
            Some("key") => { self.app.rt_mut().take_key_consumed(); activate = self.app.web_key(event); }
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
            Some("scroll") => {
                let (moved, hover) = {
                    let rt = self.app.rt_mut();
                    let before = rt.page_scroll_y();
                    let moved = rt.set_page_scroll(event["y"].as_f64().unwrap_or(0.0) as f32);
                    // The pointer keeps its place on screen while the band moves under it.
                    let turned = rt.page_scroll_y() - before;
                    let hover = (turned != 0.0).then(|| rt.pointer().filter(|_| !rt.touching()).map(|(x, y)| (x, y + turned))).flatten();
                    (moved, hover)
                };
                if let Some((x, y)) = hover {
                    self.app.pointer_move(x, y);
                }
                return moved;
            }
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
                let input = crate::input::host_events::wheel_page_input(self.app.rt(), dx_pages, dy_pages, mods, shift);
                let (redraw, wheel_used) = crate::input::host_events::web_wheel(self.app.rt_mut(), input, self.input.document, self.input.fit_height);
                if let Some(used) = wheel_used { sync_wheel(&self.input.handle, used); }
                return redraw;
            }
            // The pointer is over mirrored text or a link, which takes it from the canvas.
            Some("hover") => {
                if self.app.rt().touching() { return false; }
                let (wx, wy) = (event["x"].as_f64().unwrap_or(0.0) as f32, event["y"].as_f64().unwrap_or(0.0) as f32);
                let Some((x, y)) = self.app.map_window_point(wx, wy) else { return self.app.rt_mut().observe_pointer_leave(); };
                let offset = self.app.rt().page_window().0;
                // The mirror's pointer is in window points; the canvas draws the band.
                return self.app.observe_pointer(x, y + offset);
            }
            _ => {}
        }
        // Commit within the DOM event: clipboard, link and soft-keyboard APIs need activation.
        self.app.frame(0.0);
        if is_key { sync_key(&self.input.handle, self.app.rt_mut().take_key_consumed()); }
        self.commit_requests(window);
        let activate = web_math::focus_policy::should_activate_dom_event(activate, a11y_press, self.app.rt(), self.input.preserve_host_focus);
        self.sync_input(activate);
        if flush_a11y {
            self.run_a11y_schedule(crate::runtime::web_a11y::schedule::ScheduleEvent::ConsumerDemand);
        }
        true
    }

    pub(super) fn window_input(&mut self, event: &WindowEvent, window: &Arc<Window>) -> bool {
        if let Some(redraw) = self.in_canvas_window_input(event, window) { return redraw; }
        let scale = window.scale_factor() as f32;
        let mut activate = crate::input::host_events::WebActivate::Never;
        let (mut immediate, mut is_key_down) = (false, false);
        match event {
            WindowEvent::ModifiersChanged(mods) => {
                return self.app.sync_modifiers(&mut self.input.mods, mods.state());
            }
            WindowEvent::CursorMoved { position, .. } if !self.app.rt().touching() => {
                let changed = super::pointer_telemetry::observe_cursor(&mut *self.app, &self.input.handle, position.x, position.y);
                if !self.app.rt().pointer_locked() {
                    let on = self.app.rt().pointer().is_some() && !self.app.rt().pointer_left();
                    self.cursor.apply(window, if on { self.app.rt().cursor() } else { crate::el::Cursor::Default }, on);
                }
                return changed;
            }
            WindowEvent::CursorLeft { .. } if !self.app.rt().touching() => {
                self.app.rt_mut().pointer_leave();
                if !self.app.rt().pointer_locked() {
                    self.cursor.apply(window, crate::el::Cursor::Default, false);
                }
            }
            WindowEvent::MouseInput { button, state, .. } if !self.app.rt().touching() => {
                immediate = true;
                let mapped_button = crate::window::pointer_button(*button);
                if self.app.has_pointer_map() && self.app.rt().pointer_left() {
                    return *state == ElementState::Released && self.app.release_off_plane(mapped_button);
                }
                let Some((x, y)) = self.app.rt().pointer() else {
                    return *state == ElementState::Released && self.app.release_off_plane(mapped_button);
                };
                let mods = crate::window::map_mods(self.input.mods);
                let action = super::pointer_telemetry::mouse_button(
                    &mut *self.app,
                    &self.input.handle,
                    crate::input::host_events::MouseButtonInput {
                        x,
                        y,
                        button: crate::window::pointer_button(*button),
                        pressed: *state == ElementState::Pressed,
                        mods,
                        ctrl_click_is_secondary: self.input.is_mac,
                        // Queued after `web_focus_field` below so the text-field fast path still
                        // sees `Action::Focus` as its sole activation-sensitive action.
                        queue_mods_on_primary_down: false,
                    },
                    &mut self.input.control_click,
                );
                activate = crate::input::host_events::web_mouse_activate(action);
                match action {
                    crate::input::host_events::ButtonAction::PrimaryDown => {
                        if self.input.is_mac && mods.ctrl { sync_secondary(&self.input.handle, "primary"); }
                        // A press into a text field: the field takes focus now (a key may follow
                        // before the next frame, and a phone's keyboard opens only inside the
                        // press); the frame waits for the display's.
                        if self.app.web_focus_field() && self.sync_live_edit() {
                            self.app.rt_mut().physical_input(crate::PhysicalInput::Modifiers(mods));
                            super::input::activate(&self.input.handle);
                            return true;
                        }
                        self.app.rt_mut().physical_input(crate::PhysicalInput::Modifiers(mods));
                    }
                    crate::input::host_events::ButtonAction::PrimaryUp => {
                        // Only a release with a handler runs its frame inside the event. A field's
                        // own selection step (a move while held) runs as a press into it does.
                        immediate = self.app.rt().web_release_needs_frame() && !(self.app.web_focus_field() && self.sync_live_edit());
                    }
                    crate::input::host_events::ButtonAction::SecondaryDown => {
                        // The browser's own menu opens where Rune's doesn't (bridge.js).
                        sync_secondary(&self.input.handle, self.app.rt().secondary_claim());
                    }
                    crate::input::host_events::ButtonAction::SecondaryUp
                    | crate::input::host_events::ButtonAction::OtherDown(_)
                    | crate::input::host_events::ButtonAction::OtherUp(_) => {}
                }
            }
            WindowEvent::MouseWheel { delta, phase, .. } => {
                // Browsers give WheelEvent no gesture phase (always Moved), matching unphased
                // desktop mouse wheels so WheelLock uses its idle timeout.
                let points = self.app.rt().wheel_line().unwrap_or(crate::runtime::LINE_POINTS);
                let (phase, cancelled) = crate::input::host_events::gesture_step(*phase);
                let input = crate::input::host_events::web_mouse_wheel_input_with_cancel(
                    *delta, phase, cancelled, scale,
                    crate::window::map_mods(self.input.mods),
                    self.input.is_mac,
                    points,
                );
                let (redraw, wheel_used) = crate::input::host_events::web_wheel(self.app.rt_mut(), input, self.input.document, self.input.fit_height);
                if let Some(used) = wheel_used { sync_wheel(&self.input.handle, used); }
                if !redraw { return false; }
            }
            // A page's Tab is the browser's, through the mirror's links and buttons.
            WindowEvent::KeyboardInput { event, .. }
                if self.input.document && event.logical_key == winit::keyboard::Key::Named(winit::keyboard::NamedKey::Tab) => return false,
            WindowEvent::KeyboardInput { event, is_synthetic: false, .. } => {
                self.observability.report_key(
                    event.state == ElementState::Pressed,
                    event.repeat,
                    self.app.rt().has_focus(),
                    crate::input::time::current(),
                );
                // Browsers expose no synchronous layout key_without_modifiers, so `key_base`
                // derives `Tx::key_base` from `KeyboardEvent.key` when unmodified (or for shifted
                // letters) while physical US positions arrive in `physical_key`.
                is_key_down = event.state == ElementState::Pressed;
                if is_key_down { self.app.rt_mut().take_key_consumed(); }
                if !self.app.keyboard(event, self.input.mods) {
                    if is_key_down { sync_key(&self.input.handle, false); }
                    return false;
                }
                immediate = true;
                // Any key that puts Rune's focus in a field (Tab, or a shortcut such as the
                // prompt's) hands the page's own field the browser's focus, so a screen reader is
                // in a real text field with its text, not on the canvas's stand-in for it.
                activate = if is_key_down { crate::input::host_events::WebActivate::Always } else { crate::input::host_events::WebActivate::Never };
            }
            // On a canvas as tall as its content the browser takes vertical pans and cancels the
            // touch; taps and horizontal drags stay Rune's.
            WindowEvent::Touch(touch) => {
                let (ts_ms, telemetry) = super::pointer_telemetry::take_touch(&self.input.handle, touch.id as f64, self.app.rt().zoom());
                let event_time = super::web_math::web_touch_event_time(self.app.rt().now_clock(), ts_ms, performance_now());
                let ended_in_menu = matches!(touch.phase, TouchPhase::Ended) && self.app.rt().touch_in_menu();
                self.app.touch_at_with(touch, event_time, telemetry);
                self.sync_touch_hold();
                // A tap is a user activation: links, the clipboard and focus act before the handler
                // returns. Lifting the finger after a long press opened a menu leaves DOM focus in
                // the menu; in a page only a tap that left something focused needs activation.
                if matches!(touch.phase, TouchPhase::Ended) {
                    activate = crate::input::host_events::web_touch_end_activate(
                        self.app.rt(),
                        self.input.document,
                        ended_in_menu,
                    );
                    immediate = true;
                }
            }
            _ => return false,
        }
        // Moves and wheels are coalesced by rAF. Only activation-sensitive input must
        // commit before the DOM handler returns (clipboard, links and keyboard focus).
        if immediate {
            self.app.frame(0.0);
            if is_key_down { sync_key(&self.input.handle, self.app.rt_mut().take_key_consumed()); }
            self.commit_requests(window);
            let focus = web_math::focus_policy::should_activate_web_for_policy(activate, self.app.rt(), self.input.preserve_host_focus);
            self.sync_input(focus);
            let rt = self.app.rt();
            if !rt.pointer_locked() {
                self.cursor.apply(window, rt.cursor(), rt.pointer().is_some());
            }
        } else if matches!(event, WindowEvent::MouseInput { .. } | WindowEvent::Touch(_)) {
            self.sync_click_through_state();
        }
        true
    }
}
