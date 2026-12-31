use crate::platform::web::app::WebAppExt as _;
#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use super::*;
use wasm_bindgen::{JsCast, JsValue, prelude::*};
use rune_window::keyboard::ModifiersState;

mod a11y_split;
mod dom;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod warmup;
mod window;

#[wasm_bindgen(module = "/src/platform/web/bridge.js")]
extern "C" {
    #[wasm_bindgen(js_name = isMac)]
    fn is_mac() -> bool;
    #[wasm_bindgen(js_name = wheelLineHeight)]
    fn wheel_line_height() -> f32;
    fn mount(canvas: &web_sys::HtmlCanvasElement, callback: &js_sys::Function, embedded: bool, fit_height: bool, document: bool, test_id_attr: &str, automation: bool, click_through_empty: bool, preserve_host_focus: bool, fast_callback: &js_sys::Function) -> JsValue;
    #[wasm_bindgen(js_name = ownsFocusTarget)]
    fn owns_focus_target(handle: &JsValue, target: &web_sys::EventTarget) -> bool;
    #[wasm_bindgen(js_name = syncClickThrough)]
    fn sync_click_through(handle: &JsValue, capture: bool, rects: &[f32]);
    #[wasm_bindgen(js_name = syncRuneFocus)]
    fn sync_rune_focus(handle: &JsValue, focused: bool);
    fn sync(handle: &JsValue, key: &str, text: &str, base: usize, anchor: u32, focus: u32, secure: bool, single_line: bool, input_mode: &str, autofill: &str, peer_key: &str, peer_secure: bool, peer_autofill: &str, peer_type: &str, test_id: &str, app_ime: bool, enter_key_hint: &str, autocapitalize: &str, autocorrect: &str, clamped: bool);
    #[wasm_bindgen(js_name = syncCopy)]
    pub(super) fn sync_copy(handle: &JsValue, text: &str);
    #[wasm_bindgen(js_name = syncFieldCopy)]
    pub(super) fn sync_field_copy(handle: &JsValue, text: &str);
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
    #[wasm_bindgen(js_name = syncInhibitShortcuts)]
    pub(super) fn sync_inhibit_shortcuts(handle: &JsValue, enabled: bool);
    #[wasm_bindgen(js_name = syncWheel)]
    pub(super) fn sync_wheel(handle: &JsValue, used: bool);
    #[wasm_bindgen(js_name = takeWheelMeta)]
    fn take_wheel_meta(handle: &JsValue, expected_dx: f64, expected_dy: f64, out: &mut [f64], expected_mode: u8) -> bool;
    #[wasm_bindgen(js_name = syncGesture)]
    fn sync_gesture(handle: &JsValue, used: bool);
    #[wasm_bindgen(js_name = syncKey)]
    pub(super) fn sync_key(handle: &JsValue, used: bool);
    #[wasm_bindgen(js_name = syncTabExit)]
    pub(super) fn sync_tab_exit(handle: &JsValue);
    #[wasm_bindgen(js_name = syncCaret)]
    pub(super) fn sync_caret(handle: &JsValue, x: f32, y: f32, w: f32, h: f32);
    #[wasm_bindgen(js_name = syncVisualViewport)]
    fn sync_visual_viewport(handle: &JsValue, top: f32, bottom: f32, layout_height: f32, app_handles_keyboard: bool, displaced: bool);
    #[wasm_bindgen(js_name = cancelIme)]
    pub(super) fn cancel_ime(handle: &JsValue);
    #[wasm_bindgen(js_name = syncFamilies)]
    fn sync_families(handle: &JsValue, sans: &str, mono: &str);
    #[wasm_bindgen(js_name = showMenu)]
    fn show_menu(handle: &JsValue, json: &str, x: f32, y: f32, min_width: f32, dark: bool);
    #[wasm_bindgen(js_name = hideMenu)]
    pub(super) fn hide_menu(handle: &JsValue);
    #[wasm_bindgen(js_name = performanceNow)]
    pub(super) fn performance_now() -> f64;
    #[wasm_bindgen(js_name = scheduleTouchHoldConfirm)]
    fn schedule_touch_hold_confirm(handle: &JsValue, attempt: u32);
    #[wasm_bindgen(js_name = cancelTouchHoldConfirm)]
    pub(super) fn cancel_touch_hold_confirm(handle: &JsValue);
    #[wasm_bindgen(js_name = syncTouchHandles)]
    pub(super) fn sync_touch_handles(
        handle: &JsValue,
        visible: bool,
        sx: f32,
        sy0: f32,
        sy1: f32,
        s_vis: bool,
        ex: f32,
        ey0: f32,
        ey1: f32,
        e_vis: bool,
    );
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
    rt.set_interactive_keyboard_mode(crate::runtime::InteractiveKeyboardMode::FallbackOnDrag);
}

