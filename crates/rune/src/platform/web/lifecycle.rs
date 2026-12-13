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
