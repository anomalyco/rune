//! Pure drag-session state machine for the Win32 OLE drop target (`drop_target.rs`).
//!
//! Replaces flat per-drag fields on `Dest` with an explicit `SessionState::Idle | Active` enum
//! fenced by a monotonic `Attempt` token (`rune_core::machine::Attempt`). Because Win32 OLE
//! targets live in a Single-Threaded Apartment (STA), outbound COM calls (`IDataObject::GetData`,
//! `IDataObject::SetData`, `CoCreateInstance`, `IDropTargetHelper::*`) can pump a modal message
//! loop and re-enter `DragEnter`, `DragOver`, `DragLeave`, `Drop`, `set_feedback`, or window
//! teardown before returning. Every post-COM continuation passes its `Attempt` back into this
//! machine so stale or superseded continuations cannot mutate an idle or newer session.

use rune_core::machine::{Attempt, Seq};

use rune_transfer::drag_out::{DragOperation, DragOperations};
use crate::el::{DropDescription, DropFeedback};

/// Win32 OLE `DROPEFFECT_*` bit values (`oleidl.h`). Checked against the `windows` crate's
/// constants in `drop_target.rs` on Windows builds.
#[doc(hidden)] pub const EFFECT_NONE: u32 = 0;
#[doc(hidden)] pub const EFFECT_COPY: u32 = 1;
#[doc(hidden)] pub const EFFECT_MOVE: u32 = 2;
#[doc(hidden)] pub const EFFECT_LINK: u32 = 4;

/// Coalescing key for stationary `DragOver` callbacks.
#[doc(hidden)] pub type MoveKey = ((f32, f32), crate::Mods, DragOperations);

/// Active OLE drag session for one registered window.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct Session<D> {
    /// Monotonic generation token fencing post-COM continuations for this drag.
    #[doc(hidden)] pub attempt: Attempt,
    /// `true` while `helper.DragEnter` succeeded for this `attempt` and neither `DragLeave` nor
    /// `Drop` has ended the session.
    #[doc(hidden)] pub helper_active: bool,
    /// Data object retained from `DragEnter` so `set_feedback`, `DragOver`, `DragLeave`, `Drop`,
    /// and consecutive `DragEnter` cleanup can update or clear `CFSTR_DROPDESCRIPTION`.
    #[doc(hidden)] pub data: Option<D>,
    /// The drag over this window carries files, so it may drop them.
    #[doc(hidden)] pub files: bool,
    /// Latest screen point seen in `DragEnter` / `DragOver`.
    #[doc(hidden)] pub last_pt: (i32, i32),
    /// Latest allowed `DROPEFFECT` bitmask passed by OLE on entry.
    #[doc(hidden)] pub last_allowed: u32,
    /// Latest `DROPEFFECT` bitmask reported to OLE and `IDropTargetHelper`.
    #[doc(hidden)] pub last_effect: u32,
    /// Latest `(at, mods, allowed)` forwarded to the host, to coalesce stationary `DragOver`s.
    #[doc(hidden)] pub last_pushed: Option<MoveKey>,
    /// Latest `DropFeedback` pushed from the Rune frame via `set_feedback`.
    #[doc(hidden)] pub feedback: Option<DropFeedback>,
    /// Whether this target wrote `CFSTR_DROPDESCRIPTION` on `data` during this session.
    #[doc(hidden)] pub wrote_description: bool,
    /// The `DropDescription` last written to `data`.
    #[doc(hidden)] pub applied_description: Option<DropDescription>,
}

/// Explicit drag-session phase for one window's OLE drop target.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum SessionState<D> {
    #[default]
    Idle,
    Active(Session<D>),
}

/// Cleanup payload extracted when an active drag session ends (`DragLeave`, `Drop`, window
/// teardown, or a consecutive `DragEnter` arriving without a preceding `DragLeave`).
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct EndedSession<D> {
    #[doc(hidden)] pub files: bool,
    #[doc(hidden)] pub helper_active: bool,
    #[doc(hidden)] pub data: Option<D>,
    #[doc(hidden)] pub feedback: Option<DropFeedback>,
    #[doc(hidden)] pub wrote_description: bool,
}

