//! [`PageStack`] slot lifecycle (register, show, focus, hide, `on_close_request`, close) and the
//! bounded pump that drains `open_window`, `WindowHandle` events, `AppHandle`/`Shared` requests,
//! and `Tx::close_window` / `Tx::request_user_close` shell requests.

use std::sync::Arc;

use crate::ColorScheme;
use crate::app::{Activation, CloseResponse, WindowRequest};
use crate::window::WakeEvent;
use crate::windows::AnyWindowSpec;

use super::{AndroidPage, PageEntry, PageShellAction, PageStack};

/// Maximum nested pump iterations per host turn (guards against re-entrant open/close loops).
const MAX_PUMP_ROUNDS: usize = 16;

impl PageStack {
    /// Takes a pending `Tx::open_auth` request from the top visible page, if any.
    #[cfg(target_os = "android")]
    pub(in crate::platform::android) fn take_auth_session(&mut self) -> Option<crate::auth_session::Shown> {
        let &top_slot = self.visible_stack.last()?;
        let wake = self.waker.clone();
        self.slots.get_mut(top_slot)?.as_mut()?.take_auth_session(&wake)
    }

    fn key_is_open(&self, key: &str) -> bool {
        self.slots.iter().flatten().any(|p| p.key() == key)
    }

    pub(super) fn register_spec(&mut self, spec: AnyWindowSpec, force_root: bool) -> Option<(usize, bool)> {
        if self.key_is_open(spec.key()) {
            rune_core::eprintln_lossy!("rune: a window keyed {:?} is already open", spec.key());
            return None;
        }
        let mut incoming = None;
        let erased = spec.into_android_page(&mut |sinks| {
            incoming = Some(crate::open_url::incoming::listen_mobile(sinks));
        });
        let PageEntry(mut page) = PageEntry::from_erased(erased, incoming.unwrap_or_default());
        let slot = self.slots.len();
        let start_visible = force_root || page.start_visible();
        let queue = Arc::clone(&self.handle_events);
        let wake = self.waker.clone();
        page.handle().bind_callback(
            Arc::new(move |ev| {
                queue.lock().unwrap_or_else(|e| e.into_inner()).push(ev);
                wake();
            }),
            slot,
        );
        page.connect_shared(self.waker.clone());
        if let Some(bytes) = self.pending_saved_states.remove(page.key()) {
            page.clear_staged_initial_saved_state();
            let _ = page.apply_saved_state(&bytes);
        }
        self.slots.push(Some(page));
        Some((slot, start_visible))
    }

    pub(super) fn add_spec(&mut self, spec: AnyWindowSpec, force_root: bool) -> bool {
        let Some((slot, start_visible)) = self.register_spec(spec, force_root) else {
            return false;
        };
        if start_visible {
            self.push_visible(slot);
            return true;
        }
        false
    }

    pub(super) fn push_visible(&mut self, slot: usize) {
        let prev_top = self.visible_stack.last().copied();
        if prev_top == Some(slot) {
            return;
        }
        if let Some(prev) = prev_top
            && let Some(Some(page)) = self.slots.get_mut(prev)
        {
            page.set_active(false, self.host_visible, self.host_focused, self.env.clone(), &self.waker);
            if page.take_pointer_lock_effect() == Some(crate::runtime::LockEffect::Ungrab) {
                self.pending_pointer_ungrab = true;
            }
        }
        if let Some(pos) = self.visible_stack.iter().position(|&s| s == slot) {
            self.visible_stack.remove(pos);
        }
        self.visible_stack.push(slot);
        let env = self.env.clone();
        let wake = self.waker.clone();
        if let Some(Some(page)) = self.slots.get_mut(slot) {
            page.set_active(true, self.host_visible, self.host_focused, env, &wake);
            page.announce_created();
        }
    }

    fn show_slot(&mut self, slot: usize) -> bool {
        if slot == 0 || self.slots.get(slot).and_then(Option::as_ref).is_none() {
            return false;
        }
        if self.visible_stack.last().copied() == Some(slot) {
            return false;
        }
        self.push_visible(slot);
        true
    }

    fn focus_slot(&mut self, slot: usize) -> bool {
        if slot == 0 || !self.visible_stack.contains(&slot) {
            return false;
        }
        if self.visible_stack.last().copied() == Some(slot) {
            return false;
        }
        self.push_visible(slot);
        true
    }

