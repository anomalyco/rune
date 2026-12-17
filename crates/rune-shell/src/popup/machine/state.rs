//! Explicit lifecycle state and sub-phase enums for [`crate::popup::PopupHost`].

use super::super::placement::PopupPlacement;
use super::super::types::{PopupAnchorRect, PopupDismissReason, PopupParent, PopupSerial};

/// Sub-phase of [`PopupState::Repositioning`] (replaces a boolean ack flag).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RepositionPhase {
    /// Waiting for `xdg_popup.repositioned(token)` matching the latest request token.
    AwaitingToken,
    /// Received matching `xdg_popup.repositioned(token)`; waiting for its paired `configure`.
    TokenAcked,
}

/// Earlier in-flight reposition state carried when a newer `RepositionRequested` supersedes an
/// active [`PopupState::Repositioning`], so `RepositionRejected` restores it cleanly.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum PriorReposition {
    /// No earlier reposition token was pending when this request was issued.
    #[default]
    None,
    /// An earlier accepted reposition was waiting for `token` in `phase`.
    InFlight {
        token: u32,
        requested: PopupPlacement,
        phase: RepositionPhase,
    },
}

/// Earlier token-bearing [`CommitOrigin`] preserved while a superseding `RepositionRequested` is
/// being dispatched on an already-mapped [`PopupState::PendingCommit`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PriorCommitOrigin {
    /// Replaced [`CommitOrigin::Reposition`].
    Reposition { token: u32 },
    /// Replaced [`CommitOrigin::RepositionReactive`].
    RepositionReactive {
        token: u32,
        requested: PopupPlacement,
    },
    /// Replaced [`CommitOrigin::RepositionReactiveAcked`].
    RepositionReactiveAcked {
        token: u32,
        requested: PopupPlacement,
    },
}

impl PriorCommitOrigin {
    #[doc(hidden)] pub const fn into_origin(self, previous_rect: PopupAnchorRect) -> CommitOrigin {
        match self {
            Self::Reposition { token } => CommitOrigin::Reposition {
                token,
                previous_rect,
            },
            Self::RepositionReactive { token, requested } => CommitOrigin::RepositionReactive {
                token,
                requested,
                previous_rect,
            },
            Self::RepositionReactiveAcked { token, requested } => {
                CommitOrigin::RepositionReactiveAcked {
                    token,
                    requested,
                    previous_rect,
                }
            }
        }
    }
}

/// Origin of an uncommitted `xdg_surface.configure` awaiting buffer presentation in
/// [`PopupState::PendingCommit`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CommitOrigin {
    /// Initial configure before the popup has ever committed a buffer (`is_mapped() == false`).
    InitialMap,
    /// Reactive configure on an already-mapped popup (`is_mapped() == true`).
    Reconfigure { previous_rect: PopupAnchorRect },
    /// Paired configure completing `xdg_popup.reposition(token)`.
    Reposition {
        token: u32,
        previous_rect: PopupAnchorRect,
    },
    /// Reactive configure arrived while waiting for `xdg_popup.repositioned(token)`, or a fresh
    /// reposition was requested while committing a plain [`Self::Reconfigure`].
    RepositionReactive {
        token: u32,
        requested: PopupPlacement,
        previous_rect: PopupAnchorRect,
    },
    /// Same as [`Self::RepositionReactive`], after matching `repositioned(token)` arrived before
    /// the reactive frame finished committing.
    RepositionReactiveAcked {
        token: u32,
        requested: PopupPlacement,
        previous_rect: PopupAnchorRect,
    },
    /// A newer reposition `token` was requested while an earlier token's configure was still
    /// pending commit; if the newer request is rejected synchronously (`RepositionRejected`),
    /// `prior` is restored so the earlier token still completes cleanly.
    RepositionSuperseding {
        token: u32,
        requested: PopupPlacement,
        previous_rect: PopupAnchorRect,
        prior: PriorCommitOrigin,
    },
}

impl CommitOrigin {
    const fn previous_rect(self) -> Option<PopupAnchorRect> {
        match self {
            Self::InitialMap => None,
            Self::Reconfigure { previous_rect }
            | Self::Reposition { previous_rect, .. }
            | Self::RepositionReactive { previous_rect, .. }
            | Self::RepositionReactiveAcked { previous_rect, .. }
            | Self::RepositionSuperseding { previous_rect, .. } => Some(previous_rect),
        }
    }

    const fn is_initial_map(self) -> bool {
        matches!(self, Self::InitialMap)
    }