/// Parameters installed when `DragEnter` commits a new active session.
#[doc(hidden)] pub struct EnterInput<D> {
    #[doc(hidden)] pub attempt: Attempt,
    #[doc(hidden)] pub data: Option<D>,
    #[doc(hidden)] pub files: bool,
    #[doc(hidden)] pub pt: (i32, i32),
    #[doc(hidden)] pub allowed: u32,
    #[doc(hidden)] pub chosen: u32,
    #[doc(hidden)] pub pushed: Option<MoveKey>,
}

/// Post-COM outcome after `IDropTargetHelper::DragEnter` returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum HelperEnterPost {
    /// `helper.DragEnter` failed; nothing to record or undo.
    Failed,
    /// Session is still active with matching `attempt`; `helper_active` is now `true`.
    Activated,
    /// Session ended (`Idle`) while `helper.DragEnter` was in flight; caller must call
    /// `helper.DragLeave()` so the shell drag image does not leak.
    OrphanedLeaveHelper,
    /// A newer `DragEnter` replaced this session while `helper.DragEnter` was in flight;
    /// caller must not mutate the newer session or call `helper.DragLeave()`.
    Superseded,
}

/// Plan returned by `begin_over` before outbound COM calls run.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct OverPlan<D> {
    #[doc(hidden)] pub attempt: Attempt,
    #[doc(hidden)] pub files: bool,
    #[doc(hidden)] pub chosen: u32,
    #[doc(hidden)] pub helper_active: bool,
    #[doc(hidden)] pub data: Option<D>,
    #[doc(hidden)] pub desired: Option<DropDescription>,
    #[doc(hidden)] pub desc_changed: bool,
}

/// Plan returned by `set_feedback` before outbound COM calls run.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct FeedbackPlan<D> {
    #[doc(hidden)] pub attempt: Attempt,
    #[doc(hidden)] pub data: Option<D>,
    #[doc(hidden)] pub last_pt: (i32, i32),
    #[doc(hidden)] pub new_effect: u32,
    #[doc(hidden)] pub desired: Option<DropDescription>,
    #[doc(hidden)] pub desc_changed: bool,
}

/// Post-COM outcome after `IDataObject::SetData` for `CFSTR_DROPDESCRIPTION` returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DescriptionPost {
    Applied,
    Cleared,
    Failed,
    /// The session ended or was superseded while `SetData` was writing a description; caller
    /// should clear `CFSTR_DROPDESCRIPTION` on the stale data object.
    StaleUndo,
    /// The session ended or was superseded while clearing or after a failed write; ignore.
    StaleIgnored,
}

/// Monotonically fenced drag-session state machine for one HWND.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct SessionMachine<D> {
    #[doc(hidden)] pub seq: Seq,
    #[doc(hidden)] pub state: SessionState<D>,
}

impl<D> Default for SessionMachine<D> {
    fn default() -> Self {
        Self { seq: Seq::default(), state: SessionState::Idle }
    }
}

impl<D> SessionMachine<D> {
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn state(&self) -> &SessionState<D> {
        &self.state
    }