    fn hide_slot(&mut self, slot: usize) -> bool {
        if slot == 0 {
            return false;
        }
        let Some(pos) = self.visible_stack.iter().position(|&s| s == slot) else {
            return false;
        };
        let was_top = pos + 1 == self.visible_stack.len();
        self.visible_stack.remove(pos);
        let env = self.env.clone();
        let wake = self.waker.clone();
        if let Some(Some(page)) = self.slots.get_mut(slot) {
            page.set_active(false, self.host_visible, self.host_focused, env.clone(), &wake);
            if was_top && page.take_pointer_lock_effect() == Some(crate::runtime::LockEffect::Ungrab) {
                self.pending_pointer_ungrab = true;
            }
        }
        if was_top
            && let Some(&next) = self.visible_stack.last()
            && let Some(Some(page)) = self.slots.get_mut(next)
        {
            page.set_active(true, self.host_visible, self.host_focused, env, &wake);
        }
        true
    }

    pub(super) fn close_slot(&mut self, slot: usize) -> bool {
        if slot == 0 {
            return false;
        }
        let Some(page_opt) = self.slots.get_mut(slot) else {
            return false;
        };
        let Some(page) = page_opt.as_mut() else {
            return false;
        };
        let visible_pos = self.visible_stack.iter().position(|&s| s == slot);
        let keep = page.keep_running();
        // Closing an already-hidden keep_running page is a no-op (does not double-run on_close).
        if visible_pos.is_none() && keep {
            return false;
        }
        let env = self.env.clone();
        let wake = self.waker.clone();
        let was_top = visible_pos.is_some_and(|pos| pos + 1 == self.visible_stack.len());
        if let Some(pos) = visible_pos {
            self.visible_stack.remove(pos);
        }
        if visible_pos.is_some() {
            page.run_on_close(env.clone(), &wake);
        }
        page.cancel_file_dialogs();
        page.cancel_user_presence();
        page.cancel_payments();
        page.cancel_shares();
        page.cancel_auth_sessions();
        page.mark_closed();
        let owed_ungrab = was_top
            && page.take_pointer_lock_effect() == Some(crate::runtime::LockEffect::Ungrab);
        if owed_ungrab {
            self.pending_pointer_ungrab = true;
        }
        self.cancel_active_share_for_slot(slot);
        #[cfg(target_os = "android")]
        if self.pending_pick_owner.is_some_and(|(_, owner)| owner == slot) { self.pending_pick_owner = None; }
        #[cfg(target_os = "android")]
        if self.pending_presence_owner.is_some_and(|(_, owner)| owner == slot) { self.pending_presence_owner = None; }
        #[cfg(target_os = "android")]
        if self.pending_payment_owner.is_some_and(|(_, owner)| owner == slot) { self.pending_payment_owner = None; }
        if !keep {
            self.slots[slot] = None;
        }
        if was_top
            && let Some(&next) = self.visible_stack.last()
            && let Some(Some(next_page)) = self.slots.get_mut(next)
        {
            next_page.set_active(true, self.host_visible, self.host_focused, env, &wake);
        }
        true
    }

    pub(super) fn request_close_slot(&mut self, slot: usize) -> bool {
        if slot == 0 {
            return false;
        }
        let env = self.env.clone();
        let wake = self.waker.clone();
        let response = match self.slots.get_mut(slot).and_then(Option::as_mut) {
            Some(page) => page.run_on_close_request(env, &wake),
            None => return false,
        };
        match response {
            Some(CloseResponse::Defer) => {
                if let Some(Some(page)) = self.slots.get_mut(slot)
                    && page.take_shell_action() == PageShellAction::Close
                {
                    return self.close_slot(slot);
                }
                true
            }
            None | Some(CloseResponse::Close) => self.close_slot(slot),
        }
    }

    /// Effective [`ColorScheme`] of the topmost visible page (defaults to [`ColorScheme::System`]),
    /// resolving [`ColorScheme::System`] against the app-wide override.
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn top_color_scheme(&self) -> ColorScheme {
        self.top_page()
            .map_or(ColorScheme::System, AndroidPage::color_scheme)
            .effective_for_window(self.env.app_color_scheme)
    }

    /// Drains any pending `Tx::set_color_scheme` override from every live slot immediately.
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn sync_tx_color_scheme(&mut self) -> bool {
        let mut changed = false;
        for slot in 0..self.slots.len() {
            if let Some(scheme) = self.slots[slot].as_mut().and_then(|p| p.take_tx_color_scheme()) {
                changed |= self.set_slot_color_scheme(slot, scheme);
            }
        }
        changed
    }