    /// Computes the next [`CommitOrigin`] when `RepositionRequested` runs on a mapped
    /// `PendingCommit`, preserving any earlier in-flight reposition token for rollback.
    #[doc(hidden)] pub const fn with_reposition(
        self,
        requested: PopupPlacement,
        token: u32,
    ) -> Option<Self> {
        match self {
            Self::InitialMap => None,
            Self::Reconfigure { previous_rect } => Some(Self::RepositionReactive {
                token,
                requested,
                previous_rect,
            }),
            Self::Reposition {
                token: prev_token,
                previous_rect,
            } => Some(Self::RepositionSuperseding {
                token,
                requested,
                previous_rect,
                prior: PriorCommitOrigin::Reposition { token: prev_token },
            }),
            Self::RepositionReactive {
                token: prev_token,
                requested: prev_req,
                previous_rect,
            }
            | Self::RepositionSuperseding {
                token: prev_token,
                requested: prev_req,
                previous_rect,
                ..
            } => Some(Self::RepositionSuperseding {
                token,
                requested,
                previous_rect,
                prior: PriorCommitOrigin::RepositionReactive {
                    token: prev_token,
                    requested: prev_req,
                },
            }),
            Self::RepositionReactiveAcked {
                token: prev_token,
                requested: prev_req,
                previous_rect,
            } => Some(Self::RepositionSuperseding {
                token,
                requested,
                previous_rect,
                prior: PriorCommitOrigin::RepositionReactiveAcked {
                    token: prev_token,
                    requested: prev_req,
                },
            }),
        }
    }

    /// Reverts a rejected `RepositionRequested` while preserving any earlier token-bearing origin
    /// (and never discarding an already compositor-acknowledged `RepositionReactiveAcked`).
    #[doc(hidden)] pub const fn reject_reposition(self) -> Self {
        match self {
            Self::RepositionSuperseding {
                previous_rect,
                prior,
                ..
            } => prior.into_origin(previous_rect),
            Self::RepositionReactive { previous_rect, .. } => Self::Reconfigure { previous_rect },
            other => other,
        }
    }

    /// Advances `origin` when `xdg_popup.repositioned(token)` arrives before commit completes.
    #[doc(hidden)] pub const fn ack_token(self, token: u32) -> Self {
        match self {
            Self::RepositionReactive {
                token: expected,
                requested,
                previous_rect,
            }
            | Self::RepositionSuperseding {
                token: expected,
                requested,
                previous_rect,
                ..
            } if expected == token => Self::RepositionReactiveAcked {
                token: expected,
                requested,
                previous_rect,
            },
            other => other,
        }
    }

    /// Normalizes `origin` when a subsequent `xdg_surface.configure` supersedes an uncommitted one.
    #[doc(hidden)] pub const fn on_configure(self) -> Self {
        match self {
            Self::RepositionReactiveAcked {
                token,
                previous_rect,
                ..
            } => Self::Reposition {
                token,
                previous_rect,
            },
            Self::RepositionSuperseding {
                token,
                requested,
                previous_rect,
                ..
            } => Self::RepositionReactive {
                token,
                requested,
                previous_rect,
            },
            other => other,
        }
    }
}

/// Sub-phase of [`PopupState::Dismissing`] (makes destroying a parent with live children
/// unrepresentable).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DismissPhase {
    /// Waiting for `remaining` (`>= 1`) direct child popups to finish destroying first.
    AwaitingChildren { remaining: usize },
    /// All child popups have destroyed and `DestroyNativePopup` has been emitted for this popup.
    DestroyingNative,
}

/// Explicit lifecycle state of a single anchored popup.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum PopupState {
    /// No native popup surface has been created yet.
    #[default]
    Closed,
    /// Native popup was requested (`get_popup` + initial empty `commit`) and awaits the first
    /// compositor `configure` event.
    PendingConfigure {
        parent: PopupParent,
        requested: PopupPlacement,
        scale_factor: f32,
        grab_attached: bool,
        trigger_serial: Option<PopupSerial>,
        return_focus_on_dismiss: bool,
        keyboard_focus_held: bool,
    },
    /// Received `xdg_surface.configure` and emitted configure ack, window geometry, and frame
    /// present effects; awaits [`PopupEvent::FrameCommitted`] before entering [`Self::Mapped`] (or
    /// returning to [`Self::Repositioning`]).
    PendingCommit {
        parent: PopupParent,
        rect: PopupAnchorRect,
        scale_factor: f32,
        configure_serial: u32,
        grab_attached: bool,
        trigger_serial: Option<PopupSerial>,
        return_focus_on_dismiss: bool,
        keyboard_focus_held: bool,
        origin: CommitOrigin,
    },
    /// Popup acknowledged a configure event, committed a rendered buffer, and is mapped at `rect`.
    Mapped {
        parent: PopupParent,
        rect: PopupAnchorRect,
        scale_factor: f32,
        configure_serial: u32,
        grab_attached: bool,
        return_focus_on_dismiss: bool,
        keyboard_focus_held: bool,
    },
    /// Popup issued an `xdg_popup.reposition(positioner, token)` and awaits `repositioned(token)`
    /// followed by `configure` and its buffer commit.
    Repositioning {
        parent: PopupParent,
        current_rect: PopupAnchorRect,
        requested: PopupPlacement,
        token: u32,
        scale_factor: f32,
        last_configure_serial: u32,
        grab_attached: bool,
        return_focus_on_dismiss: bool,
        keyboard_focus_held: bool,
        phase: RepositionPhase,
        prior: PriorReposition,
    },
    /// Dismissal started. On Wayland, a parent popup MUST wait for all descendant popups
    /// to be destroyed before destroying itself (`not_the_topmost_popup`).
    Dismissing {
        parent: PopupParent,
        reason: PopupDismissReason,
        restore_parent_focus: bool,
        phase: DismissPhase,
    },
    /// Terminal state after native destruction completed.
    Dismissed { reason: PopupDismissReason },
}

