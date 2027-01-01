//! Outcome, fallback reason, dismissal reason, handle, and notification types for
//! [`PopupHost`](super::super::PopupHost).

use std::fmt;

use super::{PopupAnchorRect, PopupId, PopupParent, PopupSerial};

/// Typed reason a popup could not open natively (or reposition natively) and must degrade to
/// in-window rendering.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PopupFallbackReason {
    /// This OS target does not yet have a native `PopupHost` backend (iOS, Android, or web).
    UnsupportedPlatform,
    /// The current windowing backend on this OS does not implement `PopupHost` (for example X11
    /// when compiled with the `x11` feature disabled).
    UnsupportedBackend,
    /// The Wayland compositor did not advertise required globals (`wl_compositor` or `xdg_wm_base`).
    MissingCompositorProtocol,
    /// The parent window is unbound, closed, hidden, or has no native `xdg_surface`.
    ParentNotAvailable,
    /// The requested parent popup is unknown, dismissing, or already dismissed.
    ParentPopupNotMapped,
    /// `xdg_popup.grab` requires a parent that is either an `xdg_toplevel` or another grabbed
    /// `xdg_popup`, and [`PopupGrabPolicy::RequireGrab`] was requested under an ungrabbed parent.
    ParentNotGrabbed,
    /// [`PopupGrabPolicy::RequireGrab`] was requested without any captured input serial.
    MissingSerial,
    /// [`PopupGrabPolicy::RequireGrab`] was requested with a stale, invalidated, or rejected serial.
    StaleSerial,
    /// The requested placement contains non-finite coordinates, negative anchor extents, or
    /// non-positive popup dimensions.
    InvalidPlacement,
    /// Opening this nested popup would exceed [`MAX_POPUP_DEPTH`].
    NestingLimitExceeded,
    /// Opening this popup would exceed [`MAX_POPUPS_PER_HOST`].
    PopupLimitExceeded,
    /// The compositor's `xdg_wm_base` is older than version 3 and lacks `xdg_popup.reposition`.
    RepositionUnsupported,
    /// Neither a live, non-lost shared GPU device nor a CPU surface renderer is currently
    /// available to render the popup surface; Rune refuses to map an invisible unbuffered popup
    /// or hold an invisible seat grab.
    NoSurfaceRenderer,
    /// A fractional HiDPI scale (or HiDPI scale on `wl_compositor` < v3) was requested on a
    /// compositor that does not advertise `wp_viewporter`, so committing a buffer would risk an
    /// `invalid_size` protocol error.
    UnsupportedFractionalScale,
    /// Creating, configuring, acquiring, or presenting the popup's GPU surface failed (including
    /// GPU device loss).
    SurfaceCreationFailed,
    /// Opening a grabbing popup would violate Wayland's topmost grab stack; dismiss down first.
    GrabNotTopmost,
    /// Called from a thread other than the UI thread owning the native display connection.
    OffUiThread,
    /// The native display connection failed or rejected creating the popup surface.
    BackendError,
}

impl fmt::Display for PopupFallbackReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::UnsupportedPlatform => {
                "native anchored popups are not implemented on this platform"
            }
            Self::UnsupportedBackend => {
                "native anchored popups are unsupported on this windowing backend"
            }
            Self::MissingCompositorProtocol => {
                "compositor does not advertise wl_compositor and xdg_wm_base"
            }
            Self::ParentNotAvailable => "parent window surface is not currently available",
            Self::ParentPopupNotMapped => "parent popup is missing or no longer open",
            Self::ParentNotGrabbed => "grabbing nested popup requires a grabbed parent popup",
            Self::MissingSerial => "grabbing popup requires a captured user-input serial",
            Self::StaleSerial => "trigger input serial is stale or was rejected by the compositor",
            Self::InvalidPlacement => "popup placement contains invalid coordinates or dimensions",
            Self::NestingLimitExceeded => "popup nesting depth limit exceeded",
            Self::PopupLimitExceeded => "maximum live popup count for this host exceeded",
            Self::RepositionUnsupported => {
                "compositor does not support xdg_popup.reposition (xdg_shell v3+)"
            }
            Self::NoSurfaceRenderer => {
                "no live GPU device or CPU renderer is available to render the popup surface"
            }
            Self::UnsupportedFractionalScale => {
                "compositor lacks wp_viewporter for fractional popup scaling"
            }
            Self::SurfaceCreationFailed => {
                "failed to create, configure, or present the popup GPU surface"
            }
            Self::GrabNotTopmost => "another grabbing popup is topmost on this display",
            Self::OffUiThread => "native popup operation called off the UI display thread",
            Self::BackendError => "native popup backend failed or lost its display connection",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for PopupFallbackReason {}

/// Result of calling [`PopupHost::open`](super::super::PopupHost::open).
#[derive(Clone, Debug, PartialEq)]
pub enum PopupOutcome {
    /// Accepted by the native host; initially in [`PopupState::PendingConfigure`](super::super::PopupState::PendingConfigure).
    Native(PopupHandle),
    /// Native popup hosting could not be used; render the popup inside the parent window instead.
    FallbackInWindow(PopupFallbackReason),
}

impl PopupOutcome {
    /// True when a native popup was created.
    pub const fn is_native(&self) -> bool {
        matches!(self, Self::Native(_))
    }

    /// Borrows the [`PopupHandle`] when [`Self::Native`].
    pub const fn handle(&self) -> Option<&PopupHandle> {
        match self {
            Self::Native(handle) => Some(handle),
            Self::FallbackInWindow(_) => None,
        }
    }

