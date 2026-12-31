//! Monotonic X11 popup input-serial tracker merging parent-window presses (captured on
//! `rune-window`'s primary event loop) with popup-window presses from [`super::super::backend::X11PopupBackend`].

use crate::popup::PopupInputKind;

/// Tracks the latest usable X11 input serial across both the bound parent window and open popups.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct X11InputSerials {
    next_serial: u32,
    latest: Option<(u32, u32, PopupInputKind)>,
    last_parent_press: Option<(u32, PopupInputKind)>,
}

impl Default for X11InputSerials {
    fn default() -> Self {
        Self::new()
    }
}

impl X11InputSerials {
    #[doc(hidden)] pub const fn new() -> Self {
        Self {
            next_serial: 1,
            latest: None,
            last_parent_press: None,
        }
    }

    /// Allocates a fresh seat-`1` input serial and records it as the latest usable serial.
    #[doc(hidden)] pub fn alloc(&mut self, kind: PopupInputKind) -> u32 {
        let serial = self.next_serial;
        self.next_serial = serial.wrapping_add(1).max(1);
        self.latest = Some((1, serial, kind));
        serial
    }

    /// Snapshots any press already present on the newly bound parent window as a baseline so a
    /// pre-bind press cannot satisfy a post-bind grab.
    #[doc(hidden)] pub fn reset_for_parent(&mut self, baseline: Option<(u32, PopupInputKind)>) {
        self.latest = None;
        self.last_parent_press = baseline;
    }

    /// Clears the active serial on parent close, minimize, or deactivation while keeping the last
    /// observed parent press snapshot so a pre-close parent press cannot resurrect.
    #[doc(hidden)] pub fn clear_active(&mut self) {
        self.latest = None;
    }

    /// Returns the last allocated serial without observing new parent input.
    #[doc(hidden)] pub const fn peek(&self) -> Option<(u32, u32, PopupInputKind)> {
        self.latest
    }

    /// Observes the parent window's current press serial (if any), allocating a fresh monotonic
    /// backend serial whenever a new parent press has arrived since the previous observation.
    #[doc(hidden)] pub fn latest_with_parent(
        &mut self,
        parent_press: Option<(u32, PopupInputKind)>,
    ) -> Option<(u32, u32, PopupInputKind)> {
        if let Some(raw) = parent_press
            && self.last_parent_press != Some(raw)
        {
            self.last_parent_press = Some(raw);
            let _ = self.alloc(raw.1);
        }
        self.latest
    }
}