    pub(super) fn set_slot_color_scheme(&mut self, slot: usize, scheme: ColorScheme) -> bool {
        let Some(Some(page)) = self.slots.get_mut(slot) else {
            return false;
        };
        page.set_color_scheme(scheme, self.env.app_color_scheme.is_dark(self.env.dark));
        self.visible_stack.last().copied() == Some(slot)
    }

    fn set_app_color_scheme(&mut self, scheme: ColorScheme) -> bool {
        if self.env.app_color_scheme == scheme {
            return false;
        }
        self.env.app_color_scheme = scheme;
        self.sync_top_env();
        true
    }

    fn set_slot_exclude_from_capture(&mut self, slot: usize, exclude: bool) -> bool {
        let Some(Some(page)) = self.slots.get_mut(slot) else {
            return false;
        };
        if page.exclude_from_capture() == exclude {
            return false;
        }
        page.set_exclude_from_capture(exclude);
        self.visible_stack.contains(&slot)
    }

    pub(super) fn drain_opened(&mut self) -> bool {
        let mut raw = crate::windows::take_opened();
        for page in self.slots.iter_mut().flatten() {
            if page.has_pending_shared_windows() {
                raw.extend(page.take_pending_shared_windows());
            }
        }
        let specs = crate::windows::flatten(raw);
        if specs.is_empty() {
            return false;
        }
        let mut changed = false;
        for spec in specs {
            if self.add_spec(spec, false) {
                changed = true;
            }
        }
        changed
    }

    fn drain_handle_events(&mut self) -> bool {
        let events = std::mem::take(
            &mut *self.handle_events.lock().unwrap_or_else(|e| e.into_inner()),
        );
        if events.is_empty() {
            return false;
        }
        let mut changed = false;
        for event in events {
            match event {
                WakeEvent::Window(slot, WindowRequest::Open(_) | WindowRequest::Show) => {
                    changed |= self.show_slot(slot);
                }
                WakeEvent::Window(slot, WindowRequest::Hide) => {
                    changed |= self.hide_slot(slot);
                }
                WakeEvent::Window(slot, WindowRequest::Close) => {
                    changed |= self.close_slot(slot);
                }
                WakeEvent::Focus(slot) => {
                    changed |= self.focus_slot(slot);
                }
                WakeEvent::ColorScheme(slot, scheme) => {
                    changed |= self.set_slot_color_scheme(slot, scheme);
                }
                WakeEvent::ExcludeFromCapture(slot, exclude) => {
                    changed |= self.set_slot_exclude_from_capture(slot, exclude);
                }
                WakeEvent::InhibitShortcuts(slot, inhibit) => {
                    if let Some(Some(page)) = self.slots.get_mut(slot) {
                        changed |= page.set_inhibit_shortcuts(inhibit);
                    }
                }
                _ => {}
            }
        }
        changed
    }

    fn drain_shared_requests(&mut self) -> bool {
        let mut changed = false;
        let mut slot = 0;
        while slot < self.slots.len() {
            let env = self.env.clone();
            let wake = self.waker.clone();
            let visible = self.host_visible && self.visible_stack.last().copied() == Some(slot);
            let batch = match self.slots[slot].as_mut() {
                Some(page) => page.drain_shared(env, &wake, visible),
                None => {
                    slot += 1;
                    continue;
                }
            };
            if batch.woken {
                changed = true;
            }
            if let Some(scheme) = batch.color_scheme {
                changed |= self.set_app_color_scheme(scheme);
            }
            match batch.window {
                Some(WindowRequest::Open(_) | WindowRequest::Show) => {
                    changed |= self.show_slot(slot);
                }
                Some(WindowRequest::Hide) => {
                    changed |= self.hide_slot(slot);
                }
                Some(WindowRequest::Close) => {
                    changed |= self.close_slot(slot);
                }
                None => {}
            }
            if batch.activation == Some(Activation::Focus) {
                changed |= self.focus_slot(slot);
            }
            slot += 1;
        }
        changed
    }

    fn drain_shell_requests(&mut self) -> bool {
        let mut changed = false;
        let mut slot = 0;
        while slot < self.slots.len() {
            let (tx_scheme, action) = match self.slots[slot].as_mut() {
                Some(page) => (page.take_tx_color_scheme(), page.take_shell_action()),
                None => {
                    slot += 1;
                    continue;
                }
            };
            if let Some(scheme) = tx_scheme {
                changed |= self.set_slot_color_scheme(slot, scheme);
            }
            match action {
                PageShellAction::Close => changed |= self.close_slot(slot),
                PageShellAction::UserCloseRequest => changed |= self.request_close_slot(slot),
                PageShellAction::None => {}
            }
            slot += 1;
        }
        changed
    }