/// How the canvas sits in the page.
#[derive(Clone, Copy)]
pub(super) struct Mode<'a> {
    pub embedded: bool, pub fit_height: bool, pub document: bool,
    pub test_id_attr: &'a str, pub automation: bool, pub click_through_empty: bool, pub preserve_host_focus: bool,
}

/// Stable window owner identity for `sync_copy` cache keys (never a runtime memory address).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CopyOwner {
    Main,
    InCanvas(usize),
}

/// Cached O(1) stamp for `sync_copy` so steady frames skip `copy_text()` scans and allocations.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum CopyStamp {
    #[default]
    Unchecked,
    Empty,
    Active { owner: CopyOwner, rev: crate::runtime::web_a11y::CopyRevision },
}

pub(super) struct Bridge {
    pub(super) handle: JsValue,
    window: Arc<Window>,
    _panic_cleanup: super::panic_hook::CleanupGuard,
    _callback: Closure<dyn FnMut(String) -> bool>,
    _fast_callback: Closure<dyn FnMut(u8, u32, f32, f32)>,
    dispose_viewport: js_sys::Function,
    pub(super) mods: ModifiersState, pub(super) is_mac: bool, pub(super) wheel_line_px: Option<f32>,
    pub(super) control_click: bool,
    pub(super) mirror: crate::runtime::web_runtime::Mirror,
    a11y: crate::runtime::web_a11y::A11yMirror,
    pub(super) copy_cache: String, pub(super) copy_stamp: CopyStamp, pub(super) fit_height: bool, pub(super) document: bool,
    /// The page height and control focus the page last heard.
    page: Option<(f32, bool)>,
    /// The horizontal offsets and RTL flags the mirror's containers were last set to.
    scroll_x: Vec<(String, f32, bool)>,
    /// The IME area the page's text field was last put at.
    pub(super) caret: Option<[f32; 4]>,
    /// Latest resolved visual viewport sample, last synced unzoomed bridge band + displacement flag, and keyboard tracker.
    visual_viewport: Option<web_math::viewport_keyboard::WebVisualViewport>, visual_viewport_sent: Option<([f32; 3], bool)>, app_handles_keyboard_sent: bool,
    embedded_viewport: bool, viewport_kb: web_math::viewport_keyboard::WebViewportKeyboard,
    pub(super) device_scale: f32, pub(super) pinch_scale: f32,
    /// `Tx::announce`'s calls the page's live regions have said.
    announced: u32,
    /// Explicit state machine scheduling deferred/off-rAF mirror flushes.
    a11y_seq: crate::machine::Seq,
    a11y_schedule: crate::runtime::web_a11y::schedule::ScheduleState,
    a11y_split: a11y_split::BridgeSplit,
    /// The slot families and resolved lists the mirror's text was last set in.
    families: (String, String),
    families_sent: (String, String),
    families_epoch: u64,
    /// Whether `bridge.js` currently forwards and prevents default on media keys.
    media_keys: bool, autoscroll: bool, pub(super) preserve_host_focus: bool, rune_focused: bool,
    pub(super) click_through: web_math::click_through::ClickThroughSync,
    pub(super) touch_selection: web_math::touch_selection::WebTouchSelectionState,
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    warmup_waiter: Option<web_math::input_warmup::WaiterId>,
}

