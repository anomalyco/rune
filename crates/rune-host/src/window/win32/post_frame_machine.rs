//! Pure state machine governing Windows post-first-frame chores (`on_ready`, startup OS hooks,
//! IME pre-warm, background GPU handover, deferred accessibility, and idle text preparation).
//!
//! When the window is idle (no frame scheduled within [`NEAR_FRAME_HORIZON`]), pieces drain one
//! per `about_to_wait` turn with `ControlFlow::Poll` (`poll_again = true`). When another frame is
//! already scheduled soon, at most one piece runs between frames so individual OS hooks cannot
//! stack back-to-back into a multi-frame stall; the next piece waits until [`Chores::note_frame_turn`]
//! unlocks the next frame's slot or animation settles.

#![forbid(unsafe_code)]

use core::time::Duration;

/// Horizon within which a scheduled frame counts as an active animation cadence (~40 Hz and up,
/// comfortably above 60 Hz's 16.67 ms interval and well below 500 ms caret blinks or rest timers).
#[doc(hidden)] pub const NEAR_FRAME_HORIZON: Duration = Duration::from_millis(25);

/// Maximum consecutive turns a ready chore defers strictly for `draw_due_now` before running
/// anyway so continuous unpaced redraws (`vsync = false` / `SettlePaceAction::ImmediateRedraw`)
/// cannot starve startup hooks indefinitely. Actual queued user input (`input_waiting`) still
/// takes priority on every turn.
#[doc(hidden)] pub const MAX_CONSECUTIVE_DRAW_DEFERRALS: u8 = 1;

/// Individual Windows startup hooks installed across separate post-frame turns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum HookStep {
    DropTarget,
    DirectManipulation,
    SessionLock,
    InputPane,
}

/// Lifecycle phase of the window's own one-shot post-first-frame chores.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum ChorePhase {
    #[default]
    Done,
    Ready,
    Hooks(HookStep),
    Ime,
}

/// State of deferred Windows post-frame chores for a single `Host`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct Chores {
    #[doc(hidden)] pub phase: ChorePhase,
    #[doc(hidden)] pub yielded_for_frame: bool,
    #[doc(hidden)] pub draw_skips: u8,
}

