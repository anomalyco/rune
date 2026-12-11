//! Pure-Rust state machine for web page lifecycle hooks: `pagehide` / `pageshow` flush
//! deduplication (`App::on_quit`) and opt-in `beforeunload` dirty-state guard attachment
//! (`App::confirm_leave` / `Tx::set_confirm_leave`).
//!
//! Lives in `platform/web_math` so every state transition and runtime integration runs in native
//! unit tests as well as on `wasm32`.
#![cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]

/// Whether the current page-hide or quit cycle still owes an [`App::on_quit`](crate::App::on_quit)
/// flush.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FlushState {
    /// Armed to flush synchronously on the next `pagehide` or programmatic quit.
    #[default]
    Armed,
    /// Already flushed for the current leave or quit cycle; guarded against double-firing across
    /// duplicate `pagehide` / `unload` / teardown transitions until restored from bfcache
    /// (`pageshow` with `persisted == true`).
    Flushed,
}

/// Lifecycle inputs delivered from browser window events or app/island teardown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PageLifecycleEvent {
    /// Browser `pagehide` (or legacy fallback `unload`) flush trigger.
    PageHide,
    /// Browser `pageshow` event (`persisted == true` when restored from bfcache).
    PageShow { persisted: bool },
    /// App-initiated quit or island unmount (`Tx::quit`, `AppHandle::quit`, `IslandHandle::unmount`).
    ProgrammaticQuit,
    /// App toggled its opt-in dirty leave guard (`App::confirm_leave` / `Tx::set_confirm_leave`).
    SetConfirmLeave(bool),
    /// Host is tearing down and detaching all DOM listeners.
    Dispose,
}

/// Side effect the web host must perform after stepping [`PageLifecycle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PageLifecycleEffect {
    /// Invoke `App::on_quit` synchronously right now.
    FlushQuit,
    /// Attach (`true`) or detach (`false`) the `beforeunload` listener in JS.
    SyncBeforeUnload(bool),
}

/// Tracks `pagehide` flush deduplication, bfcache re-arming, and `beforeunload` dirty-guard
/// attachment for one running web app or island.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PageLifecycle {
    flush: FlushState,
    confirm_leave: bool,
    disposed: bool,
}

impl PageLifecycle {
    pub(crate) const fn new(confirm_leave: bool) -> Self {
        Self {
            flush: FlushState::Armed,
            confirm_leave,
            disposed: false,
        }
    }

    /// Whether `beforeunload` must be attached immediately at mount (`false` for clean apps so
    /// clean tabs preserve full browser bfcache eligibility).
    pub(crate) const fn initial_before_unload(&self) -> bool {
        !self.disposed && self.confirm_leave
    }

    /// Whether a `beforeunload` event would currently call `preventDefault()` and set
    /// `returnValue = ""`.
    #[cfg(test)]
    pub(crate) const fn should_prevent_before_unload(&self) -> bool {
        !self.disposed && self.confirm_leave
    }

    #[cfg(test)]
    pub(crate) const fn flush_state(&self) -> FlushState {
        self.flush
    }

    #[cfg(test)]
    pub(crate) const fn is_disposed(&self) -> bool {
        self.disposed
    }

    pub(crate) fn step(&mut self, event: PageLifecycleEvent) -> Option<PageLifecycleEffect> {
        if self.disposed {
            return None;
        }
        match event {
            PageLifecycleEvent::PageHide | PageLifecycleEvent::ProgrammaticQuit => {
                if self.flush == FlushState::Flushed {
                    return None;
                }
                self.flush = FlushState::Flushed;
                Some(PageLifecycleEffect::FlushQuit)
            }
            PageLifecycleEvent::PageShow { persisted } => {
                if persisted && self.flush == FlushState::Flushed {
                    self.flush = FlushState::Armed;
                }
                None
            }
            PageLifecycleEvent::SetConfirmLeave(confirm) => {
                if self.confirm_leave == confirm {
                    return None;
                }
                self.confirm_leave = confirm;
                Some(PageLifecycleEffect::SyncBeforeUnload(confirm))
            }
            PageLifecycleEvent::Dispose => {
                self.disposed = true;
                self.flush = FlushState::Flushed;
                if self.confirm_leave {
                    self.confirm_leave = false;
                    Some(PageLifecycleEffect::SyncBeforeUnload(false))
                } else {
                    None
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "lifecycle_tests.rs"]
mod tests;
