//! In-activity full-screen page stack for Android (`open_window`, `App::window`,
//! `WindowHandle`, Back navigation, `on_close_request`, and `on_close`).
//!
//! Compiles on `target_os = "android"` and on every host test target so multi-window stacking,
//! `WindowHandle` routing, Escape-first Back navigation, `on_close_request` deferral, and
//! `on_close` teardown are verified off-device against real `Runtime<S>` instances.

use std::sync::{Arc, Mutex};

#[cfg(target_os = "android")]
use crate::platform::embed::EmbedFrame;
use crate::runtime::Waker;
#[cfg(test)]
use crate::runtime::RuntimeCore;
use crate::window::WakeEvent;
#[cfg(target_os = "android")]
use super::editor::EditorSnapshot;
#[cfg(target_os = "android")]
use crate::Haptic;
#[cfg(test)]
use crate::KeyEvent;
#[cfg(test)]
use crate::TouchPhase;

use super::page::{AndroidPage, PageShellAction, StackEnv};
pub(crate) use super::page::PageEntry;
#[cfg(target_os = "android")]
use super::host::ViewBridge;
#[cfg(target_os = "android")]
use super::ime_window::{ImeEdit, ImeWindow, WindowSync};
#[cfg(target_os = "android")]
use super::input::{MappedKey, TextInputAction};
#[cfg(target_os = "android")]
use super::picker::{PickAnswer, PickStep};
#[cfg(target_os = "android")]
use super::presence::PresenceStep;
use super::share::{ShareRequest, ShareStep};
#[cfg(target_os = "android")]
use super::surface::{AndroidSurface, ChoreographerTarget};

#[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
pub(crate) mod inspect;
mod keyboard;
mod lifecycle;
#[cfg(target_os = "android")]
mod pay;
pub(crate) mod render_error;
mod saved_state;
mod shutdown;

#[cfg(target_os = "android")]
pub(crate) type DrawnTopFrame = (EmbedFrame, Vec<Haptic>, PickStep, PresenceStep, Option<ShareRequest>, (EditorSnapshot, WindowSync));

#[cfg(target_os = "android")]
pub(crate) enum DrawTopOutcome {
    Ready(DrawnTopFrame),
    None,
    Error { window_key: Option<String>, message: String },
}

/// Outcome of handling an Android system Back press on the top page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BackOutcome {
    /// Rune handled Back (consumed `Key::Escape`, deferred close, or popped a stacked page).
    Consumed,
    /// Root window did not consume `Key::Escape`; the activity should finish / go back.
    Unhandled,
}

/// Full-screen in-activity page stack for Android.
///
/// Slot `0` is always the root window (pinned at `visible_stack[0]`). Windows added through
/// `App::window` or opened dynamically with `rune::open_window` get stable slot indices; visible
/// pages stack full-screen above slot `0`, while hidden or `keep_running` pages stay retained in
/// `slots` until shown or closed.
pub(crate) struct PageStack {
    slots: Vec<Option<Box<dyn AndroidPage>>>,
    /// Bottom-to-top order of currently presented pages. Slot `0` (root) is always at index `0`.
    visible_stack: Vec<usize>,
    handle_events: Arc<Mutex<Vec<WakeEvent>>>,
    waker: Waker,
    env: StackEnv,
    #[cfg(any(target_os = "android", test))]
    refresh_hz: Option<f64>,
    host_visible: bool,
    host_focused: bool,
    pending_saved_states: std::collections::HashMap<String, Vec<u8>>,
    #[cfg(target_os = "android")]
    pending_pick_owner: Option<(u64, usize)>,
    #[cfg(target_os = "android")]
    pending_presence_owner: Option<(u64, usize)>,
    #[cfg(target_os = "android")]
    pending_payment_owner: Option<(u64, usize)>,
    active_share: Option<(u64, usize, crate::share::Reply)>,
    pub(crate) render_fallback: render_error::RenderFallbackState,
}

