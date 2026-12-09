//! Explicit per-popup lifecycle state machine and host serial freshness tracker.
//!
//! Each popup transitions strictly through:
//! `Closed -> PendingConfigure -> Mapped <-> Repositioning -> Dismissing -> Dismissed`.
//! No booleans or `Option` flags encode the phase outside [`PopupState`].

use std::collections::VecDeque;

use crate::machine::Effects;

use super::placement::{PopupPlacement, sanitize_scale_factor};
use super::types::{
    PopupAnchorRect, PopupDismissReason, PopupInputKind, PopupParent, PopupSerial,
};

/// Upper bound on rejected serials remembered per host so the cache never grows unbounded.
const MAX_REJECTED_SERIALS: usize = 16;

/// Alias for effects returned by [`step`].
pub type PopupEffects = Effects<PopupEffect>;

/// Sub-phase of [`PopupState::Repositioning`] (replaces a boolean ack flag).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RepositionPhase {
    /// Waiting for `xdg_popup.repositioned(token)` matching the latest request token.
    AwaitingToken,
    /// Received matching `xdg_popup.repositioned(token)`; waiting for its paired `configure`.
    TokenAcked,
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
    /// Popup received and acknowledged a configure event and is mapped at `rect`.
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
    /// followed by `configure`.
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
    Dismissed {
        reason: PopupDismissReason,
    },
}

impl PopupState {
    /// True while the popup is open (`PendingConfigure`, `Mapped`, or `Repositioning`).
    pub const fn is_open(&self) -> bool {
        matches!(
            self,
            Self::PendingConfigure { .. } | Self::Mapped { .. } | Self::Repositioning { .. }
        )
    }

    /// True when the popup has been configured at least once and is not dismissing/dismissed.
    pub const fn is_mapped(&self) -> bool {
        matches!(self, Self::Mapped { .. } | Self::Repositioning { .. })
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
            | Self::Mapped { parent, .. }
            | Self::Repositioning { parent, .. }
            | Self::Dismissing { parent, .. } => Some(parent),
            Self::Closed | Self::Dismissed { .. } => None,
        }
    }

    /// Latest configured rectangle in parent-surface logical points, if mapped.
    pub const fn rect(&self) -> Option<PopupAnchorRect> {
        match *self {
            Self::Mapped { rect, .. } => Some(rect),
            Self::Repositioning { current_rect, .. } => Some(current_rect),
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
            | Self::Mapped { scale_factor, .. }
            | Self::Repositioning { scale_factor, .. } => Some(scale_factor),
            Self::Closed | Self::Dismissing { .. } | Self::Dismissed { .. } => None,
        }
    }

    /// True when this popup has an active explicit grab (`xdg_popup.grab`).
    pub const fn grab_attached(&self) -> bool {
        match *self {
            Self::PendingConfigure { grab_attached, .. }
            | Self::Mapped { grab_attached, .. }
            | Self::Repositioning { grab_attached, .. } => grab_attached,
            Self::Closed | Self::Dismissing { .. } | Self::Dismissed { .. } => false,
        }
    }

    /// True while this popup's own surface currently holds keyboard focus.
    pub const fn holds_keyboard_focus(&self) -> bool {
        match *self {
            Self::PendingConfigure { keyboard_focus_held, .. }
            | Self::Mapped { keyboard_focus_held, .. }
            | Self::Repositioning { keyboard_focus_held, .. } => keyboard_focus_held,
            Self::Closed | Self::Dismissing { .. } | Self::Dismissed { .. } => false,
        }
    }
}

/// Inputs driving [`step`].
#[derive(Clone, Debug, PartialEq)]
pub enum PopupEvent {
    /// Transition from `Closed` into `PendingConfigure` after native popup creation succeeded.
    Open {
        parent: PopupParent,
        requested: PopupPlacement,
        scale_factor: f32,
        grab_attached: bool,
        trigger_serial: Option<PopupSerial>,
        return_focus_on_dismiss: bool,
    },
    /// Compositor delivered `xdg_popup.configure` paired with `xdg_surface.configure(serial)`.
    Configured {
        rect: PopupAnchorRect,
        serial: u32,
        scale_factor: Option<f32>,
    },
    /// Application requested a live reposition with opaque `token` (`xdg_popup.reposition`).
    RepositionRequested {
        placement: PopupPlacement,
        token: u32,
    },
    /// Compositor acknowledged a reposition via `xdg_popup.repositioned(token)`.
    Repositioned {
        token: u32,
    },
    /// Compositor does not support `xdg_popup.reposition`; revert `Repositioning` back to `Mapped`.
    RepositionRejected,
    /// Parent window or popup output changed HiDPI scale factor.
    ScaleChanged {
        scale_factor: f32,
    },
    /// Popup's native surface gained or lost keyboard focus.
    KeyboardFocusChanged {
        focused: bool,
    },
    /// Dismissal requested with the count of currently live direct child popups.
    DismissRequested {
        reason: PopupDismissReason,
        live_children: usize,
    },
    /// Compositor delivered `xdg_popup.popup_done`, with the count of live direct child popups.
    CompositorPopupDone {
        live_children: usize,
    },
    /// One direct child popup completed native teardown.
    ChildDismissed,
    /// Native popup destruction (`xdg_popup` -> `xdg_surface` -> `wl_surface`) completed.
    NativeDestroyed,
}

