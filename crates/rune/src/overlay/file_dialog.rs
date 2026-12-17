//! Standalone native file dialogs for desktop overlays and opt-in suspension while any file
//! dialog in the app is open (`OverlaySpec::suspend_during_file_dialog`).

use std::time::Duration;

use winit::event_loop::ActiveEventLoop;

use super::{OverlayApp, OverlayCore};
use crate::machine::Effects;
use crate::runtime::RuntimeCore;
use crate::window::DriverBridge;

/// Whether this overlay is temporarily hidden while any native file dialog in the app is open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::overlay) enum DialogSuspend {
    #[default]
    Idle,
    /// Temporarily hidden because a file dialog is active and `suspend_during_file_dialog` is on;
    /// restores automatically once no file dialog remains active unless explicitly hidden first.
    Suspended,
}

impl DialogSuspend {
    #[inline]
    pub(in crate::overlay) const fn is_suspended(self) -> bool {
        matches!(self, Self::Suspended)
    }
}

/// Inputs that transition [`DialogSuspend`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::overlay) enum DialogSuspendEvent {
    /// Reconcile against whether any host in the app currently has an active file dialog.
    Sync {
        dialogs_active: bool,
        policy: bool,
        shown: bool,
    },
    /// The app explicitly asked to show this overlay (`show` or `fade_in`).
    ExplicitShow {
        dialogs_active: bool,
        policy: bool,
    },
    /// The app explicitly hid or closed this overlay (`hide`, `fade_out`, `Shell::Close`, `close`).
    ExplicitHide,
    /// `OverlayHandle::set_suspend_during_file_dialog` changed the policy at runtime.
    PolicyChanged {
        dialogs_active: bool,
        policy: bool,
        shown: bool,
    },
}

/// Side effects emitted by [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::overlay) enum DialogSuspendEffect {
    /// Hide the overlay immediately (`Duration::ZERO`) without cancelling its own file dialog.
    SuspendHide,
    /// Show the overlay immediately (`Duration::ZERO`) once file dialogs close or policy turns off.
    RestoreShow,
    /// Proceed with the caller's explicit `show` / `fade_in`.
    ShowNow,
}

/// Steps the opt-in file-dialog suspension state machine and returns the host effects to carry out.
pub(in crate::overlay) fn step(
    state: &mut DialogSuspend,
    event: DialogSuspendEvent,
) -> Effects<DialogSuspendEffect> {
    let mut effects = Effects::none();
    match (*state, event) {
        (
            DialogSuspend::Idle,
            DialogSuspendEvent::Sync { dialogs_active: true, policy: true, shown: true }
            | DialogSuspendEvent::PolicyChanged { dialogs_active: true, policy: true, shown: true },
        ) => {
            *state = DialogSuspend::Suspended;
            effects.push(DialogSuspendEffect::SuspendHide);
        }
        (
            DialogSuspend::Idle,
            DialogSuspendEvent::Sync { .. } | DialogSuspendEvent::PolicyChanged { .. },
        ) => {}
        (
            DialogSuspend::Suspended,
            DialogSuspendEvent::Sync { dialogs_active: false, .. }
            | DialogSuspendEvent::Sync { policy: false, .. }
            | DialogSuspendEvent::PolicyChanged { dialogs_active: false, .. }
            | DialogSuspendEvent::PolicyChanged { policy: false, .. },
        ) => {
            *state = DialogSuspend::Idle;
            effects.push(DialogSuspendEffect::RestoreShow);
        }
        (
            DialogSuspend::Suspended,
            DialogSuspendEvent::Sync { dialogs_active: true, policy: true, shown: true }
            | DialogSuspendEvent::PolicyChanged { dialogs_active: true, policy: true, shown: true },
        ) => {
            effects.push(DialogSuspendEffect::SuspendHide);
        }
        (
            DialogSuspend::Suspended,
            DialogSuspendEvent::Sync { dialogs_active: true, policy: true, shown: false }
            | DialogSuspendEvent::PolicyChanged { dialogs_active: true, policy: true, shown: false },
        ) => {}
        (_, DialogSuspendEvent::ExplicitShow { dialogs_active: true, policy: true }) => {
            *state = DialogSuspend::Suspended;
        }
        (_, DialogSuspendEvent::ExplicitShow { .. }) => {
            *state = DialogSuspend::Idle;
            effects.push(DialogSuspendEffect::ShowNow);
        }
        (_, DialogSuspendEvent::ExplicitHide) => {
            *state = DialogSuspend::Idle;
        }
    }
    effects
}