/// Consumes the raw browser `WheelEvent` metadata and canvas-relative CSS-pixel pointer position
/// queued in `bridge.js` whose `deltaMode` and logical `(-deltaX, -deltaY)` match.
pub(super) fn take_web_wheel_meta(
    handle: &JsValue,
    expected_mode: u8,
    expected_dx: f64,
    expected_dy: f64,
) -> (Option<crate::input::host_events::WebWheelMeta>, Option<(f32, f32)>) {
    let mut buf = [f64::NAN; 7];
    if !take_wheel_meta(handle, expected_dx, expected_dy, &mut buf, expected_mode) {
        return (None, None);
    }
    let meta = (expected_mode == 0)
        .then(|| crate::input::host_events::decode_web_wheel_meta(&[buf[0], buf[1], buf[2], buf[3], buf[4]]))
        .flatten();
    let point = (buf[5].is_finite() && buf[6].is_finite()).then_some((buf[5] as f32, buf[6] as f32));
    (meta, point)
}

/// Reads the pasted image bytes from the page's clipboard bridge.
pub(super) fn pasted_image_promise(handle: &JsValue) -> js_sys::Promise {
    pasted_image(handle, crate::clipboard::MAX_IMAGE_BYTES as u32)
}

/// Extracts text, HTML, and web-file handles from a DOM bridge `paste` event.
pub(super) fn take_paste_content(event: &mut rune_json::Value) -> crate::ClipboardContent {
    let text = match event.get_mut("text") {
        Some(rune_json::Value::String(s)) => std::mem::take(s),
        _ => String::new(),
    };
    let mut content = crate::ClipboardContent::new(text);
    if let Some(rune_json::Value::String(html)) = event.get_mut("html") && !html.is_empty() {
        content = content.with_html(std::mem::take(html));
    }
    // Claim the page's file handles now, so dropping the paste releases them.
    content.with_web_files(crate::clipboard::web_file::from_event(&event["files"]))
}

impl Running {
    /// Commits a synchronous zero-dt frame inside a DOM or window event handler, holding
    /// [`Self::clock`] when motion starts from rest or recording newly started tracks when other
    /// motion is already running so the next `rAF` does not charge the prior gap to them.
    pub(super) fn commit_event_frame(&mut self) {
        let was_animating = self.app.rt().animating || self.app.compositor_animating();
        web_math::present::commit_web_event_frame(
            &mut self.clock,
            &mut *self.app,
            was_animating,
            |app| {
                app.frame(0.0);
                let now_animating = app.rt().animating || app.compositor_animating();
                (now_animating, app.rt())
            },
            crate::time::Instant::now,
        );
    }

    /// Routes a DOM `paste` event to the focused in-canvas window.
    ///
    /// In-canvas slots do not own a separate `clipboard::Client` reply queue yet, so text, HTML,
    /// and file payloads are delivered synchronously without spawning an async PNG decode that
    /// would drain into the primary runtime; image-only pastes are consumed without replacing text.
    pub(super) fn in_canvas_paste(&mut self, event: &mut rune_json::Value) -> bool {
        let content = take_paste_content(event);
        if event["image"].as_bool() == Some(true) && content.is_empty() {
            return false;
        }
        let clipboard = &self.clipboard;
        self.in_canvas
            .manager
            .with_focused_driver(|rt, app, _| {
                clipboard.paste_event_core(rt, content, None::<fn() -> js_sys::Promise>);
                let _ = rt.frame(app, 0.0);
            })
            .is_some()
    }
}