/// Side effects emitted by [`step`] for [`PopupHost`](super::PopupHost) to execute.
#[derive(Clone, Debug, PartialEq)]
pub enum PopupEffect {
    /// Acknowledge `xdg_surface.configure(serial)`.
    AckConfigure { serial: u32 },
    /// Update `xdg_surface.set_window_geometry(0, 0, width, height)` for the configured size.
    CommitWindowGeometry { width: f32, height: f32 },
    /// Issue `xdg_popup.reposition(positioner, token)`.
    SendReposition { placement: PopupPlacement, token: u32 },
    /// Update `wl_surface.set_buffer_scale` after a scale change.
    UpdateBufferScale { scale_factor: f32 },
    /// Cascade dismissal to all live child popups before destroying this popup.
    CascadeDismissChildren { reason: PopupDismissReason },
    /// Destroy the native `xdg_popup`, `xdg_surface`, and `wl_surface` in protocol order.
    DestroyNativePopup,
    /// Notify observers that the popup mapped or reactively reconfigured.
    NotifyPlaced {
        rect: PopupAnchorRect,
        scale_factor: f32,
        configure_serial: u32,
    },
    /// Notify observers that a reposition token completed its configure cycle.
    NotifyRepositioned {
        token: u32,
        rect: PopupAnchorRect,
        scale_factor: f32,
        configure_serial: u32,
    },
    /// Notify observers that the popup reached [`PopupState::Dismissed`].
    NotifyDismissed { reason: PopupDismissReason },
    /// Mark a trigger serial rejected/stale after an immediate pre-configure `popup_done`.
    InvalidateSerial { serial: PopupSerial },
    /// Restore keyboard focus to the parent window after dismissal completes.
    RestoreParentKeyboardFocus,
}