impl PageStack {
    pub(crate) fn new(waker: Waker) -> Self {
        Self {
            slots: Vec::new(),
            visible_stack: Vec::new(),
            handle_events: Arc::new(Mutex::new(Vec::new())),
            waker,
            env: StackEnv::default(),
            #[cfg(any(target_os = "android", test))]
            refresh_hz: None,
            host_visible: false,
            host_focused: false,
            pending_saved_states: std::collections::HashMap::new(),
            #[cfg(target_os = "android")]
            pending_pick_owner: None,
            #[cfg(target_os = "android")]
            pending_presence_owner: None,
            #[cfg(target_os = "android")]
            pending_payment_owner: None,
            active_share: None,
            render_fallback: render_error::RenderFallbackState::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn depth(&self) -> usize {
        self.visible_stack.len()
    }

    #[cfg(test)]
    pub(crate) fn top_key(&self) -> Option<&str> {
        let slot = *self.visible_stack.last()?;
        self.slots.get(slot)?.as_deref().map(AndroidPage::key)
    }

    #[cfg(test)]
    pub(crate) fn visible_keys(&self) -> Vec<&str> {
        self.visible_stack
            .iter()
            .filter_map(|&slot| self.slots.get(slot)?.as_deref().map(AndroidPage::key))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn has_live_key(&self, key: &str) -> bool {
        self.slots.iter().flatten().any(|p| p.key() == key)
    }

    fn sync_top_env(&mut self) {
        let env = self.env.clone();
        if let Some(top) = self.top_page_mut() {
            top.sync_env(env);
        }
    }

    pub(crate) fn set_viewport(&mut self, viewport: (f32, f32), scale: f32) {
        if self.env.viewport == viewport && self.env.scale.to_bits() == scale.to_bits() { return; }
        (self.env.viewport, self.env.scale) = (viewport, scale);
        self.sync_top_env();
    }

    pub(crate) fn set_safe_area(&mut self, insets: [f32; 4]) {
        self.env.safe_area = insets;
        self.sync_top_env();
    }

    pub(crate) fn set_keyboard_inset(&mut self, points: f32) {
        self.env.keyboard_inset = points;
        self.sync_top_env();
    }


    pub(crate) fn set_display_features(&mut self, features: Vec<crate::DisplayFeature>) {
        self.env.display_features = if features.is_empty() { None } else { Some(std::rc::Rc::from(features)) };
        self.sync_top_env();
    }

    pub(crate) fn set_dark(&mut self, dark: bool) {
        self.env.dark = dark;
        self.sync_top_env();
    }

    pub(crate) fn set_accent(&mut self, accent: crate::SystemAccent) {
        self.env.accent = accent;
        self.sync_top_env();
    }

    pub(crate) fn set_reduced_transparency(&mut self, reduced: bool) {
        self.env.reduced_transparency = reduced;
        self.sync_top_env();
    }

    pub(crate) fn set_reduced_motion(&mut self, reduced: bool) {
        self.env.reduced_motion = reduced;
        self.sync_top_env();
    }

    pub(crate) fn set_increased_contrast(&mut self, increased: bool) {
        self.env.increased_contrast = increased;
        self.sync_top_env();
    }

    pub(crate) fn set_screen_reader(&mut self, active: bool) {
        self.env.screen_reader = active;
        self.sync_top_env();
    }

    pub(crate) fn set_text_scale(&mut self, scale: f32) {
        self.env.text_scale = super::machine::sanitize_text_scale(scale);
        self.sync_top_env();
    }

    pub(crate) fn set_languages(&mut self, languages: Vec<String>) {
        self.env.languages = Some(std::rc::Rc::from(languages));
        self.sync_top_env();
    }

    #[cfg(target_os = "android")]
    pub(crate) fn set_network_status(&mut self, status: crate::NetworkStatus) {
        self.env.network_status = Some(status.sanitized());
        self.sync_top_env();
    }

    pub(crate) fn set_hour_cycle(&mut self, cycle: crate::HourCycle) {
        self.env.hour_cycle = Some(cycle);
        self.sync_top_env();
    }

    pub(crate) fn set_host_visible(&mut self, visible: bool) {
        if self.host_visible == visible {
            return;
        }
        self.host_visible = visible;
        if let Some(top) = self.top_page_mut() {
            top.set_host_visible(visible);
        }
    }

    pub(crate) fn set_host_focused(&mut self, focused: bool) {
        if self.host_focused == focused {
            return;
        }
        self.host_focused = focused;
        if let Some(top) = self.top_page_mut() {
            top.set_host_focused(focused);
        }
    }

    pub(crate) fn set_touch_controls(&mut self, touch: bool) {
        self.env.touch_controls = touch;
        self.sync_top_env();
    }

    pub(crate) fn set_touch_long_press(&mut self, secs: Option<f64>) {
        self.env.touch_long_press = secs;
        self.sync_top_env();
    }

    #[cfg(test)]
    pub(crate) fn touch(&mut self, id: u64, phase: TouchPhase, x: f32, y: f32, time_secs: f64) {
        self.touch_decoded(super::touch::DecodedAndroidTouch { id, phase, x, y, time_secs, time_ns: -1, telemetry: crate::el::PointerTelemetry::touch(id, None) });
    }
    pub(crate) fn touch_decoded(&mut self, touch: super::touch::DecodedAndroidTouch) {
        let (env, wake) = (self.env.clone(), self.waker.clone());
        if let Some(top) = self.top_page_mut() { top.touch(touch, env, &wake); }
    }
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn pointer_hover(&mut self, x: f32, y: f32, telemetry: crate::el::PointerTelemetry) {
        let (env, wake) = (self.env.clone(), self.waker.clone());
        if let Some(top) = self.top_page_mut() { top.pointer_hover(x, y, telemetry, env, &wake); }
    }
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn pointer_move(&mut self, x: f32, y: f32, telemetry: crate::el::PointerTelemetry) {
        let (env, wake) = (self.env.clone(), self.waker.clone());
        if let Some(top) = self.top_page_mut() { top.pointer_move(x, y, telemetry, env, &wake); }
    }
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn mouse_button(
        &mut self,
        x: f32,
        y: f32,
        button: crate::PointerButton,
        pressed: bool,
        telemetry: crate::el::PointerTelemetry,
    ) {
        let (env, wake) = (self.env.clone(), self.waker.clone());
        if let Some(top) = self.top_page_mut() {
            top.mouse_button(x, y, button, pressed, telemetry, env, &wake);
        }
    }
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn cancel_pointer(&mut self) {
        if let Some(top) = self.top_page_mut() { top.cancel_pointer(); }
    }
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn pointer_leave(&mut self) {
        if let Some(top) = self.top_page_mut() { top.pointer_leave(); }
    }
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn wheel(&mut self, wheel: super::touch::AndroidWheel) {
        let (env, wake) = (self.env.clone(), self.waker.clone());
        if let Some(top) = self.top_page_mut() { top.wheel(wheel, env, &wake); }
    }
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn top_cursor(&self) -> crate::el::Cursor {
        self.top_page().map_or(crate::el::Cursor::Default, AndroidPage::cursor)
    }
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn top_touch_gesture_active(&self) -> bool {
        self.top_page().is_some_and(AndroidPage::touch_gesture_active)
    }

    #[cfg(target_os = "android")]
    pub(crate) fn take_haptics(&mut self) -> Vec<Haptic> {
        self.top_page_mut().map(|p| p.take_haptics()).unwrap_or_default()
    }

    #[cfg(target_os = "android")]
    pub(crate) fn media_keys(&self) -> bool {
        self.top_page().is_some_and(AndroidPage::media_keys)
    }

    #[cfg(target_os = "android")]
    pub(crate) fn text_input(&mut self, action: TextInputAction) -> bool {
        let env = self.env.clone();
        let wake = self.waker.clone();
        self.top_page_mut().is_some_and(|p| p.text_input(action, env, &wake))
    }

    #[cfg(target_os = "android")]
    pub(crate) fn ime_edit(&mut self, edit: ImeEdit) -> bool {
        let env = self.env.clone();
        let wake = self.waker.clone();
        self.top_page_mut().is_some_and(|p| p.ime_edit(edit, env, &wake))
    }

    #[cfg(target_os = "android")]
    pub(crate) fn commit_content(
        &mut self,
        mime: &str,
        bytes: Vec<u8>,
        link_uri: Option<&str>,
    ) -> bool {
        let env = self.env.clone();
        let wake = self.waker.clone();
        let accepted = self
            .top_page_mut()
            .is_some_and(|p| p.commit_content(mime, bytes, link_uri, env, &wake));
        if accepted {
            self.pump();
        }
        accepted
    }

    #[cfg(target_os = "android")]
    pub(crate) fn ime_window(&self) -> Option<&ImeWindow> {
        self.top_page().map(AndroidPage::ime_window)
    }

    #[cfg(target_os = "android")]
    pub(crate) fn key_up(&mut self, mapped: MappedKey) -> bool {
        let env = self.env.clone();
        let wake = self.waker.clone();
        self.top_page_mut().is_some_and(|p| p.key_up(mapped, env, &wake))
    }

    #[cfg(any(target_os = "android", test))]
    pub(crate) fn finish_composition(&mut self) {
        if let Some(top) = self.top_page_mut() {
            top.finish_composition();
        }
    }

    #[cfg(target_os = "android")]
    pub(crate) fn clear_ime_window(&mut self) {
        for page in self.slots.iter_mut().flatten() {
            page.clear_ime_window();
        }
    }

    #[cfg(all(target_os = "android", feature = "accessibility"))]
    pub(crate) fn a11y_receive(&mut self, a11y: &mut crate::a11y::android::Adapter) -> bool {
        self.top_page_mut().is_some_and(|p| p.a11y_receive(a11y))
    }

    #[cfg(all(target_os = "android", feature = "accessibility"))]
    pub(crate) fn a11y_sync(
        &mut self,
        a11y: &mut crate::a11y::android::Adapter,
        now: crate::time::Instant,
    ) -> Option<crate::a11y::android::SyncOutcome> {
        self.top_page_mut()?.a11y_sync(a11y, now)
    }

    #[cfg(all(target_os = "android", feature = "accessibility"))]
    pub(crate) fn a11y_wake(
        &mut self,
        a11y: &mut crate::a11y::android::Adapter,
        attempt: crate::machine::Attempt,
        now: crate::time::Instant,
    ) -> Option<crate::a11y::android::SyncOutcome> {
        self.top_page_mut()?.a11y_wake(a11y, attempt, now)
    }

    #[cfg(target_os = "android")]
    pub(crate) fn top_srgb_blend(&self) -> bool {
        self.top_page().map_or(true, AndroidPage::srgb_blend)
    }

    #[cfg(any(target_os = "android", test))]
    pub(crate) fn top_transparent(&self) -> bool { self.top_page().is_some_and(AndroidPage::transparent) }
    #[cfg(target_os = "android")]
    pub(crate) fn top_present_mode(&self) -> Option<rune_gpu::PresentMode> { self.top_page().and_then(AndroidPage::present_mode) }

    #[cfg(any(target_os = "android", test))]
    pub(crate) fn set_refresh_hz(&mut self, hz: f32) {
        if hz.is_finite() && hz > 0.0 {
            self.refresh_hz = Some(f64::from(hz));
        }
    }

    /// Whether the top visible page has an active gated observation consumer requesting GPU timing.
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn top_wants_gpu_timing(&self) -> bool {
        self.top_page().is_some_and(AndroidPage::wants_gpu_timing)
    }

    /// Whether Rune currently wants Android 13+ / 14+ to intercept system Back / predictive back
    /// gestures instead of letting Android run its native predictive back-to-home animation.
    ///
    /// Returns `true` when there is a poppable stacked page (`visible_stack.len() > 1`) or when
    /// the top visible page has an active `on_back_gesture` handler, poppable overlay (active
    /// modal or live `El::on_escape` surface), or focused text input.
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn has_back_gesture_handler(&self) -> bool {
        self.visible_stack.len() > 1
            || self.top_page().is_some_and(AndroidPage::has_back_gesture_handler)
    }

    /// Whether any currently visible page in the activity requests capture exclusion
    /// (`App::exclude_from_capture`, `WindowSpec::exclude_from_capture`, or
    /// `WindowHandle::set_exclude_from_capture`).
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn exclude_from_capture(&self) -> bool {
        self.visible_stack.iter().any(|&slot| {
            self.slots
                .get(slot)
                .and_then(Option::as_deref)
                .is_some_and(AndroidPage::exclude_from_capture)
        })
    }

    #[cfg(any(target_os = "android", test))]
    pub(super) fn top_page(&self) -> Option<&dyn AndroidPage> {
        let slot = *self.visible_stack.last()?;
        self.slots.get(slot)?.as_deref()
    }

    fn top_page_mut(&mut self) -> Option<&mut Box<dyn AndroidPage>> {
        let slot = *self.visible_stack.last()?;
        self.slots.get_mut(slot)?.as_mut()
    }

    /// Handles Android system Back on the top page (API < 34 `onBackPressed` / API 33
    /// `OnBackInvokedCallback`) by routing [`BackGestureEvent::Committed`](crate::BackGestureEvent::Committed)
    /// first, then falling back to `Key::Escape`, stacked page pop, or [`BackOutcome::Unhandled`].
    pub(crate) fn handle_back(&mut self) -> BackOutcome {
        self.handle_back_gesture(crate::BackGestureEvent::Committed)
    }

    /// Handles an Android predictive back gesture event (`Started`, `Progressed`, `Cancelled`, or
    /// `Committed`) on the top page.
    ///
    /// Non-commit phases route to `El::on_back_gesture` / `App::on_back_gesture` and return
    /// [`BackOutcome::Consumed`] if a handler handled the update (requesting a redraw).
    /// On [`BackGestureEvent::Committed`](crate::BackGestureEvent::Committed):
    /// 1. Deliver `Committed` to `El::on_back_gesture` / `App::on_back_gesture`; stay if consumed.
    /// 2. Otherwise deliver `Key::Escape` to the top page and step its input.
    /// 3. Stay if `Key::Escape` was consumed (or if its handler closed the page).
    /// 4. Otherwise, on a stacked page (`depth > 1`), consult `on_close_request`: stay on
    ///    `CloseResponse::Defer`, or pop and run `on_close` on `CloseResponse::Close` / none.
    /// 5. On the root window (`depth == 1`), return [`BackOutcome::Unhandled`] so the activity
    ///    goes back.
    pub(crate) fn handle_back_gesture(&mut self, event: crate::BackGestureEvent) -> BackOutcome {
        let Some(event) = event.sanitized() else {
            return BackOutcome::Unhandled;
        };
        self.pump();
        let Some(&top_slot) = self.visible_stack.last() else {
            return BackOutcome::Unhandled;
        };
        let env = self.env.clone();
        let wake = self.waker.clone();
        let gesture_consumed = match self.slots.get_mut(top_slot).and_then(Option::as_mut) {
            Some(page) => page.dispatch_back_gesture(event, env.clone(), &wake),
            None => return BackOutcome::Unhandled,
        };
        let gesture_shell = self
            .slots
            .get_mut(top_slot)
            .and_then(Option::as_mut)
            .map_or(PageShellAction::None, |p| p.take_shell_action());

        if !event.is_commit() || gesture_consumed {
            match gesture_shell {
                PageShellAction::Close if top_slot != 0 => {
                    self.close_slot(top_slot);
                }
                PageShellAction::UserCloseRequest if top_slot != 0 => {
                    self.request_close_slot(top_slot);
                }
                _ => {}
            }
            self.pump();
            return if gesture_consumed {
                BackOutcome::Consumed
            } else {
                BackOutcome::Unhandled
            };
        }

        let escape_consumed = match self.slots.get_mut(top_slot).and_then(Option::as_mut) {
            Some(page) => page.dispatch_escape(env, &wake),
            None => return BackOutcome::Unhandled,
        };
        let shell_action = self
            .slots
            .get_mut(top_slot)
            .and_then(Option::as_mut)
            .map_or(PageShellAction::None, |p| p.take_shell_action());

        let outcome = match shell_action {
            PageShellAction::Close => {
                if top_slot != 0 {
                    self.close_slot(top_slot);
                    BackOutcome::Consumed
                } else if escape_consumed {
                    BackOutcome::Consumed
                } else {
                    BackOutcome::Unhandled
                }
            }
            PageShellAction::UserCloseRequest if top_slot != 0 => {
                self.request_close_slot(top_slot);
                BackOutcome::Consumed
            }
            _ if escape_consumed => BackOutcome::Consumed,
            _ if self.visible_stack.len() > 1 => {
                self.request_close_slot(top_slot);
                BackOutcome::Consumed
            }
            _ => BackOutcome::Unhandled,
        };

        self.pump();
        outcome
    }

    /// Draws the top visible page onto the shared `AndroidSurface`, then pumps any windows or
    /// close requests queued during the frame.
    #[cfg(target_os = "android")]
    pub(super) fn deliver_file_pick(&mut self, id: u64, answer: PickAnswer, bridge: &Arc<Mutex<Option<ViewBridge>>>) {
        let target = self
            .pending_pick_owner
            .filter(|&(req_id, _)| req_id == id)
            .map(|(_, slot)| slot)
            .or_else(|| self.visible_stack.last().copied());
        if self.pending_pick_owner.is_some_and(|(req_id, _)| req_id == id) {
            self.pending_pick_owner = None;
        }
        if let Some(slot) = target
            && let Some(Some(page)) = self.slots.get_mut(slot)
        {
            page.deliver_file_pick(id, answer, bridge);
        }
    }

    #[cfg(target_os = "android")]
    pub(super) fn deliver_user_presence(&mut self, id: u64, result: crate::UserPresenceResult) {
        let target = self
            .pending_presence_owner
            .filter(|&(req_id, _)| req_id == id)
            .map(|(_, slot)| slot)
            .or_else(|| self.visible_stack.last().copied());
        if self.pending_presence_owner.is_some_and(|(req_id, _)| req_id == id) {
            self.pending_presence_owner = None;
        }
        if let Some(slot) = target && let Some(Some(page)) = self.slots.get_mut(slot) {
            page.deliver_user_presence(id, result);
        }
    }

    fn accept_share_step(
        &mut self,
        slot: usize,
        step: ShareStep,
        needs_redraw: &mut bool,
    ) -> Option<ShareRequest> {
        match step {
            ShareStep::None => None,
            ShareStep::Refused => {
                *needs_redraw = true;
                None
            }
            ShareStep::Launch(plan, reply) => {
                if self.active_share.is_some() {
                    reply.send(Err(crate::ShareError::Busy));
                    *needs_redraw = true;
                    return None;
                }
                let id = super::share::next_share_id();
                self.active_share = Some((id, slot, reply));
                Some(ShareRequest { id, plan })
            }
        }
    }

    pub(super) fn take_active_share(&mut self, id: u64) -> Option<crate::share::Reply> {
        self.active_share.take_if(|(req_id, _, _)| *req_id == id).map(|(_, _, reply)| reply)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn deliver_share_result(&mut self, id: u64, result: crate::ShareResult) -> bool {
        let Some(reply) = self.take_active_share(id) else {
            return false;
        };
        reply.send(result);
        true
    }

    pub(super) fn cancel_active_share_for_slot(&mut self, slot: usize) {
        if let Some((_, _, reply)) = self.active_share.take_if(|(_, owner, _)| *owner == slot) {
            reply.send(Ok(None));
        }
    }

    pub(super) fn cancel_active_share(&mut self) {
        if let Some((_, _, reply)) = self.active_share.take() {
            reply.send(Ok(None));
        }
    }

    /// Drops per-page GPU renderers after `AndroidSurface` switches GPU devices.
    #[cfg(target_os = "android")]
    pub(crate) fn drop_renderers(&mut self) {
        for page in self.slots.iter_mut().flatten() { page.drop_renderer(); }
    }

    /// Delivers completed asynchronous GPU frame captures to their owning pages.
    #[cfg(target_os = "android")]
    pub(crate) fn receive_frame_captures(&mut self) -> bool {
        let mut received = false;
        for page in self.slots.iter_mut().flatten() {
            received |= page.receive_frame_captures();
        }
        received
    }

    #[cfg(target_os = "android")]
    pub(super) fn finish_draw_top(
        &mut self,
        top_slot: usize,
        mut frame: EmbedFrame,
        haptics: Vec<Haptic>,
        pick_step: PickStep,
        presence_step: PresenceStep,
        share_step: ShareStep,
    ) -> DrawTopOutcome {
        if let PickStep::Start(ref req) = pick_step {
            self.pending_pick_owner = Some((req.id, top_slot));
        }
        if let PresenceStep::Start(ref req) = presence_step {
            self.pending_presence_owner = Some((req.id, top_slot));
        }
        let mut share_req = self.accept_share_step(top_slot, share_step, &mut frame.animating);
        if self.pump() {
            frame.animating = true;
        }
        if let Some(ref req) = share_req
            && !self.active_share.as_ref().is_some_and(|(id, _, _)| *id == req.id)
        {
            share_req = None;
        }
        let editor = self
            .top_page_mut()
            .map_or((EditorSnapshot::default(), WindowSync::NONE), |p| p.sample_editor());
        DrawTopOutcome::Ready((frame, haptics, pick_step, presence_step, share_req, editor))
    }

    /// Draws the current top visible page onto the shared `AndroidSurface`, then pumps any
    /// windows or close requests queued during the frame. Callers must pump pending opens and
    /// sync `exclude_from_capture` before calling so a newly visible secure page is never drawn
    /// onto an unprotected surface.
    #[cfg(target_os = "android")]
    pub(crate) fn draw_top(
        &mut self,
        surface: &mut AndroidSurface,
        target: ChoreographerTarget,
    ) -> DrawTopOutcome {
        if self.render_fallback.is_failed() {
            return DrawTopOutcome::None;
        }
        let Some(&top_slot) = self.visible_stack.last() else {
            return DrawTopOutcome::None;
        };
        surface.note_active_page(top_slot);
        let env = self.env.clone();
        let wake = self.waker.clone();
        let refresh_hz = self.refresh_hz;
        let Some(page) = self.slots.get_mut(top_slot).and_then(Option::as_mut) else {
            return DrawTopOutcome::None;
        };
        let frame = match page.draw(surface, env, &wake, target, refresh_hz) {
            Ok(frame) => frame,
            Err(message) => {
                return DrawTopOutcome::Error {
                    window_key: Some(page.key().to_owned()),
                    message,
                };
            }
        };
        let (haptics, pick_step, presence_step, share_step) = (
            page.take_haptics(),
            page.take_file_pick(),
            page.take_user_presence(),
            page.take_share(&wake),
        );
        self.finish_draw_top(top_slot, frame, haptics, pick_step, presence_step, share_step)
    }

    #[cfg(target_os = "android")]
    pub(crate) fn selection_snapshot(&self) -> Option<crate::runtime::selection::touch_ui::TouchSelectionSnapshot> {
        self.top_page()?.selection_snapshot()
    }

    #[cfg(target_os = "android")]
    pub(crate) fn take_text_menu(&mut self, can_select_all: bool) -> Option<super::selection::ToolbarMenu> {
        self.top_page_mut()?.take_text_menu(can_select_all)
    }

    #[cfg(target_os = "android")]
    pub(crate) fn resolve_text_menu(&mut self, picked: Option<&str>) {
        if let Some(page) = self.top_page_mut() {
            page.resolve_text_menu(picked);
        }
    }

    #[cfg(target_os = "android")]
    pub(crate) fn open_selection_text_menu(&mut self) -> bool {
        self.top_page_mut().is_some_and(|p| p.open_selection_text_menu())
    }

    #[cfg(target_os = "android")]
    pub(crate) fn handle_grab(&mut self, handle: crate::runtime::selection::touch_ui::Handle, x: f32, y: f32) -> bool {
        self.top_page_mut().is_some_and(|p| p.handle_grab(handle, x, y))
    }

    #[cfg(target_os = "android")]
    pub(crate) fn handle_drag(&mut self, x: f32, y: f32) -> bool {
        self.top_page_mut().is_some_and(|p| p.handle_drag(x, y))
    }

    #[cfg(target_os = "android")]
    pub(crate) fn handle_release(&mut self) {
        if let Some(page) = self.top_page_mut() {
            page.handle_release();
        }
    }

    /// Delivers a same-kind network path transition to every initialized page.
    #[cfg(target_os = "android")]
    pub(crate) fn notify_network_path_change(&mut self) {
        for page in self.slots.iter_mut().flatten() {
            page.notify_network_path_change();
        }
        _ = self.pump();
    }

    /// Delivers a system wall-clock or time-zone change notification to every initialized page.
    #[cfg(target_os = "android")]
    pub(crate) fn notify_clock_change(&mut self, kind: crate::ClockChangeKind) {
        for page in self.slots.iter_mut().flatten() {
            page.notify_clock_change(kind);
        }
        _ = self.pump();
    }

    /// Releases runtime and GPU caches across every initialized page in the stack according to
    /// `action`, invokes `on_rest` / `on_memory_warning` hooks as appropriate, and returns
    /// whether the top visible page became stale (needs a redraw when foregrounded).
    #[cfg(target_os = "android")]
    pub(crate) fn trim_memory_on_surface(
        &mut self,
        surface: Option<&AndroidSurface>,
        action: super::memory::TrimMemoryAction,
    ) -> bool {
        self.trim_memory_inner(surface.map(AndroidSurface::gpu), action)
    }

    #[cfg(test)]
    pub(crate) fn trim_memory(&mut self, action: super::memory::TrimMemoryAction) -> bool {
        self.trim_memory_inner(
            #[cfg(target_os = "android")]
            None,
            action,
        )
    }

    fn trim_memory_inner(
        &mut self,
        #[cfg(target_os = "android")] gpu: Option<&crate::render::Gpu>,
        action: super::memory::TrimMemoryAction,
    ) -> bool {
        let top_slot = self.visible_stack.last().copied();
        let mut stale = false;
        for (slot, page_opt) in self.slots.iter_mut().enumerate() {
            if let Some(page) = page_opt.as_mut() {
                let page_stale = page.trim_memory(
                    #[cfg(target_os = "android")]
                    gpu,
                    action,
                );
                if Some(slot) == top_slot {
                    stale |= page_stale;
                }
            }
        }
        if self.pump() {
            stale = true;
        }
        stale
    }

    #[cfg(test)]
    pub(crate) fn step_top_frame(&mut self, dt: f64) -> bool {
        self.step_top_frame_at(dt, None)
    }

    #[cfg(test)]
    pub(crate) fn step_top_frame_at(&mut self, dt: f64, target: Option<crate::time::Instant>) -> bool {
        let _ = self.pump();
        let Some(&top_slot) = self.visible_stack.last() else {
            return false;
        };
        let env = self.env.clone();
        let wake = self.waker.clone();
        let refresh_hz = self.refresh_hz;
        let mut animating = self
            .slots
            .get_mut(top_slot)
            .and_then(Option::as_mut)
            .is_some_and(|p| p.step_headless_frame(dt, env, &wake, target, refresh_hz));
        if self.pump() {
            animating = true;
        }
        animating
    }

    #[cfg(test)]
    pub(crate) fn tap_top(&mut self, element_key: &str) -> bool {
        let _ = self.pump();
        let Some(&top_slot) = self.visible_stack.last() else {
            return false;
        };
        let env = self.env.clone();
        let wake = self.waker.clone();
        let tapped = self
            .slots
            .get_mut(top_slot)
            .and_then(Option::as_mut)
            .is_some_and(|p| p.tap_key(element_key, env, &wake));
        let _ = self.pump();
        tapped
    }

    #[cfg(test)]
    pub(crate) fn send_key_top(&mut self, ev: KeyEvent) {
        let _ = self.pump();
        let Some(&top_slot) = self.visible_stack.last() else {
            return;
        };
        let env = self.env.clone();
        let wake = self.waker.clone();
        if let Some(Some(page)) = self.slots.get_mut(top_slot) {
            page.send_key(ev, env, &wake);
        }
        let _ = self.pump();
    }

    #[cfg(test)]
    pub(crate) fn top_has_focus(&self) -> bool {
        self.visible_stack
            .last()
            .and_then(|&slot| self.slots.get(slot))
            .and_then(Option::as_deref)
            .is_some_and(AndroidPage::has_focus)
    }

    #[cfg(test)]
    pub(crate) fn top_runtime_core(&self) -> Option<&RuntimeCore> {
        let slot = *self.visible_stack.last()?;
        self.slots.get(slot)?.as_deref()?.runtime_core()
    }

    #[cfg(test)]
    pub(crate) fn take_top_share_request(&mut self) -> Option<ShareRequest> {
        let &top_slot = self.visible_stack.last()?;
        let wake = self.waker.clone();
        let step = self.slots.get_mut(top_slot)?.as_mut()?.take_share(&wake);
        let mut redraw = false;
        self.accept_share_step(top_slot, step, &mut redraw)
    }

    #[cfg(test)]
    pub(crate) fn in_flight_share_count(&self) -> usize {
        usize::from(self.active_share.is_some())
    }
}