    /// Drains `open_window`, `WindowHandle` events, `AppHandle`/`Shared` requests, and
    /// `Tx::close_window` / `Tx::request_user_close` requests until settled (bounded).
    /// Returns whether the visible stack or top page changed and needs a redraw.
    pub(crate) fn pump(&mut self) -> bool {
        let mut any = false;
        for _ in 0..MAX_PUMP_ROUNDS {
            let mut round = false;
            round |= self.drain_opened();
            round |= self.drain_handle_events();
            round |= self.drain_shared_requests();
            round |= self.drain_shell_requests();
            any |= round;
            if !round {
                break;
            }
        }
        any
    }

    /// Runs a non-drawing background turn across the stack (`pump` for shared/handle updates
    /// followed by `poll_hidden` on initialized pages) without touching any surface, renderer,
    /// or layout.
    ///
    /// Returns `(dirty, wake_after_secs)` where `wake_after_secs` is the earliest finite
    /// `poll_wake_deadline` across initialized pages (ignoring paused UI animations).
    pub(crate) fn background_tick(&mut self) -> (bool, Option<f64>) {
        let mut dirty = self.pump();
        let mut wake_after_secs: Option<f64> = None;
        for slot in 0..self.slots.len() {
            let Some(page) = self.slots[slot].as_mut() else {
                continue;
            };
            let (page_dirty, page_wake) = page.background_tick();
            dirty |= page_dirty;
            if let Some(secs) = page_wake.filter(|s| s.is_finite()) {
                wake_after_secs = Some(wake_after_secs.map_or(secs, |cur| cur.min(secs)));
            }
        }
        if self.pump() {
            dirty = true;
            wake_after_secs = None;
            for slot in 0..self.slots.len() {
                if let Some(secs) = self.slots[slot]
                    .as_deref()
                    .and_then(AndroidPage::poll_wake_after_secs)
                    .filter(|s| s.is_finite())
                {
                    wake_after_secs = Some(wake_after_secs.map_or(secs, |cur| cur.min(secs)));
                }
            }
        }
        (dirty, wake_after_secs)
    }

    /// Bitmask of opt-in device signals subscribed by any visible page in this activity
    /// (`1 = App::on_shake`, `2 = App::on_screenshot`).
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn device_signal_mask(&self) -> i32 {
        self.visible_stack.iter().fold(0, |mask, &slot| {
            mask | self
                .slots
                .get(slot)
                .and_then(Option::as_deref)
                .map_or(0, AndroidPage::device_signal_mask)
        })
    }

    /// Dispatches a device shake to the topmost visible page that registered `App::on_shake`.
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn dispatch_shake(&mut self) -> bool {
        let mut handled = false;
        for idx in (0..self.visible_stack.len()).rev() {
            let slot = self.visible_stack[idx];
            if let Some(Some(page)) = self.slots.get_mut(slot)
                && page.dispatch_shake()
            {
                handled = true;
                break;
            }
        }
        if handled {
            _ = self.pump();
        }
        handled
    }

    /// Dispatches a screenshot notification to the topmost visible page that registered
    /// `App::on_screenshot`.
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn dispatch_screenshot(&mut self) -> bool {
        let mut handled = false;
        for idx in (0..self.visible_stack.len()).rev() {
            let slot = self.visible_stack[idx];
            if let Some(Some(page)) = self.slots.get_mut(slot)
                && page.dispatch_screenshot()
            {
                handled = true;
                break;
            }
        }
        if handled {
            _ = self.pump();
        }
        handled
    }

    /// Union of [`crate::Compositor::features`] requested by all pages currently in the stack.
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn compositor_features(&self) -> rune_gpu::Features {
        self.slots.iter().flatten().fold(rune_gpu::Features::empty(), |acc, page| {
            acc | page.compositor_features()
        })
    }

    /// Takes the first caller-supplied [`crate::App::with_gpu`] device from pages in the stack,
    /// clearing any remaining per-page handles so the shared Android surface owns it once.
    #[cfg(any(target_os = "android", test))]
    pub(crate) fn take_initial_gpu(&mut self) -> Option<std::sync::Arc<crate::render::Gpu>> {
        let mut chosen = None;
        for page in self.slots.iter_mut().flatten() {
            if let Some(gpu) = page.take_initial_gpu()
                && chosen.is_none()
            {
                chosen = Some(gpu);
            }
        }
        chosen
    }
}