/// Advances a single popup's [`PopupState`] on `event` and returns effects to execute.
pub fn step(state: &mut PopupState, event: PopupEvent) -> PopupEffects {
    match event {
        PopupEvent::Open {
            parent,
            requested,
            scale_factor,
            grab_attached,
            trigger_serial,
            return_focus_on_dismiss,
        } => {
            if !matches!(*state, PopupState::Closed) {
                return Effects::none();
            }
            *state = PopupState::PendingConfigure {
                parent,
                requested,
                scale_factor: sanitize_scale_factor(scale_factor),
                grab_attached,
                trigger_serial,
                return_focus_on_dismiss,
                keyboard_focus_held: false,
            };
            Effects::none()
        }

        PopupEvent::Configured { rect, serial, scale_factor } => {
            if !rect.is_valid() {
                return Effects::none();
            }
            let sanitized_rect = PopupAnchorRect::new(
                rect.x(),
                rect.y(),
                rect.width().max(1.0),
                rect.height().max(1.0),
            );
            match state.clone() {
                PopupState::PendingConfigure {
                    parent,
                    scale_factor: cur_scale,
                    grab_attached,
                    return_focus_on_dismiss,
                    keyboard_focus_held,
                    ..
                } => {
                    let scale = scale_factor.map_or(cur_scale, sanitize_scale_factor);
                    *state = PopupState::Mapped {
                        parent,
                        rect: sanitized_rect,
                        scale_factor: scale,
                        configure_serial: serial,
                        grab_attached,
                        return_focus_on_dismiss,
                        keyboard_focus_held,
                    };
                    let mut effects = Effects::two(
                        PopupEffect::AckConfigure { serial },
                        PopupEffect::CommitWindowGeometry {
                            width: sanitized_rect.width(),
                            height: sanitized_rect.height(),
                        },
                    );
                    effects.push(PopupEffect::NotifyPlaced {
                        rect: sanitized_rect,
                        scale_factor: scale,
                        configure_serial: serial,
                    });
                    effects
                }
                PopupState::Mapped {
                    parent,
                    scale_factor: cur_scale,
                    grab_attached,
                    return_focus_on_dismiss,
                    keyboard_focus_held,
                    ..
                } => {
                    let scale = scale_factor.map_or(cur_scale, sanitize_scale_factor);
                    *state = PopupState::Mapped {
                        parent,
                        rect: sanitized_rect,
                        scale_factor: scale,
                        configure_serial: serial,
                        grab_attached,
                        return_focus_on_dismiss,
                        keyboard_focus_held,
                    };
                    let mut effects = Effects::two(
                        PopupEffect::AckConfigure { serial },
                        PopupEffect::CommitWindowGeometry {
                            width: sanitized_rect.width(),
                            height: sanitized_rect.height(),
                        },
                    );
                    effects.push(PopupEffect::NotifyPlaced {
                        rect: sanitized_rect,
                        scale_factor: scale,
                        configure_serial: serial,
                    });
                    effects
                }
                PopupState::Repositioning {
                    parent,
                    token,
                    scale_factor: cur_scale,
                    grab_attached,
                    return_focus_on_dismiss,
                    keyboard_focus_held,
                    phase,
                    ..
                } => {
                    let scale = scale_factor.map_or(cur_scale, sanitize_scale_factor);
                    if phase == RepositionPhase::TokenAcked {
                        *state = PopupState::Mapped {
                            parent,
                            rect: sanitized_rect,
                            scale_factor: scale,
                            configure_serial: serial,
                            grab_attached,
                            return_focus_on_dismiss,
                            keyboard_focus_held,
                        };
                        let mut effects = Effects::two(
                            PopupEffect::AckConfigure { serial },
                            PopupEffect::CommitWindowGeometry {
                                width: sanitized_rect.width(),
                                height: sanitized_rect.height(),
                            },
                        );
                        effects.push(PopupEffect::NotifyRepositioned {
                            token,
                            rect: sanitized_rect,
                            scale_factor: scale,
                            configure_serial: serial,
                        });
                        effects
                    } else {
                        // A reactive configure arrived before `repositioned(token)`: stay in
                        // `Repositioning` while updating the current rect and acking the serial.
                        if let PopupState::Repositioning {
                            current_rect,
                            scale_factor: slot_scale,
                            last_configure_serial,
                            ..
                        } = state
                        {
                            *current_rect = sanitized_rect;
                            *slot_scale = scale;
                            *last_configure_serial = serial;
                        }
                        let mut effects = Effects::two(
                            PopupEffect::AckConfigure { serial },
                            PopupEffect::CommitWindowGeometry {
                                width: sanitized_rect.width(),
                                height: sanitized_rect.height(),
                            },
                        );
                        effects.push(PopupEffect::NotifyPlaced {
                            rect: sanitized_rect,
                            scale_factor: scale,
                            configure_serial: serial,
                        });
                        effects
                    }
                }
                PopupState::Closed | PopupState::Dismissing { .. } | PopupState::Dismissed { .. } => {
                    Effects::none()
                }
            }
        }

        PopupEvent::RepositionRequested { placement, token } => {
            if !placement.is_valid() {
                return Effects::none();
            }
            match state.clone() {
                PopupState::Mapped {
                    parent,
                    rect,
                    scale_factor,
                    configure_serial,
                    grab_attached,
                    return_focus_on_dismiss,
                    keyboard_focus_held,
                } => {
                    *state = PopupState::Repositioning {
                        parent,
                        current_rect: rect,
                        requested: placement,
                        token,
                        scale_factor,
                        last_configure_serial: configure_serial,
                        grab_attached,
                        return_focus_on_dismiss,
                        keyboard_focus_held,
                        phase: RepositionPhase::AwaitingToken,
                    };
                    Effects::one(PopupEffect::SendReposition { placement, token })
                }
                PopupState::Repositioning {
                    parent,
                    current_rect,
                    scale_factor,
                    last_configure_serial,
                    grab_attached,
                    return_focus_on_dismiss,
                    keyboard_focus_held,
                    ..
                } => {
                    // Per `xdg_popup.reposition`, a newer reposition supersedes an in-flight one.
                    *state = PopupState::Repositioning {
                        parent,
                        current_rect,
                        requested: placement,
                        token,
                        scale_factor,
                        last_configure_serial,
                        grab_attached,
                        return_focus_on_dismiss,
                        keyboard_focus_held,
                        phase: RepositionPhase::AwaitingToken,
                    };
                    Effects::one(PopupEffect::SendReposition { placement, token })
                }
                PopupState::Closed
                | PopupState::PendingConfigure { .. }
                | PopupState::Dismissing { .. }
                | PopupState::Dismissed { .. } => Effects::none(),
            }
        }

        PopupEvent::Repositioned { token } => {
            if let PopupState::Repositioning { token: expected, phase, .. } = state
                && *expected == token
            {
                *phase = RepositionPhase::TokenAcked;
            }
            Effects::none()
        }

        PopupEvent::RepositionRejected => {
            if let PopupState::Repositioning {
                parent,
                current_rect,
                scale_factor,
                last_configure_serial,
                grab_attached,
                return_focus_on_dismiss,
                keyboard_focus_held,
                ..
            } = state.clone()
            {
                *state = PopupState::Mapped {
                    parent,
                    rect: current_rect,
                    scale_factor,
                    configure_serial: last_configure_serial,
                    grab_attached,
                    return_focus_on_dismiss,
                    keyboard_focus_held,
                };
            }
            Effects::none()
        }

        PopupEvent::ScaleChanged { scale_factor } => {
            let scale = sanitize_scale_factor(scale_factor);
            match state {
                PopupState::PendingConfigure { scale_factor: cur, .. }
                | PopupState::Mapped { scale_factor: cur, .. }
                | PopupState::Repositioning { scale_factor: cur, .. } => {
                    if (*cur - scale).abs() <= f32::EPSILON {
                        Effects::none()
                    } else {
                        *cur = scale;
                        Effects::one(PopupEffect::UpdateBufferScale { scale_factor: scale })
                    }
                }
                PopupState::Closed | PopupState::Dismissing { .. } | PopupState::Dismissed { .. } => {
                    Effects::none()
                }
            }
        }

        PopupEvent::KeyboardFocusChanged { focused } => {
            match state {
                PopupState::PendingConfigure { keyboard_focus_held, .. }
                | PopupState::Mapped { keyboard_focus_held, .. }
                | PopupState::Repositioning { keyboard_focus_held, .. } => {
                    *keyboard_focus_held = focused;
                }
                PopupState::Closed | PopupState::Dismissing { .. } | PopupState::Dismissed { .. } => {}
            }
            Effects::none()
        }

        PopupEvent::DismissRequested { reason, live_children } => {
            begin_dismiss(state, reason, live_children, None)
        }

        PopupEvent::CompositorPopupDone { live_children } => match state.clone() {
            PopupState::PendingConfigure { grab_attached: true, trigger_serial, .. } => {
                begin_dismiss(
                    state,
                    PopupDismissReason::GrabRejected,
                    live_children,
                    trigger_serial,
                )
            }
            PopupState::PendingConfigure { .. }
            | PopupState::Mapped { .. }
            | PopupState::Repositioning { .. } => {
                begin_dismiss(state, PopupDismissReason::CompositorDone, live_children, None)
            }
            PopupState::Closed | PopupState::Dismissing { .. } | PopupState::Dismissed { .. } => {
                Effects::none()
            }
        },

        PopupEvent::ChildDismissed => {
            if let PopupState::Dismissing { phase, .. } = state
                && let DismissPhase::AwaitingChildren { remaining } = *phase
            {
                let next = remaining.saturating_sub(1);
                if next == 0 {
                    *phase = DismissPhase::DestroyingNative;
                    return Effects::one(PopupEffect::DestroyNativePopup);
                }
                *phase = DismissPhase::AwaitingChildren { remaining: next };
            }
            Effects::none()
        }

        PopupEvent::NativeDestroyed => {
            let PopupState::Dismissing {
                parent,
                reason,
                restore_parent_focus,
                phase: DismissPhase::DestroyingNative,
            } = *state
            else {
                return Effects::none();
            };
            *state = PopupState::Dismissed { reason };
            if restore_parent_focus && parent == PopupParent::RootWindow {
                Effects::two(
                    PopupEffect::NotifyDismissed { reason },
                    PopupEffect::RestoreParentKeyboardFocus,
                )
            } else {
                Effects::one(PopupEffect::NotifyDismissed { reason })
            }
        }
    }
}