impl OverlayCore {
    #[inline]
    pub(in crate::overlay) fn has_active_file_dialog(&self, rt: &RuntimeCore) -> bool {
        self.file_dialog.is_active(rt)
    }

    /// Polls any in-flight standalone file dialog and queues its answer on `rt`.
    /// While this overlay is suspended for an active file dialog, the queued callback waits for
    /// the event loop's pre-`about_to_wait` suspension reconciliation to restore the overlay first
    /// (or runs via `hidden_input` if a sibling host still holds a dialog open).
    pub(in crate::overlay) fn file_dialog_due(&mut self, app: &mut dyn OverlayApp) -> bool {
        if !self.file_dialog.answer_core(app.rt_mut()) {
            return false;
        }
        self.dirty = true;
        self.release_frame_hold();
        if self.frameless() && !self.dialog_suspend.is_suspended() {
            self.advance(app);
        }
        true
    }

    /// Opens a pending file dialog standalone (unparented, never revealing the main window) while
    /// this overlay is shown (or suspended while keeping its own dialog chain alive).
    pub(in crate::overlay) fn open_file_dialog(&mut self, app: &mut dyn OverlayApp) -> bool {
        if !(self.presence.shown() || self.dialog_suspend.is_suspended()) {
            return false;
        }
        if !self.file_dialog.open_standalone_core(app.rt_mut()) {
            return false;
        }
        self.dirty = true;
        self.release_frame_hold();
        true
    }

    /// Refuses any file dialog requested on a hidden (non-suspended) overlay before the turn ends.
    pub(in crate::overlay) fn refuse_hidden_file_dialog(&mut self, app: &mut dyn OverlayApp) -> bool {
        if self.presence.shown() || self.dialog_suspend.is_suspended() {
            return false;
        }
        if app.rt().file_dialog().is_none() {
            return false;
        }
        app.rt_mut()
            .refuse_file_dialog_unsupported("cannot open a file dialog while the overlay is hidden");
        self.dirty = true;
        true
    }

    /// Handles `Tx::close_window()` (`Shell::Close`) on an overlay — including while suspended for
    /// a file dialog — transitioning `DialogSuspend::Suspended -> Idle`, cancelling any in-flight
    /// file dialog, and hiding the overlay so it never auto-reappears when the dialog ends.
    pub(in crate::overlay) fn take_shell_close(&mut self, app: &mut dyn OverlayApp) -> bool {
        if matches!(app.rt().shell_request, Some(crate::el::Shell::Close)) {
            app.rt_mut().shell_request = None;
            self.hide(app);
            return true;
        }
        false
    }

    /// Clears dialog suspension and cancels any in-flight file dialog owned by this overlay on an
    /// explicit hide, close, or termination.
    pub(in crate::overlay) fn on_explicit_hide(&mut self, app: &mut dyn OverlayApp) {
        let _ = step(&mut self.dialog_suspend, DialogSuspendEvent::ExplicitHide);
        app.file_dialog_cancel(&mut self.file_dialog);
    }

    pub(in crate::overlay) fn show_or_suspend(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &ActiveEventLoop,
        fade: Duration,
    ) {
        let effects = step(
            &mut self.dialog_suspend,
            DialogSuspendEvent::ExplicitShow {
                dialogs_active: self.dialogs_active,
                policy: self.suspend_during_file_dialog,
            },
        );
        let mut show_now = false;
        for effect in effects {
            match effect {
                DialogSuspendEffect::ShowNow | DialogSuspendEffect::RestoreShow => show_now = true,
                DialogSuspendEffect::SuspendHide => self.hide_for_suspend(app),
            }
        }
        if show_now {
            self.show_fading(app, event_loop, fade);
        } else if self.presence.drawing() {
            self.hide_for_suspend(app);
        }
    }

    pub(in crate::overlay) fn on_suspend_policy_changed(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &ActiveEventLoop,
    ) {
        if self.closed || self.gpu_loss_failed() {
            return;
        }
        let effects = step(
            &mut self.dialog_suspend,
            DialogSuspendEvent::PolicyChanged {
                dialogs_active: self.dialogs_active,
                policy: self.suspend_during_file_dialog,
                shown: self.presence.shown(),
            },
        );
        self.apply_dialog_suspend_effects(app, event_loop, effects);
    }