impl Chores {
    /// Arms the startup chore sequence (`Ready -> Hooks -> Ime -> Done`) after Frame 1 completes.
    #[inline]
    #[doc(hidden)] pub const fn ready() -> Self {
        Self {
            phase: ChorePhase::Ready,
            yielded_for_frame: false,
            draw_skips: 0,
        }
    }

    /// Whether all one-shot startup phases (`Ready`, `Hooks`, `Ime`) have completed.
    #[inline]
    #[doc(hidden)] pub const fn is_done(&self) -> bool {
        matches!(self.phase, ChorePhase::Done)
    }

    /// Unlocks the next single-piece chore slot once a draw or due poll deadline has executed.
    ///
    /// Leaves `draw_skips` intact so continuous unpaced frames that immediately queue another
    /// redraw still reach [`MAX_CONSECUTIVE_DRAW_DEFERRALS`] and make forward progress.
    #[inline]
    #[doc(hidden)] pub fn note_frame_turn(&mut self) {
        self.yielded_for_frame = false;
    }

    /// Selects at most one owed piece for the current `about_to_wait` turn.
    ///
    /// When [`PostFrameStep::piece`] is `Some(_)`, the caller runs that piece and then calls
    /// [`Self::finish_turn`] with freshly sampled `(still_owed, next_frame_scheduled)` to decide
    /// whether the event loop should keep polling.
    #[doc(hidden)] pub fn step(&mut self, inputs: PostFrameInputs) -> PostFrameStep {
        let owed = !self.is_done() || inputs.gpu_owed || inputs.a11y_owed || inputs.text_idle_owed;
        if !owed {
            self.yielded_for_frame = false;
            self.draw_skips = 0;
            return PostFrameStep {
                piece: None,
                poll_again: false,
            };
        }
        if !inputs.draw_due_now {
            self.draw_skips = 0;
        }
        // Keep `yielded_for_frame` latched across mid-gap wakes (including `input_waiting` and
        // `draw_due_now`) until `note_frame_turn()` runs or no armed frame remains scheduled.
        if self.yielded_for_frame && inputs.next_frame_scheduled {
            return PostFrameStep {
                piece: None,
                poll_again: false,
            };
        }
        if inputs.input_waiting {
            return PostFrameStep {
                piece: None,
                poll_again: true,
            };
        }
        if inputs.draw_due_now && self.draw_skips < MAX_CONSECUTIVE_DRAW_DEFERRALS {
            self.draw_skips += 1;
            return PostFrameStep {
                piece: None,
                poll_again: true,
            };
        }
        self.yielded_for_frame = false;
        self.draw_skips = 0;
        if inputs.gpu_owed {
            return PostFrameStep {
                piece: Some(PostFramePiece::GpuStart),
                poll_again: false,
            };
        }
        let piece = match self.phase {
            ChorePhase::Ready => {
                self.phase = ChorePhase::Hooks(HookStep::DropTarget);
                PostFramePiece::Ready
            }
            ChorePhase::Hooks(HookStep::DropTarget) => {
                self.phase = ChorePhase::Hooks(HookStep::DirectManipulation);
                PostFramePiece::Hook(HookStep::DropTarget)
            }
            ChorePhase::Hooks(HookStep::DirectManipulation) => {
                self.phase = ChorePhase::Hooks(HookStep::SessionLock);
                PostFramePiece::Hook(HookStep::DirectManipulation)
            }
            ChorePhase::Hooks(HookStep::SessionLock) => {
                self.phase = ChorePhase::Hooks(HookStep::InputPane);
                PostFramePiece::Hook(HookStep::SessionLock)
            }
            ChorePhase::Hooks(HookStep::InputPane) => {
                self.phase = ChorePhase::Ime;
                PostFramePiece::Hook(HookStep::InputPane)
            }
            ChorePhase::Ime => {
                self.phase = ChorePhase::Done;
                PostFramePiece::Ime
            }
            ChorePhase::Done if inputs.a11y_owed => PostFramePiece::A11y,
            ChorePhase::Done => PostFramePiece::TextIdle,
        };
        PostFrameStep {
            piece: Some(piece),
            poll_again: false,
        }
    }

    /// Updates the yield latch after a turn finishes and returns `true` when the event loop should
    /// request `ControlFlow::Poll` for the next owed piece.
    #[inline]
    #[doc(hidden)] pub fn finish_turn(&mut self, still_owed: bool, next_frame_scheduled: bool) -> bool {
        if !still_owed {
            self.yielded_for_frame = false;
            self.draw_skips = 0;
            false
        } else if next_frame_scheduled {
            self.yielded_for_frame = true;
            false
        } else {
            self.yielded_for_frame = false;
            true
        }
    }
}

/// Host signals sampled at the start of `Host::post_frame_turn`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct PostFrameInputs {
    #[doc(hidden)] pub gpu_owed: bool,
    #[doc(hidden)] pub a11y_owed: bool,
    #[doc(hidden)] pub text_idle_owed: bool,
    #[doc(hidden)] pub input_waiting: bool,
    #[doc(hidden)] pub draw_due_now: bool,
    #[doc(hidden)] pub next_frame_scheduled: bool,
}

/// The single piece of post-frame work selected by [`Chores::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PostFramePiece {
    GpuStart,
    Ready,
    Hook(HookStep),
    Ime,
    A11y,
    TextIdle,
}

/// Outcome of one [`Chores::step`] call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PostFrameStep {
    #[doc(hidden)] pub piece: Option<PostFramePiece>,
    #[doc(hidden)] pub poll_again: bool,
}
