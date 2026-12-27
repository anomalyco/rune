//! Browser `beforeunload` dirty-state guard and `pagehide` / `pageshow` flush bridge for
//! [`App::on_quit`](crate::App::on_quit) and [`Tx::set_confirm_leave`](crate::Tx::set_confirm_leave).

use std::{cell::RefCell, rc::Weak};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};

use super::platform;
use super::web_math::lifecycle::{PageLifecycle, PageLifecycleEffect, PageLifecycleEvent};

/// Owns the browser page-lifecycle listeners (`pagehide`, `pageshow`, and opt-in `beforeunload`)
/// and mirrors their state machine for one running web app or island.
///
/// Dropping the guard detaches all JS listeners and releases any `beforeunload` dirty vote cleanly.
pub(super) struct Guard {
    handle: JsValue,
    state: PageLifecycle,
    _panic_cleanup: super::panic_hook::CleanupGuard,
    _on_page_hide: Closure<dyn FnMut()>,
    _on_page_show: Closure<dyn FnMut(bool)>,
}

impl Guard {
    pub(super) fn install(
        initial_confirm_leave: bool,
        running: Weak<RefCell<Option<super::Running>>>,
    ) -> Self {
        let hide_running = running.clone();
        let on_page_hide = Closure::<dyn FnMut()>::new(move || {
            if super::panic_hook::is_panicked() { return; }
            let Some(cell) = hide_running.upgrade() else { return };
            let _web_turn = rune_window::platform::web::enter_web_external_turn();
            let Ok(mut guard) = cell.try_borrow_mut() else { return };
            let Some(r) = guard.as_mut() else { return };
            let _island = r.panic_target.enter();
            let _phase = super::panic_hook::enter_phase(crate::PanicPhase::Update);
            r.on_page_hide();
        });
        let show_running = running;
        let on_page_show = Closure::<dyn FnMut(bool)>::new(move |persisted: bool| {
            if super::panic_hook::is_panicked() { return; }
            let Some(cell) = show_running.upgrade() else { return };
            let _web_turn = rune_window::platform::web::enter_web_external_turn();
            let Ok(mut guard) = cell.try_borrow_mut() else { return };
            let Some(r) = guard.as_mut() else { return };
            let _island = r.panic_target.enter();
            let _phase = super::panic_hook::enter_phase(crate::PanicPhase::Update);
            r.on_page_show(persisted);
        });
        let handle = platform::install_page_lifecycle(
            on_page_hide.as_ref().unchecked_ref(),
            on_page_show.as_ref().unchecked_ref(),
        );
        let state = PageLifecycle::new(initial_confirm_leave);
        if state.initial_before_unload() {
            platform::set_confirm_leave(&handle, true);
        }
        let cleanup_handle = handle.clone();
        let _panic_cleanup = super::panic_hook::register_cleanup(move || {
            platform::set_confirm_leave(&cleanup_handle, false);
            platform::dispose_page_lifecycle(&cleanup_handle);
        });
        Self {
            handle,
            state,
            _panic_cleanup,
            _on_page_hide: on_page_hide,
            _on_page_show: on_page_show,
        }
    }

    pub(super) fn set_confirm_leave(&mut self, confirm: bool) {
        if let Some(PageLifecycleEffect::SyncBeforeUnload(enabled)) =
            self.state.step(PageLifecycleEvent::SetConfirmLeave(confirm))
        {
            platform::set_confirm_leave(&self.handle, enabled);
        }
    }

    pub(super) fn should_flush_page_hide(&mut self) -> bool {
        self.state.step(PageLifecycleEvent::PageHide) == Some(PageLifecycleEffect::FlushQuit)
    }

    pub(super) fn on_page_show(&mut self, persisted: bool) {
        self.state.step(PageLifecycleEvent::PageShow { persisted });
    }

    pub(super) fn should_flush_programmatic_quit(&mut self) -> bool {
        self.state.step(PageLifecycleEvent::ProgrammaticQuit) == Some(PageLifecycleEffect::FlushQuit)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(PageLifecycleEffect::SyncBeforeUnload(enabled)) =
            self.state.step(PageLifecycleEvent::Dispose)
        {
            platform::set_confirm_leave(&self.handle, enabled);
        }
        platform::dispose_page_lifecycle(&self.handle);
    }
}

/// Explicit per-instance quit-consent driver for a running web app or island, backed by the
/// shared [`crate::quit::request::QuitConsentState`] machine so `Tx::request_quit*`,
/// `Tx::request_relaunch*`, `Tx::cancel_quit`, `AppHandle::request_quit*`,
/// `AppHandle::request_quit_then`, and `AppHandle::cancel_quit` behave identically on `wasm32`.
#[derive(Default)]
pub(super) struct WebQuitConsent {
    state: crate::quit::request::QuitConsentState,
    next_token: u64,
    callbacks: Vec<(crate::quit::request::ConsentToken, crate::app::QuitDecisionCallback)>,
    accepted_reason: Option<crate::QuitReason>,
}

impl WebQuitConsent {
    pub(super) fn quit_reason(&self) -> crate::QuitReason {
        self.accepted_reason.unwrap_or_else(|| match self.state {
            crate::quit::request::QuitConsentState::HandoffApproved { reason, .. } => reason,
            _ => crate::QuitReason::User,
        })
    }

    fn register(&mut self, cb: crate::app::QuitDecisionCallback) -> crate::quit::request::ConsentToken {
        self.next_token = self.next_token.wrapping_add(1).max(1);
        let token = crate::quit::request::ConsentToken(self.next_token);
        self.callbacks.push((token, cb));
        token
    }