    pub(in crate::overlay) fn sync_file_dialog_suspension(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &ActiveEventLoop,
        dialogs_active: bool,
    ) {
        self.dialogs_active = dialogs_active;
        if self.closed || self.gpu_loss_failed() {
            return;
        }
        let effects = step(
            &mut self.dialog_suspend,
            DialogSuspendEvent::Sync {
                dialogs_active,
                policy: self.suspend_during_file_dialog,
                shown: self.presence.shown(),
            },
        );
        self.apply_dialog_suspend_effects(app, event_loop, effects);
    }

    fn apply_dialog_suspend_effects(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &ActiveEventLoop,
        effects: Effects<DialogSuspendEffect>,
    ) {
        for effect in effects {
            match effect {
                DialogSuspendEffect::SuspendHide => self.hide_for_suspend(app),
                DialogSuspendEffect::RestoreShow | DialogSuspendEffect::ShowNow => {
                    self.show_fading(app, event_loop, Duration::ZERO);
                }
            }
        }
    }

    #[cfg(test)]
    pub(in crate::overlay) fn open_file_dialog_with<F>(
        &mut self,
        app: &mut dyn OverlayApp,
        show: F,
    ) -> bool
    where
        F: FnOnce(
            crate::FileDialogKind,
            bool,
            crate::FileDialogOptions,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = rune_el::file_dialog::choice::DialogOutcome>>>,
    {
        if !(self.presence.shown() || self.dialog_suspend.is_suspended()) {
            return false;
        }
        if !self.file_dialog.open_core_with(app.rt_mut(), show) {
            return false;
        }
        self.dirty = true;
        self.release_frame_hold();
        true
    }
}

#[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
impl super::OverlayHost {
    #[inline]
    pub(crate) fn inspect_presented_frame(&self) -> u64 {
        self.core.meter.totals().presents
    }

    #[inline]
    pub(crate) fn inspect_has_file_dialog(&self) -> bool {
        self.app.rt().file_dialog().is_some()
    }

    /// Summary entry exposed to `--inspect-socket` `hello` and `windows`.
    pub(crate) fn inspect_summary(&self) -> serde_json::Value {
        let rt = self.app.rt();
        serde_json::json!({
            "key": self.core.name,
            "overlay": true,
            "frame": self.inspect_presented_frame(),
            "revision": rt.commit_generation(),
            "idle": self.core.idle,
            "shown": self.core.presence.shown(),
            "suspended": self.core.dialog_suspend.is_suspended(),
            "inputDenied": false,
            "backgroundLocked": false,
            "recording": false,
            "clockMode": "wall",
        })
    }

    #[inline]
    pub(crate) fn inspect_rt(&self) -> &RuntimeCore {
        self.app.rt()
    }

    #[inline]
    pub(crate) fn inspect_is_idle(&self) -> bool {
        self.core.idle
    }

    pub(crate) fn inspect_with_dispatch_parts(
        &mut self,
        f: &mut dyn FnMut(
            &mut RuntimeCore,
            &mut dyn crate::runtime::AppDriver,
            &str,
            &mut dyn super::runtime_hooks::shell_presenters::FileDialogPresenter,
            &mut dyn super::runtime_hooks::shell_presenters::PopupMenuPresenter,
        ),
    ) {
        let key = self.core.name;
        let (file_dialog, popup) = (&mut self.core.file_dialog, &mut self.core.popup);
        self.app.with_driver(&mut |rt, driver| {
            f(rt, driver, key, file_dialog, popup);
        });
    }

    #[inline]
    pub(crate) fn inspect_mark_dirty_after_dispatch(&mut self) {
        self.core.dirty = true;
        self.core.release_frame_hold();
    }

    /// Tree response payload exposed to `--inspect-socket` `tree` (including pending `fileDialog`).
    #[cfg(test)]
    pub(crate) fn inspect_tree_payload(&self) -> serde_json::Value {
        crate::tooling::inspect_socket::desktop_host::overlay_inspect_tree_payload(self)
    }

    /// Dispatches one `--inspect-socket` script event (including `file-dialog` and
    /// `file-dialog-cancel`) onto this live overlay host.
    #[cfg(test)]
    pub(crate) fn inspect_dispatch_event(
        &mut self,
        idx: usize,
        ev: &crate::tooling::Ev,
        last_down: &mut (f32, f32),
        drag_target: &mut Option<(f32, f32)>,
        active_drag_out: &mut Option<crate::tooling::SyntheticDragOut>,
    ) -> Result<(), String> {
        crate::tooling::inspect_socket::desktop_host::overlay_inspect_dispatch_event(
            self,
            idx,
            ev,
            last_down,
            drag_target,
            active_drag_out,
        )
    }
}

#[cfg(test)]
#[path = "file_dialog_tests.rs"]
mod tests;
