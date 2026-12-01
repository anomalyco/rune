//! Exporting a Wayland window's toplevel through `zxdg_exporter_v2` (xdg-foreign), so a dialog
//! another process draws for it (the portal's file chooser) is made its child: the portal's
//! `parent_window` is `wayland:<handle>`, which the compositor ties to the exported toplevel,
//! keeping the dialog above the window and modal to it.
//!
//! A window exports when it's first focused and keeps the export while shown: the handle is
//! asked for without a roundtrip, and is there by the time a dialog opens. Hiding the window
//! drops it. The pure state machine is here so every transition is tested on every host; the
//! wire is `foreign/wire.rs`.

use crate::machine::Effects;

#[cfg(all(any(test, feature = "native-file-dialog"), target_os = "linux"))]
pub(crate) mod wire;

/// One window's export.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    /// Not exported (not focused yet, or hidden since).
    #[default]
    Idle,
    /// `export_toplevel` went out; its handle hasn't come.
    Exporting,
    /// The compositor's handle for the window.
    Exported(String),
    /// The compositor has no `zxdg_exporter_v2`: dialogs open without a parent.
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// The window gained focus; `can_export` when the compositor offers `zxdg_exporter_v2`.
    Focused { can_export: bool },
    /// The compositor's `zxdg_exported_v2.handle`.
    Handle(String),
    /// The window was hidden or is closing.
    Hidden,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// `zxdg_exporter_v2.export_toplevel` for the window's surface.
    Export,
    /// `zxdg_exported_v2.destroy`: the handle stops naming the window.
    Destroy,
}

impl State {
    /// The handle a dialog's parent names, once the compositor gave one.
    pub(crate) fn handle(&self) -> Option<&str> {
        match self {
            State::Exported(handle) if !handle.is_empty() => Some(handle),
            _ => None,
        }
    }
}

pub(crate) fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match (&*state, event) {
        (State::Idle, Event::Focused { can_export: true }) => {
            *state = State::Exporting;
            Effects::one(Effect::Export)
        }
        (State::Idle, Event::Focused { can_export: false }) => {
            *state = State::Unavailable;
            Effects::none()
        }
        (State::Exporting | State::Exported(_), Event::Handle(handle)) => {
            *state = State::Exported(handle);
            Effects::none()
        }
        (State::Exporting | State::Exported(_), Event::Hidden) => {
            *state = State::Idle;
            Effects::one(Effect::Destroy)
        }
        (State::Unavailable, Event::Hidden) => {
            *state = State::Idle;
            Effects::none()
        }
        (State::Exporting | State::Exported(_) | State::Unavailable, Event::Focused { .. })
        | (State::Idle | State::Unavailable, Event::Handle(_))
        | (State::Idle, Event::Hidden) => Effects::none(),
    }
}

#[cfg(test)]
#[path = "foreign_tests.rs"]
mod tests;