fn begin_dismiss(
    state: &mut PopupState,
    reason: PopupDismissReason,
    live_children: usize,
    rejected_serial: Option<PopupSerial>,
) -> PopupEffects {
    let (parent, return_focus, held_focus, grab_attached) = match *state {
        PopupState::PendingConfigure {
            parent,
            return_focus_on_dismiss,
            keyboard_focus_held,
            grab_attached,
            ..
        }
        | PopupState::Mapped {
            parent,
            return_focus_on_dismiss,
            keyboard_focus_held,
            grab_attached,
            ..
        }
        | PopupState::Repositioning {
            parent,
            return_focus_on_dismiss,
            keyboard_focus_held,
            grab_attached,
            ..
        } => (parent, return_focus_on_dismiss, keyboard_focus_held, grab_attached),
        PopupState::Closed | PopupState::Dismissing { .. } | PopupState::Dismissed { .. } => {
            return Effects::none();
        }
    };

    let restore_parent_focus =
        return_focus && (held_focus || grab_attached) && reason.should_restore_parent_focus();
    let phase = if live_children > 0 {
        DismissPhase::AwaitingChildren { remaining: live_children }
    } else {
        DismissPhase::DestroyingNative
    };
    *state = PopupState::Dismissing {
        parent,
        reason,
        restore_parent_focus,
        phase,
    };

    let mut effects = Effects::none();
    if let Some(serial) = rejected_serial {
        effects.push(PopupEffect::InvalidateSerial { serial });
    }
    if live_children > 0 {
        effects.push(PopupEffect::CascadeDismissChildren {
            reason: PopupDismissReason::ParentPopupDismissed,
        });
    } else {
        effects.push(PopupEffect::DestroyNativePopup);
    }
    effects
}