    /// Extracts the [`PopupHandle`] when [`Self::Native`].
    pub fn into_handle(self) -> Option<PopupHandle> {
        match self {
            Self::Native(handle) => Some(handle),
            Self::FallbackInWindow(_) => None,
        }
    }

    /// Returns the fallback reason when [`Self::FallbackInWindow`].
    pub const fn fallback_reason(&self) -> Option<PopupFallbackReason> {
        match self {
            Self::Native(_) => None,
            Self::FallbackInWindow(reason) => Some(*reason),
        }
    }
}

/// Reason a popup closed or began dismissing.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PopupDismissReason {
    /// Closed explicitly by the application.
    Programmatic,
    /// Pointer button pressed outside the popup surface.
    OutsideClick,
    /// Escape key pressed while the popup was active.
    Escape,
    /// An ancestor popup in the nested chain was dismissed first.
    ParentPopupDismissed,
    /// The parent window lost focus/activation to another window.
    ParentDeactivated,
    /// The parent window moved and the popup did not stay attached.
    ParentMoved,
    /// The parent window resized and dismissed the popup.
    ParentResized,
    /// The parent window closed or was hidden.
    ParentClosed,
    /// Compositor sent `xdg_popup.popup_done` after mapping.
    CompositorDone,
    /// Compositor sent `xdg_popup.popup_done` before first configure on a grabbed popup.
    GrabRejected,
    /// Popup GPU surface configuration, presentation, or fractional scaling failed.
    SurfaceFailed,
    /// Display connection failed or the event loop began exiting.
    HostShutdown,
}

impl PopupDismissReason {
    /// True when dismissing for this reason should return keyboard focus to the parent window
    /// (provided the popup opted into focus restoration and no ancestor popup remains active).
    pub const fn should_restore_parent_focus(self) -> bool {
        !matches!(
            self,
            Self::ParentDeactivated | Self::ParentClosed | Self::HostShutdown
        )
    }
}

/// Lightweight handle referring to a popup owned by a [`PopupHost`](super::super::PopupHost).
///
/// Raw OS display and surface handles never escape `PopupHost`; pass `handle.id()` back to the
/// owning host to update content, reposition, inspect, or dismiss.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PopupHandle {
    id: PopupId,
    parent: PopupParent,
    grab_attached: bool,
    scale_factor: f32,
}

impl PopupHandle {
    #[doc(hidden)] pub const fn new(
        id: PopupId,
        parent: PopupParent,
        grab_attached: bool,
        scale_factor: f32,
    ) -> Self {
        Self {
            id,
            parent,
            grab_attached,
            scale_factor,
        }
    }

    pub const fn id(&self) -> PopupId {
        self.id
    }

    pub const fn parent(&self) -> PopupParent {
        self.parent
    }

    /// True when an explicit seat grab (`xdg_popup.grab`) was attached before initial commit.
    pub const fn grab_attached(&self) -> bool {
        self.grab_attached
    }

    /// Parent logical-to-physical scale factor recorded when the popup was opened.
    pub const fn scale_factor(&self) -> f32 {
        self.scale_factor
    }
}

/// Lifecycle notification emitted by [`PopupHost::poll_events`](super::super::PopupHost::poll_events)
/// (and dismissal/reposition helpers) for the owning window host or view layer to consume.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq)]
pub enum PopupNotification {
    /// Popup received a configure event and entered [`PopupState::Mapped`](super::super::PopupState::Mapped).
    ///
    /// `rect` is in immediate-parent logical points: for a root popup, window points that include
    /// any Rune-drawn client-side title bar (matching
    /// [`PopupPlacement`](super::super::PopupPlacement), `Tx::read_layout`, and
    /// `Tx::read_presented`).
    Placed {
        id: PopupId,
        rect: PopupAnchorRect,
        scale_factor: f32,
        configure_serial: u32,
    },
    /// Popup completed a token-matched reposition configure cycle.
    ///
    /// `rect` uses the same immediate-parent logical points as [`Self::Placed`] (window points
    /// including any Rune-drawn client-side title bar for root popups).
    Repositioned {
        id: PopupId,
        token: u32,
        rect: PopupAnchorRect,
        scale_factor: f32,
        configure_serial: u32,
    },
    /// Compositor does not support live `xdg_popup.reposition` (`xdg_shell` < v3).
    RepositionUnsupported { id: PopupId },
    /// Popup GPU surface could not commit (for example unsupported fractional scale or device
    /// loss); the popup is being torn down so the caller should degrade to in-window rendering.
    FallbackRequired {
        id: PopupId,
        reason: PopupFallbackReason,
    },
    /// Popup surface was destroyed and reached [`PopupState::Dismissed`](super::super::PopupState::Dismissed).
    Dismissed {
        id: PopupId,
        reason: PopupDismissReason,
    },
    /// Popup's own surface gained or lost `wl_keyboard` focus.
    KeyboardFocusChanged { id: PopupId, focused: bool },
    /// The last focus-holding popup dismissed and keyboard focus should return to the parent window.
    RestoreParentFocus,
    /// A trigger serial was rejected by the compositor (for example immediate `popup_done` on a
    /// grabbing popup) and marked stale.
    SerialInvalidated { serial: PopupSerial },
    /// A pointer button press or release landed on `id`'s native popup surface.
    PointerButtonOnPopup {
        id: PopupId,
        seat: u32,
        serial: u32,
        pressed: bool,
        x: f32,
        y: f32,
    },
}