    /// Starts a new `DragEnter` attempt, bumping the fence sequence and extracting any prior
    /// active session that lacked a preceding `DragLeave` so the caller can clean up its
    /// description, `IDropTargetHelper`, and host hover state before starting the new drag.
    #[doc(hidden)] pub fn begin_enter(&mut self) -> (Attempt, Option<EndedSession<D>>) {
        let attempt = self.seq.next();
        let prior = self.take_active();
        (attempt, prior)
    }

    /// Installs the active session for `input.attempt` only if no re-entrant `DragEnter`,
    /// `DragLeave`, or `Drop` superseded it during prior cleanup, `GetData`, or `CoCreateInstance`.
    #[doc(hidden)] pub fn commit_enter(&mut self, input: EnterInput<D>) -> bool {
        if self.seq.current() != input.attempt || !matches!(self.state, SessionState::Idle) {
            return false;
        }
        self.state = SessionState::Active(Session {
            attempt: input.attempt,
            helper_active: false,
            data: input.data,
            files: input.files,
            last_pt: input.pt,
            last_allowed: input.allowed,
            last_effect: input.chosen,
            last_pushed: input.pushed,
            feedback: None,
            wrote_description: false,
            applied_description: None,
        });
        true
    }

    /// Reconciles the result of `IDropTargetHelper::DragEnter` against the current session.
    #[doc(hidden)] pub fn finish_helper_enter(&mut self, attempt: Attempt, ok: bool) -> HelperEnterPost {
        if !ok {
            return HelperEnterPost::Failed;
        }
        match &mut self.state {
            SessionState::Active(s) if s.attempt == attempt => {
                s.helper_active = true;
                HelperEnterPost::Activated
            }
            SessionState::Idle => HelperEnterPost::OrphanedLeaveHelper,
            SessionState::Active(_) => HelperEnterPost::Superseded,
        }
    }

    /// Updates pointer/effect state for `DragOver` and returns the COM actions to perform outside
    /// the `DESTS` borrow. Returns `None` when `Idle`.
    #[doc(hidden)] pub fn begin_over(&mut self, pt: (i32, i32), allowed: u32) -> Option<OverPlan<D>>
    where
        D: Clone,
    {
        let SessionState::Active(s) = &mut self.state else { return None };
        let chosen = resolve_effect_bits(s.files, allowed, s.feedback.as_ref());
        s.last_pt = pt;
        s.last_allowed = allowed;
        s.last_effect = chosen;
        let desired = if s.files {
            s.feedback.as_ref().and_then(|f| f.drop_description()).cloned()
        } else {
            None
        };
        let desc_changed = desired != s.applied_description && (desired.is_some() || s.wrote_description);
        Some(OverPlan {
            attempt: s.attempt,
            files: s.files,
            chosen,
            helper_active: s.helper_active,
            data: s.data.clone(),
            desired,
            desc_changed,
        })
    }

    /// Records new runtime `DropFeedback` on an active session and returns the immediate COM
    /// description/helper updates when `helper_active` is true and either description or effect
    /// changed.
    #[doc(hidden)] pub fn set_feedback(&mut self, feedback: Option<DropFeedback>) -> Option<FeedbackPlan<D>>
    where
        D: Clone,
    {
        let SessionState::Active(s) = &mut self.state else { return None };
        s.feedback = feedback;
        if !s.helper_active {
            return None;
        }
        let new_effect = resolve_effect_bits(s.files, s.last_allowed, s.feedback.as_ref());
        let desired = if s.files {
            s.feedback.as_ref().and_then(|f| f.drop_description()).cloned()
        } else {
            None
        };
        let desc_changed = desired != s.applied_description && (desired.is_some() || s.wrote_description);
        let effect_changed = new_effect != s.last_effect;
        if !desc_changed && !effect_changed {
            return None;
        }
        s.last_effect = new_effect;
        Some(FeedbackPlan {
            attempt: s.attempt,
            data: s.data.clone(),
            last_pt: s.last_pt,
            new_effect,
            desired,
            desc_changed,
        })
    }

    /// Reconciles the result of `IDataObject::SetData(CFSTR_DROPDESCRIPTION)` against `attempt`.
    #[doc(hidden)] pub fn finish_description(
        &mut self,
        attempt: Attempt,
        desired: Option<&DropDescription>,
        ok: bool,
    ) -> DescriptionPost {
        match &mut self.state {
            SessionState::Active(s) if s.attempt == attempt => match desired {
                Some(desc) if ok => {
                    s.wrote_description = true;
                    s.applied_description = Some(desc.clone());
                    DescriptionPost::Applied
                }
                None => {
                    s.wrote_description = false;
                    s.applied_description = None;
                    DescriptionPost::Cleared
                }
                Some(_) => DescriptionPost::Failed,
            },
            _ => {
                if ok && desired.is_some() {
                    DescriptionPost::StaleUndo
                } else {
                    DescriptionPost::StaleIgnored
                }
            }
        }
    }

    /// Fenced post-COM check before calling `IDropTargetHelper::DragOver`: returns the latest
    /// `(point, effect)` only while `attempt` is still active with `helper_active == true`.
    #[doc(hidden)] pub fn helper_over_target(&self, attempt: Attempt) -> Option<((i32, i32), u32)> {
        match &self.state {
            SessionState::Active(s) if s.attempt == attempt && s.helper_active => {
                Some((s.last_pt, s.last_effect))
            }
            _ => None,
        }
    }

    /// Fenced post-COM check before emitting `FileStep::MoveWith`: updates `last_pushed` and
    /// returns `true` only when `attempt` is still active, carries files, and `key` differs from
    /// the last pushed move.
    #[doc(hidden)] pub fn commit_over_move(&mut self, attempt: Attempt, key: MoveKey) -> bool {
        match &mut self.state {
            SessionState::Active(s) if s.attempt == attempt && s.files => {
                if s.last_pushed == Some(key) {
                    return false;
                }
                s.last_pushed = Some(key);
                true
            }
            _ => false,
        }
    }

    /// Ends the active session (if any) on `DragLeave` or `Drop`, advancing the sequence so any
    /// in-flight continuation from an earlier attempt is rejected.
    #[doc(hidden)] pub fn end_session(&mut self) -> Option<EndedSession<D>> {
        let _ = self.seq.next();
        self.take_active()
    }

    /// Test helper for setting `files` on a synthetic session without running full COM `DragEnter`.
    #[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
    #[doc(hidden)] pub fn set_files_for_test(&mut self, files: bool) {
        match (&mut self.state, files) {
            (SessionState::Active(s), true) => s.files = true,
            (SessionState::Active(_), false) => {
                let _ = self.end_session();
            }
            (SessionState::Idle, true) => {
                let attempt = self.seq.next();
                self.state = SessionState::Active(Session {
                    attempt,
                    helper_active: false,
                    data: None,
                    files: true,
                    last_pt: (0, 0),
                    last_allowed: EFFECT_NONE,
                    last_effect: EFFECT_NONE,
                    last_pushed: None,
                    feedback: None,
                    wrote_description: false,
                    applied_description: None,
                });
            }
            (SessionState::Idle, false) => {}
        }
    }

    fn take_active(&mut self) -> Option<EndedSession<D>> {
        match std::mem::replace(&mut self.state, SessionState::Idle) {
            SessionState::Idle => None,
            SessionState::Active(s) => Some(EndedSession {
                files: s.files,
                helper_active: s.helper_active,
                data: s.data,
                feedback: s.feedback,
                wrote_description: s.wrote_description,
            }),
        }
    }
}