/// Outcome of validating a [`PopupSerial`] against [`SerialTracker`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SerialValidation {
    /// Serial matches the active parent generation and has not been invalidated or rejected.
    Valid,
    /// Serial is from an older generation, a removed seat, or was rejected by the compositor.
    Stale,
}

/// Bounded per-host input serial freshness tracker.
///
/// Tracks the parent window's monotonic focus generation, the latest observed serial, and a small
/// bounded queue of compositor-rejected `(seat, serial)` pairs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SerialTracker {
    generation: u64,
    latest: Option<PopupSerial>,
    rejected: VecDeque<(u32, u32)>,
}

impl SerialTracker {
    /// Creates an empty serial tracker starting at generation `1`.
    pub fn new() -> Self {
        Self {
            generation: 1,
            latest: None,
            rejected: VecDeque::new(),
        }
    }

    /// Current parent focus/input generation.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Records a newly captured input serial in the current generation and returns it.
    pub fn record(&mut self, seat: u32, serial: u32, kind: PopupInputKind) -> PopupSerial {
        if self.generation == 0 {
            self.generation = 1;
        }
        // If a compositor wrapped a 32-bit serial and emitted it freshly, clear an old rejection.
        self.rejected.retain(|&pair| pair != (seat, serial));
        let entry = PopupSerial::new(seat, serial, self.generation, kind);
        self.latest = Some(entry);
        entry
    }

    /// Returns the latest non-rejected serial from the current generation, if any.
    pub fn latest(&self) -> Option<PopupSerial> {
        let entry = self.latest?;
        (self.validate(entry) == SerialValidation::Valid).then_some(entry)
    }

    /// Validates whether `candidate` is still fresh for `xdg_popup.grab`.
    pub fn validate(&self, candidate: PopupSerial) -> SerialValidation {
        if self.generation == 0 || candidate.generation() != self.generation {
            return SerialValidation::Stale;
        }
        if self.rejected.contains(&(candidate.seat(), candidate.serial())) {
            return SerialValidation::Stale;
        }
        SerialValidation::Valid
    }

    /// Marks `(serial.seat(), serial.serial())` rejected after an immediate pre-configure
    /// `popup_done` from the compositor.
    pub fn reject(&mut self, serial: PopupSerial) {
        let pair = (serial.seat(), serial.serial());
        if !self.rejected.contains(&pair) {
            if self.rejected.len() >= MAX_REJECTED_SERIALS {
                let _ = self.rejected.pop_front();
            }
            self.rejected.push_back(pair);
        }
        if self.latest.is_some_and(|cur| (cur.seat(), cur.serial()) == pair) {
            self.latest = None;
        }
    }

    /// Invalidates all previously captured serials by advancing the focus generation (for example
    /// on parent deactivation, surface destruction, or focus loss).
    pub fn invalidate_all(&mut self) {
        self.generation = self.generation.wrapping_add(1).max(1);
        self.latest = None;
    }

    /// Fail-closed invalidation on `wl_seat` removal: clears any latest serial from `seat` and
    /// advances the generation so caller-held serials referencing the removed seat are rejected.
    pub fn invalidate_seat(&mut self, seat: u32) {
        if self.latest.is_some_and(|cur| cur.seat() == seat) {
            self.latest = None;
        }
        self.generation = self.generation.wrapping_add(1).max(1);
    }
}