    fn resolve(&mut self, token: crate::quit::request::ConsentToken, allow: bool) {
        if let Some(idx) = self.callbacks.iter().position(|(t, _)| *t == token) {
            let (_, cb) = self.callbacks.swap_remove(idx);
            cb.resolve(allow);
        }
    }

    pub(super) fn reset(&mut self) {
        let effects = crate::quit::request::step(
            &mut self.state,
            crate::quit::request::ConsentEvent::Reset,
        );
        for effect in effects {
            if let crate::quit::request::ConsentEffect::ResolveToken { token, allow } = effect {
                self.resolve(token, allow);
            }
        }
        for (_, cb) in self.callbacks.drain(..) {
            cb.resolve(false);
        }
    }

    fn run_asking(&mut self, app: &mut dyn super::app::WebApp) -> bool {
        use crate::quit::request::{ConsentEvent, step};
        let Some((reason, _, _)) = self.state.asking() else {
            return false;
        };
        let prev_shell = app.rt_mut().shell_request.take();
        let prev_consent = app.rt_mut().take_quit_consent();
        let response = app.run_on_quit_request(reason);
        let hook_shell = app.rt_mut().shell_request.take();
        let hook_consent = app.rt_mut().take_quit_consent();
        app.rt_mut().shell_request = prev_shell;
        if let Some(prev) = prev_consent {
            app.rt_mut().quit_consent = Some(prev);
        }
        let mut hook_called_quit = false;
        if let Some(shell @ (crate::el::Shell::Quit | crate::el::Shell::Relaunch)) = hook_shell {
            hook_called_quit = true;
            let after = shell.after().unwrap_or(crate::quit::After::Exit);
            let exit_now = self.step_programmatic(after, app);
            if self.state.asking().is_none() {
                return exit_now;
            }
        }
        if matches!(hook_consent, Some(crate::quit::QuitConsentTx::Cancel)) {
            self.cancel();
            return false;
        }
        let allow = hook_called_quit || response != Some(crate::QuitResponse::Defer);
        let effects = step(&mut self.state, ConsentEvent::Decided { allow });
        self.apply_effects(effects, app)
    }

    fn apply_effects(
        &mut self,
        effects: crate::machine::Effects<crate::quit::request::ConsentEffect>,
        app: &mut dyn super::app::WebApp,
    ) -> bool {
        use crate::quit::request::ConsentEffect;
        let mut wake = false;
        let mut execute = None;
        let mut suppress_exit = false;
        for effect in effects {
            match effect {
                ConsentEffect::ResolveToken { token, allow } => self.resolve(token, allow),
                ConsentEffect::WakeLoop => wake = true,
                ConsentEffect::ExecuteAction { reason, .. } => execute = Some(reason),
                ConsentEffect::SuppressExit => suppress_exit = true,
                ConsentEffect::ReturnMacNow
                | ConsentEffect::WakeAndReturnMacLater
                | ConsentEffect::ReturnMacLater
                | ConsentEffect::ScheduleMacReply
                | ConsentEffect::SendMacReply { .. } => {}
            }
        }
        if wake {
            return self.run_asking(app);
        }
        if let Some(reason) = execute && !suppress_exit {
            self.accepted_reason = Some(reason);
            return true;
        }
        false
    }

    pub(super) fn request_quit(
        &mut self,
        reason: crate::QuitReason,
        after: crate::quit::After,
        app: &mut dyn super::app::WebApp,
    ) -> bool {
        let effects = crate::quit::request::step(
            &mut self.state,
            crate::quit::request::ConsentEvent::AppQuitRequested {
                has_hooks: app.has_quit_request(),
                quitting: false,
                reason,
                action: crate::quit::request::ConsentAction::from_after(after),
            },
        );
        self.apply_effects(effects, app)
    }

    pub(super) fn request_quit_then(
        &mut self,
        reason: crate::QuitReason,
        cb: crate::app::QuitDecisionCallback,
        app: &mut dyn super::app::WebApp,
    ) -> bool {
        let token = self.register(cb);
        let effects = crate::quit::request::step(
            &mut self.state,
            crate::quit::request::ConsentEvent::AppQuitRequested {
                has_hooks: app.has_quit_request(),
                quitting: false,
                reason,
                action: crate::quit::request::ConsentAction::Handoff { token },
            },
        );
        self.apply_effects(effects, app)
    }

    pub(super) fn cancel(&mut self) {
        let effects = crate::quit::request::step(
            &mut self.state,
            crate::quit::request::ConsentEvent::CancelQuit,
        );
        for effect in effects {
            if let crate::quit::request::ConsentEffect::ResolveToken { token, allow } = effect {
                self.resolve(token, allow);
            }
        }
    }

    pub(super) fn step_programmatic(
        &mut self,
        after: crate::quit::After,
        app: &mut dyn super::app::WebApp,
    ) -> bool {
        let effects = crate::quit::request::step(
            &mut self.state,
            crate::quit::request::ConsentEvent::ProgrammaticQuit { after },
        );
        if effects.is_empty() {
            self.accepted_reason = Some(crate::QuitReason::User);
            return true;
        }
        self.apply_effects(effects, app)
    }

    pub(super) fn apply_handle(
        &mut self,
        consent: crate::app::HandleQuitConsent,
        app: &mut dyn super::app::WebApp,
    ) -> bool {
        match consent {
            crate::app::HandleQuitConsent::Request { after, reason } => {
                self.request_quit(reason, after, app)
            }
            crate::app::HandleQuitConsent::Handoff { reason, on_decision } => {
                self.request_quit_then(reason, on_decision, app)
            }
            crate::app::HandleQuitConsent::Cancel => {
                self.cancel();
                false
            }
        }
    }
}

impl Drop for WebQuitConsent {
    fn drop(&mut self) {
        self.reset();
    }
}