impl PopupState {
    /// True while the popup is open (`PendingConfigure`, `PendingCommit`, `Mapped`, or
    /// `Repositioning`).
    pub const fn is_open(&self) -> bool {
        matches!(
            self,
            Self::PendingConfigure { .. }
                | Self::PendingCommit { .. }
                | Self::Mapped { .. }
                | Self::Repositioning { .. }
        )
    }

    /// True once the popup has committed its initial buffer and is not dismissing or dismissed.
    pub const fn is_mapped(&self) -> bool {
        match *self {
            Self::Mapped { .. } | Self::Repositioning { .. } => true,
            Self::PendingCommit { origin, .. } => !origin.is_initial_map(),
            Self::Closed
            | Self::PendingConfigure { .. }
            | Self::Dismissing { .. }
            | Self::Dismissed { .. } => false,
        }
    }

    /// True while awaiting child teardown or native destruction.
    pub const fn is_dismissing(&self) -> bool {
        matches!(self, Self::Dismissing { .. })
    }

    /// True once the popup reached [`Self::Dismissed`].
    pub const fn is_dismissed(&self) -> bool {
        matches!(self, Self::Dismissed { .. })
    }

    /// Parent surface recorded for this popup while alive or dismissing.
    pub const fn parent(&self) -> Option<PopupParent> {
        match *self {
            Self::PendingConfigure { parent, .. }
            | Self::PendingCommit { parent, .. }
            | Self::Mapped { parent, .. }
            | Self::Repositioning { parent, .. }
            | Self::Dismissing { parent, .. } => Some(parent),
            Self::Closed | Self::Dismissed { .. } => None,
        }
    }

    /// Latest committed rectangle in parent-surface logical points, if mapped.
    pub const fn rect(&self) -> Option<PopupAnchorRect> {
        match *self {
            Self::Mapped { rect, .. } => Some(rect),
            Self::Repositioning { current_rect, .. } => Some(current_rect),
            Self::PendingCommit { origin, .. } => origin.previous_rect(),
            Self::Closed
            | Self::PendingConfigure { .. }
            | Self::Dismissing { .. }
            | Self::Dismissed { .. } => None,
        }
    }

    /// Current logical-to-physical scale factor while open.
    pub const fn scale_factor(&self) -> Option<f32> {
        match *self {
            Self::PendingConfigure { scale_factor, .. }
            | Self::PendingCommit { scale_factor, .. }
            | Self::Mapped { scale_factor, .. }
            | Self::Repositioning { scale_factor, .. } => Some(scale_factor),
            Self::Closed | Self::Dismissing { .. } | Self::Dismissed { .. } => None,
        }
    }

    /// True when this popup has an active explicit grab (`xdg_popup.grab`).
    pub const fn grab_attached(&self) -> bool {
        match *self {
            Self::PendingConfigure { grab_attached, .. }
            | Self::PendingCommit { grab_attached, .. }
            | Self::Mapped { grab_attached, .. }
            | Self::Repositioning { grab_attached, .. } => grab_attached,
            Self::Closed | Self::Dismissing { .. } | Self::Dismissed { .. } => false,
        }
    }

    /// True while this popup's own surface currently holds keyboard focus.
    pub const fn holds_keyboard_focus(&self) -> bool {
        match *self {
            Self::PendingConfigure {
                keyboard_focus_held,
                ..
            }
            | Self::PendingCommit {
                keyboard_focus_held,
                ..
            }
            | Self::Mapped {
                keyboard_focus_held,
                ..
            }
            | Self::Repositioning {
                keyboard_focus_held,
                ..
            } => keyboard_focus_held,
            Self::Closed | Self::Dismissing { .. } | Self::Dismissed { .. } => false,
        }
    }
}