impl Bridge {
    pub(super) fn new(canvas: &web_sys::HtmlCanvasElement,
        running: std::rc::Weak<RefCell<Option<Running>>>, window: Arc<Window>,
        mode: Mode<'_>) -> Self {
        let Mode { embedded, fit_height, document, test_id_attr, automation, click_through_empty, preserve_host_focus } = mode;
        let device_scale = web_math::viewport_keyboard::sanitize_device_scale(window.scale_factor() as f32);
        let bridge_window = window.clone();
        let cleanup_window = window.clone();
        let split_running = running.clone();
        let fast_running = running.clone();
        let fast_window = window.clone();
        let fast_callback = Closure::new(move |tag: u8, arg0: u32, x: f32, y: f32| {
            if super::panic_hook::is_panicked() { return; }
            let Some(running) = fast_running.upgrade() else { return };
            // A DOM event fired synchronously by page JavaScript Rune called mid-frame is dropped
            // rather than re-entering.
            let _web_turn = rune_window::platform::web::enter_web_external_turn();
            let redraw = {
                let Ok(mut running) = running.try_borrow_mut() else { return };
                running.as_mut().is_some_and(|r| {
                    super::frame::run_with_island_recovery(r, &fast_window, crate::PanicPhase::Handler, |r| {
                        r.input_fast_event(tag, arg0, x, y, &fast_window)
                    }) == Some(true)
                })
            };
            if redraw {
                fast_window.request_redraw();
            }
        });
        let callback = Closure::<dyn FnMut(String) -> bool>::new(move |event: String| {
            if super::panic_hook::is_panicked() { return true; }
            let Some(running) = running.upgrade() else { return true };
            let event = rune_core::zeroize::Zeroizing::new(event);
            if let Some(vp) = dom::parse_fast_viewport(&event) {
                let _web_turn = rune_window::platform::web::enter_web_external_turn();
                let redraw = {
                    let Ok(mut running) = running.try_borrow_mut() else { return false };
                    running.as_mut().is_some_and(|r| {
                        super::frame::run_with_island_recovery(r, &window, crate::PanicPhase::Handler, |r| {
                            r.apply_fast_viewport(vp, &window)
                        }) == Some(true)
                    })
                };
                if redraw {
                    window.request_redraw();
                }
                return true;
            }
            if let Ok(mut event) = rune_json::parse_owned(&event) {
                // A DOM event fired synchronously by page JavaScript Rune called mid-frame (for
                // example `activate()` -> `field.focus()` into an iframe firing `window` `focus`,
                // or a same-tab router tearing the route down) is not re-entered; returning
                // `false` lets callers like `platform.js` retry state-sync events in a microtask.
                let _web_turn = rune_window::platform::web::enter_web_external_turn();
                let redraw = {
                    let Ok(mut running) = running.try_borrow_mut() else { return false };
                    running.as_mut().is_some_and(|r| {
                        let redraw = super::frame::run_with_island_recovery(r, &window, crate::PanicPhase::Handler, |r| {
                            r.input_event(&mut event, &window)
                        }) == Some(true);
                        if !r.app.rt().host.pending_shared_windows.is_empty()
                            || r.app.rt().host.pending_focus_window.is_some()
                        {
                            r.proxy.send_event(super::Wake::Islands).ok();
                        }
                        redraw
                    })
                };
                if redraw {
                    window.request_redraw();
                }
            }
            true
        });
        // A page's canvas is sized by its style and reports no safe area: the page lays out
        // around the notch itself.
        let dispose_viewport = platform::viewport(canvas, callback.as_ref().unchecked_ref(), embedded || document);
        let click_through_empty = web_math::click_through::resolve_click_through_empty(click_through_empty, document);
        let preserve_host_focus = web_math::focus_policy::resolve_preserve_host_focus(preserve_host_focus, document);
        let handle = mount(canvas, callback.as_ref().unchecked_ref(), embedded, fit_height, document, test_id_attr, automation, click_through_empty, preserve_host_focus, fast_callback.as_ref().unchecked_ref());
        let a11y_split = a11y_split::BridgeSplit::new(&handle, split_running, &bridge_window, document);
        let focus_handle = handle.clone();
        bridge_window.set_owned_focus_target(Some(Box::new(move |target| {
            owns_focus_target(&focus_handle, target)
        })));
        let cleanup_viewport = dispose_viewport.clone();
        let cleanup_handle = handle.clone();
        let _panic_cleanup = super::panic_hook::register_cleanup(move || {
            cleanup_window.set_owned_focus_target(None);
            cleanup_viewport.call0(&JsValue::NULL).ok();
            destroy(&cleanup_handle);
        });
        Self { handle, window: bridge_window, _panic_cleanup, _callback: callback, _fast_callback: fast_callback, dispose_viewport, mods: ModifiersState::empty(), is_mac: is_mac(), wheel_line_px: None, control_click: false,
            mirror: Default::default(), a11y: Default::default(), copy_cache: String::new(), copy_stamp: CopyStamp::Unchecked, fit_height, document, page: None, scroll_x: Vec::new(), caret: None,
            visual_viewport: None, visual_viewport_sent: None, app_handles_keyboard_sent: false, embedded_viewport: embedded || document, viewport_kb: Default::default(),
            device_scale,
            pinch_scale: web_math::viewport_keyboard::sanitize_pinch_scale(platform::visual_viewport_scale()),
            announced: 0,
            a11y_seq: Default::default(), a11y_schedule: Default::default(), a11y_split, families: Default::default(), families_sent: Default::default(), families_epoch: u64::MAX, media_keys: false, autoscroll: false,
            preserve_host_focus, rune_focused: false, click_through: web_math::click_through::ClickThroughSync::new(click_through_empty),
            touch_selection: Default::default(),
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            warmup_waiter: None }
    }