#[doc(hidden)] pub fn effect_bits_for_operation(op: Option<DragOperation>, allowed: u32) -> u32 {
    let want = match op {
        Some(DragOperation::Copy) => EFFECT_COPY,
        Some(DragOperation::Move) => EFFECT_MOVE,
        Some(DragOperation::Link) => EFFECT_LINK,
        Some(DragOperation::Ask) | None => EFFECT_NONE,
        Some(_) => EFFECT_NONE,
    };
    want & allowed
}

/// Resolves the OLE `DROPEFFECT` bitmask to return to the source and pass to `IDropTargetHelper`:
/// - No files (or muted drag): always `EFFECT_NONE`.
/// - Evaluated `feedback`: its operation intersected with `allowed`.
/// - Before the first hover frame evaluates (`feedback == None`): copy-only default intersected
///   with `allowed` so existing copy-only targets keep unchanged defaults.
#[doc(hidden)] pub fn resolve_effect_bits(
    has_files: bool,
    allowed: u32,
    feedback: Option<&DropFeedback>,
) -> u32 {
    if !has_files {
        return EFFECT_NONE;
    }
    match feedback {
        Some(fb) => effect_bits_for_operation(fb.resolved_operation(crate::Mods::default()), allowed),
        None => EFFECT_COPY & allowed,
    }
}