    /// Resolves CSS pixels per `DOM_DELTA_LINE` unit, caching the measured browser default line
    /// height lazily on the first `LineDelta` when no `App::wheel_line` override is set.
    pub(super) fn wheel_line_points(&mut self, explicit: Option<f32>, is_line: bool) -> f32 {
        web_math::resolve_web_wheel_line(explicit, is_line, &mut self.wheel_line_px, || wheel_line_height())
    }

    /// The first frame is on screen: a page swaps its static export for the live mirror, and
    /// schedules one-shot idle warmup of the touch/press input path while any bridge stays live.
    pub(super) fn presented(&mut self, shared: &Arc<crate::app::SharedCore>) {
        presented_js(&self.handle);
        self.a11y_split.on_presented(&self.window);
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        if self.warmup_waiter.is_none() {
            self.warmup_waiter = warmup::register_presented(shared.clone());
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        let _ = shared;
    }

    /// Opens `show` as the page's own menu, its top-left at its window point (or above/below
    /// `anchor_rect` clear of touch selection handles for touch text menus).
    pub(super) fn show_menu(
        &self,
        show: &crate::popup_menu::Show,
        dark: bool,
        text_menu: bool,
        touch: bool,
        anchor_rect: Option<[f32; 4]>,
    ) {
        let mut spec = show.menu.to_json();
        if text_menu {
            spec["textMenu"] = true.into();
        }
        if touch {
            spec["touch"] = true.into();
        }
        if let Some([ax, ay, aw, ah]) = anchor_rect
            && ax.is_finite()
            && ay.is_finite()
            && aw.is_finite()
            && ah.is_finite()
        {
            spec["anchorX"] = ax.into();
            spec["anchorY"] = ay.into();
            spec["anchorW"] = aw.into();
            spec["anchorH"] = ah.into();
        }
        show_menu(&self.handle, &spec.to_string(), show.at.0, show.at.1, show.min_width, dark);
    }

    pub(super) fn sync_mirror(&self) {
        let m = &self.mirror;
        let (pk, ps, pa, pt) = m.peer.as_ref().map_or(("", false, "", ""), |p| (p.key.as_str(), p.secure, p.autofill, p.html_type));
        sync(&self.handle, &m.key, &m.text, m.base, m.anchor, m.focus, m.secure, m.single_line, m.input_mode.as_html(), m.autofill.map_or("", crate::Autofill::as_html), pk, ps, pa, pt, &m.test_id, m.app_ime, m.enter_key_hint.map_or("", crate::EnterKeyHint::as_html), m.autocapitalize.map_or("", crate::Autocapitalize::as_html), m.autocorrect.map_or("", |on| if on { "on" } else { "off" }), m.is_clamped());
    }
    pub(super) fn invalidate_copy_stamp(&mut self) {
        self.copy_stamp = CopyStamp::Unchecked;
    }
    pub(super) fn sync_rune_focus_state(&mut self, focused: bool) {
        if self.preserve_host_focus && self.rune_focused != focused { self.rune_focused = focused; sync_rune_focus(&self.handle, focused); }
    }
}
pub(super) fn shutdown_warmup() {
    a11y_split::shutdown();
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    warmup::shutdown();
}

impl Drop for Bridge {
    fn drop(&mut self) {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        if let Some(waiter) = self.warmup_waiter.take() {
            warmup::unregister(waiter);
        }
        self.window.set_owned_focus_target(None);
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
    pub(super) fn sync_touch_handles(&mut self, touch_select_active: bool) {
        let was_dragging = self.input.touch_selection.is_dragging();
        let next = if !self.input.touch_selection.needs_snapshot(touch_select_active) {
            self.input.touch_selection.sync_hidden()
        } else {
            let hide_during_hold_drag = self.app.rt().touch_in_select_drag();
            if hide_during_hold_drag {
                let kind = self.app.rt().touch_selection_kind_and_rev().map(|(k, _)| k);
                self.input.touch_selection.sync_kind_hidden(kind, touch_select_active)
            } else {
                let snapshot = self.app.rt().touch_selection_handles();
                self.input.touch_selection.sync(snapshot, touch_select_active, false)
            }
        };
        if was_dragging && !self.input.touch_selection.is_dragging() {
            self.app.touch_handle_release();
        }
        if let Some(pose) = next {
            sync_touch_handles(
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
    /// Synchronize the web focus proxy bounds and semantics (O(1) when `focus_at` is unchanged),
    /// safe to run on `PoseOnly` retained-scroll and `LoopOnly` frames that skip full `sync_input`.
    pub(super) fn sync_focus_a11y(&mut self) {
        if self.in_canvas.manager.focused_slot().is_some() {
            return;
        }
        if !self.input.document && let Some(focus) = self.app.rt().web_a11y_focus(&mut self.input.a11y) {
            focus_a11y(&self.input.handle, focus);
        }
    }
    pub(super) fn sync_input(&mut self, focus: bool) {
        self.sync_click_through_state();
        if self.sync_focused_in_canvas_input(focus) { return; }
        self.input.sync_rune_focus_state(web_math::focus_policy::has_rune_focus(self.app.rt()));
        self.sync_touch_hold();
        let dismiss_keyboard = self.app.rt_mut().take_keyboard_dismiss_request();
        let defer_touch_sync = self.app.rt().should_defer_web_mirror_sync(focus, dismiss_keyboard);
        let (reset, caret) = if defer_touch_sync {
            (false, crate::input::host_events::ime_area_window(self.app.rt()))
        } else {
            crate::input::host_events::ime_sync_state(self.app.rt_mut())
        };
        // The page's text field sits at the caret in window points, so an input method's
        // candidates open beside it at any zoom (placed before `sync_mirror` focuses it).
        if self.input.caret != caret {
            self.input.caret = caret;
            if let Some([x, y, w, h]) = self.input.caret { sync_caret(&self.input.handle, x, y, w, h); }
        }
        // While a finger is still down, wait for the touch release (`TouchPhase::Ended`, which
        // calls `sync_input(true)` inside the `touchend` gesture) instead of focusing the hidden
        // input prematurely from a mid-tap `requestAnimationFrame` outside any user gesture. Keep
        // any pending `ime_reset` latched until sync flushes so `cancel_ime` and `sync_mirror`
        // run together without stranding stale preedit text in the hidden DOM field.
        // An explicit scroll-drag keyboard dismissal (`KeyboardDismissMode`) bypasses deferral and
        // clears the mirror immediately so `bridge.js` blurs the active hidden input proxy.
        if dismiss_keyboard {
            cancel_ime(&self.input.handle);
            self.input.mirror = Default::default();
            self.input.sync_mirror();
        } else if !defer_touch_sync {
            let step = self.app.rt().web_context_step(&mut self.input.mirror, reset);
            if step.cancel_ime { cancel_ime(&self.input.handle); }
            if step.sync_mirror { self.input.sync_mirror(); }
        }
        let next_stamp = match self.app.rt().web_copy_stamp() {
            Some(rev) => CopyStamp::Active { owner: CopyOwner::Main, rev },
            None => CopyStamp::Empty,
        };
        if self.input.copy_stamp != next_stamp {
            self.input.copy_stamp = next_stamp;
            let next_copy = match next_stamp {
                CopyStamp::Unchecked | CopyStamp::Empty => String::new(),
                CopyStamp::Active { .. } => self.app.copy_text().unwrap_or_default(),
            };
            if self.input.copy_cache != next_copy {
                self.input.copy_cache = next_copy;
                sync_copy(&self.input.handle, &self.input.copy_cache);
            }
        }
        self.sync_touch_handles(false);
        let rt = self.app.rt();
        let media_keys = rt.media_keys();
        if std::mem::replace(&mut self.input.media_keys, media_keys) != media_keys {
            sync_media_keys(&self.input.handle, media_keys);
        }
        let autoscroll = rt.autoscroll_active();
        if self.input.autoscroll != autoscroll { self.input.autoscroll = autoscroll; sync_autoscroll(&self.input.handle, autoscroll); }
        let bridge_visual = self.input.visual_viewport.filter(|v| !v.zoomed).map(|v| (v.band, v.displaced));
        let app_handles_keyboard = rt.app_handles_keyboard();
        if bridge_visual != self.input.visual_viewport_sent
            || self.input.app_handles_keyboard_sent != app_handles_keyboard
        {
            self.input.visual_viewport_sent = bridge_visual;
            self.input.app_handles_keyboard_sent = app_handles_keyboard;
            let ([top, bottom, layout_h], displaced) = bridge_visual.unwrap_or(([0.0; 3], false));
            sync_visual_viewport(&self.input.handle, top, bottom, layout_h, app_handles_keyboard, displaced);
        }
        if !self.input.document {
            let (sans, mono) = rt.font_families();
            let font_epoch = rt.text.text_epoch();
            if self.input.families.0 != sans || self.input.families.1 != mono || self.input.families_epoch != font_epoch {
                fn prepend(list: &str, resolved: Option<String>) -> std::borrow::Cow<'_, str> {
                    let Some(name) = resolved else { return std::borrow::Cow::Borrowed(list); };
                    let name = name.trim();
                    let first = list.split(',').next().unwrap_or("").trim().trim_matches(['"', '\'']);
                    if name.is_empty() || first.eq_ignore_ascii_case(name) { std::borrow::Cow::Borrowed(list) }
                    else if list.trim().is_empty() { std::borrow::Cow::Owned(name.to_owned()) }
                    else { std::borrow::Cow::Owned(format!("{name}, {list}")) }
                }
                let eff_sans = prepend(sans, rt.text.resolved_family(crate::tok::Family::Sans));
                let eff_mono = prepend(mono, rt.text.resolved_family(crate::tok::Family::Mono));
                self.input.families = (sans.to_owned(), mono.to_owned());
                self.input.families_epoch = font_epoch;
                if self.input.families_sent.0 != eff_sans.as_ref() || self.input.families_sent.1 != eff_mono.as_ref() {
                    self.input.families_sent = (eff_sans.into_owned(), eff_mono.into_owned());
                    sync_families(&self.input.handle, &self.input.families_sent.0, &self.input.families_sent.1);
                }
            }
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
        self.sync_focus_a11y();
        // `Tx::announce`: the page's own live regions say it, as the native tree's announcer does.
        for (words, how) in self.app.rt_mut().host.announcement.drain_pending_for_cursor(&mut self.input.announced) {
            announce_a11y(&self.input.handle, &words, how == crate::LiveRegion::Assertive);
        }
        let rt = self.app.rt();
        if self.input.document {
            let page = (rt.page_height().ceil(), rt.has_focus());
            if self.input.page.replace(page) != Some(page) {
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
        if focus && !dismiss_keyboard && !matches!(self.app.rt().native_view_focus_owner(), crate::native_view::focus::KeyboardOwner::Hosted { .. }) {
            activate(&self.input.handle);
        }
        self.sync_pointer_lock();
    }

    fn run_a11y_schedule(&mut self, event: crate::runtime::web_a11y::schedule::ScheduleEvent) {
        use crate::runtime::web_a11y::schedule::{ScheduleEffect, ScheduleEvent, step};
        let demanded = matches!(event, ScheduleEvent::ConsumerDemand);
        let ms = |d: std::time::Duration| u32::try_from(d.as_millis()).unwrap_or(u32::MAX);
        for effect in step(&mut self.input.a11y_seq, &mut self.input.a11y_schedule, event) {
            match effect {
                ScheduleEffect::FlushNow => self.flush_a11y_mirror(demanded),
                ScheduleEffect::ScheduleSettle { attempt, delay } => {
                    schedule_a11y(&self.input.handle, attempt.0, ms(delay))
                }
                ScheduleEffect::ScheduleIdle { attempt, timeout } => {
                    schedule_a11y_idle(&self.input.handle, attempt.0, ms(timeout))
                }
                ScheduleEffect::CancelTimers => cancel_a11y(&self.input.handle),
            }
        }
    }

    fn flush_a11y_mirror(&mut self, demanded: bool) {
        match crate::runtime::web_a11y::hook::dispatch_patch(self.app.rt(), &mut self.input.a11y) {
            Some(Some(json)) => {
                sync_a11y(&self.input.handle, json);
                self.input.a11y_split.on_flushed(&self.input.handle, true);
            }
            Some(None) => {
                self.input.a11y_split.on_flushed(&self.input.handle, false);
            }
            None => {
                let presented = self.presented;
                let document = self.input.document;
                self.input.a11y_split.on_deferred_flush(&self.input.window, presented, demanded, document);
            }
        }
    }

    #[cfg(all(
        target_arch = "wasm32",
        target_os = "unknown",
        rune_wasm_split,
        feature = "web-a11y-split",
    ))]
    fn on_a11y_mirror_loaded(&mut self) {
        if self.input.a11y_split.flush_pending || self.input.a11y_split.static_held {
            self.flush_a11y_mirror(false);
        }
    }

    /// The page's field takes the focused field's context from the model now (web_edit_context);
    /// false when a whole frame has to run inside this event instead.
    fn sync_live_edit(&mut self) -> bool {
        let Some(changed) = self.app.web_edit_context(&mut self.input.mirror) else { return false };
        let (reset, _) = crate::input::host_events::ime_sync_state(self.app.rt_mut());
        let step = crate::runtime::web_runtime::WebSyncStep::finalize_live(
            changed,
            self.input.mirror.take_cancel_ime(),
            reset,
        );
        if step.cancel_ime { cancel_ime(&self.input.handle); }
        if step.sync_mirror { self.input.sync_mirror(); }
        true
    }

    pub(super) fn set_surface_viewport(&mut self, viewport: (f32, f32), scale: f32) {
        let prev_h = self.app.rt().window_viewport().1;
        self.app.rt_mut().set_viewport(viewport, scale); self.in_canvas.manager.set_canvas_size(viewport, scale);
        if self.input.viewport_kb.on_surface_resize(viewport.0, viewport.1) { self.app.rt_mut().clear_web_resized_viewport(); }
        if web_math::viewport_keyboard::should_follow_caret_on_surface_resize(
            prev_h,
            viewport.1,
            self.input.embedded_viewport,
            hover_none(),
            self.app.rt().web_has_text_proxy_focus(),
            self.input.viewport_kb.is_keyboard_resized(),
        ) {
            self.app.rt_mut().request_caret_follow();
        }
    }
}
