//! Bounded FIFO paste request queue and keystroke ordering barrier.
//!
//! Async clipboard reads (`Cmd/Ctrl+V`, `Shift+Insert` off macOS, `EditAction::Paste`,
//! `Tx::request_paste`) run on a background worker or browser Promise. While one or more paste
//! reads are in flight, subsequent keyboard and IME actions are buffered in FIFO order behind the
//! latest pending paste so `Cmd+V` followed immediately by text or `Enter` always delivers the
//! pasted content before the following keystrokes.
//!
//! Back-to-back paste requests with no intervening keystrokes enqueue directly in FIFO order
//! (bounded to [`MAX_PENDING_PASTES`]). Timeouts run strictly on the runtime logical clock
//! (`self.clock`, exposed via `poll_wake_deadline_with`), with no wall-clock calls; focus
//! changes, window blur, and close cancel stale pending pastes cleanly.

use std::collections::VecDeque;

use super::*;

/// Maximum number of queued/in-flight paste requests tracked concurrently.
#[doc(hidden)] pub const MAX_PENDING_PASTES: usize = 16;

/// Maximum number of subsequent keyboard/IME actions buffered across in-flight pastes before
/// releasing the stuck paste wait and flushing buffered actions in order without loss.
#[doc(hidden)] pub const MAX_BUFFERED_ACTIONS: usize = 64;

/// Maximum logical-clock seconds to wait for an in-flight paste read before releasing the
/// keystroke barrier and flushing buffered keyboard/IME actions so a slow clipboard owner never
/// wedges typing (unresolved timed-out reads stay tracked for late replies until cancelled).
#[doc(hidden)] pub const PASTE_WAIT_TIMEOUT_SECS: f64 = 0.5;

/// One outbound clipboard read request queued for an interactive paste (`Cmd/Ctrl+V`,
/// `Shift+Insert` off macOS, platform edit-menu paste, or [`crate::Tx::request_paste`]).
///
/// Custom and headless hosts drain queued requests with [`crate::Runtime::take_paste_requests`]
/// and resolve each one with [`crate::Runtime::complete_paste`] or
/// [`crate::Runtime::try_complete_paste`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PasteRequest {
    /// Monotonic identifier passed back to [`crate::Runtime::complete_paste`] or
    /// [`crate::Runtime::try_complete_paste`].
    pub id: u64,
    /// Focused text-input path when a field owns the paste, or `None` for a root `on_paste`
    /// handler.
    pub target: Option<String>,
}

/// Outcome of resolving an interactive [`PasteRequest`] via
/// [`crate::Runtime::try_complete_paste`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PasteCompletion {
    /// `id` was unknown, already resolved, cancelled (for example by focus change, blur, or
    /// close), or evicted from the late-reply queue after timing out.
    Unmatched,
    /// `id` matched a tracked request and resolved without queueing any action for the next frame
    /// (for example `content` was `None` with no buffered keyboard/IME input or resolved paste
    /// behind it).
    ResolvedIdle,
    /// `id` matched an in-flight request, and its reply is stored behind an earlier unresolved
    /// paste in the FIFO ordering barrier until that earlier request completes, times out, or
    /// overflows.
    BufferedBehindBarrier,
    /// `id` matched and at least one paste or buffered keyboard/IME action was queued for the next
    /// frame.
    Queued,
}

impl PasteCompletion {
    /// Returns `true` when `id` matched a tracked paste request (any outcome other than
    /// [`Self::Unmatched`]).
    #[inline]
    pub const fn is_matched(self) -> bool {
        !matches!(self, Self::Unmatched)
    }

    /// Returns `true` when at least one paste or buffered keyboard/IME action was queued for the
    /// next frame ([`Self::Queued`]), matching the `bool` returned by
    /// [`crate::Runtime::complete_paste`].
    #[inline]
    pub const fn queued_actions(self) -> bool {
        matches!(self, Self::Queued)
    }
}

struct PendingPaste {
    #[doc(hidden)] pub id: u64,
    #[doc(hidden)] pub target: Option<String>,
    deadline: f64,
    /// `None` while awaiting clipboard reply; `Some(Some(c))` on content; `Some(None)` on empty/error.
    resolved: Option<Option<crate::ClipboardContent>>,
    /// Subsequent keyboard/IME actions that arrived after this paste and before any later paste.
    buffered: Vec<Queued>,
}

struct ExpiredPaste {
    #[doc(hidden)] pub id: u64,
    #[doc(hidden)] pub target: Option<String>,
}

/// Bounded FIFO paste queue and keystroke ordering barrier owned inside [`TextInputState`].
#[derive(Default)]
#[doc(hidden)] pub struct PasteQueue {
    next_id: u64,
    outbound: VecDeque<PasteRequest>,
    pending: VecDeque<PendingPaste>,
    /// Unresolved pastes whose keystroke barrier was released by timeout or buffer overflow.
    /// Bounded to [`MAX_PENDING_PASTES`] (evicting oldest) and cleared on [`Self::cancel_all`]
    /// so slow clipboard replies still paste cleanly while never leaking across focus/blur/close.
    expired: VecDeque<ExpiredPaste>,
    buffered_count: usize,
}

fn is_paste_key_action(
    action: &Action,
    platform: crate::KeyPlatform,
    ext: crate::KeyModifierState,
) -> bool {
    if ext.hyper() || ext.xkb_meta() {
        return false;
    }
    match action {
        Action::Key { ev, .. } => ev.edit_command_on(platform) == Some('v'),
        Action::Physical(crate::PhysicalInput::Key { pressed: true, .. }, Some(fb), _) => {
            fb.key().is_some_and(|k| k.edit_command_on(platform) == Some('v'))
        }
        _ => false,
    }
}

fn is_modifier_key_action(action: &Action) -> bool {
    match action {
        Action::Key { ev, .. } => matches!(ev.key, crate::Key::Modifier { .. }),
        Action::Physical(crate::PhysicalInput::Modifiers(_), ..) => true,
        Action::Physical(crate::PhysicalInput::Key { key, .. }, None, _) => matches!(
            key,
            crate::PhysicalKeyCode::ShiftLeft
                | crate::PhysicalKeyCode::ShiftRight
                | crate::PhysicalKeyCode::ControlLeft
                | crate::PhysicalKeyCode::ControlRight
                | crate::PhysicalKeyCode::AltLeft
                | crate::PhysicalKeyCode::AltRight
                | crate::PhysicalKeyCode::SuperLeft
                | crate::PhysicalKeyCode::SuperRight
                | crate::PhysicalKeyCode::CapsLock
                | crate::PhysicalKeyCode::Fn
        ),
        _ => false,
    }
}

impl PasteQueue {
    /// Enqueues a new interactive paste request in FIFO order, returning its monotonic id, or
    /// `None` if [`MAX_PENDING_PASTES`] requests are already in flight.
    #[doc(hidden)] pub fn enqueue(&mut self, target: Option<String>, now: f64) -> Option<u64> {
        if self.pending.len() >= MAX_PENDING_PASTES {
            return None;
        }
        self.next_id = self.next_id.wrapping_add(1);
        if self.next_id == 0 {
            self.next_id = 1;
        }
        let id = self.next_id;
        self.outbound.push_back(PasteRequest {
            id,
            target: target.clone(),
        });
        self.pending.push_back(PendingPaste {
            id,
            target,
            deadline: now + PASTE_WAIT_TIMEOUT_SECS,
            resolved: None,
            buffered: Vec::new(),
        });
        Some(id)
    }

    /// Drains outbound paste requests for the clipboard backend in FIFO order.
    #[inline]
    #[doc(hidden)] pub fn take_outbound(&mut self) -> Vec<PasteRequest> {
        self.outbound.drain(..).collect()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn pop_outbound(&mut self) -> Option<PasteRequest> {
        self.outbound.pop_front()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn is_outbound_empty(&self) -> bool {
        self.outbound.is_empty()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn outbound_len(&self) -> usize {
        self.outbound.len()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn buffered_len(&self) -> usize {
        self.buffered_count
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn expired_len(&self) -> usize {
        self.expired.len()
    }

    fn push_expired(&mut self, id: u64, target: Option<String>) {
        if self.expired.len() >= MAX_PENDING_PASTES
            && let Some(evicted) = self.expired.pop_front()
        {
            self.outbound.retain(|r| r.id != evicted.id);
        }
        self.expired.push_back(ExpiredPaste { id, target });
    }

    /// Whether any interactive paste request is still waiting for a clipboard reply behind the
    /// keystroke ordering barrier.
    #[inline]
    #[doc(hidden)] pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Earliest logical-clock timeout deadline among in-flight pastes, if any.
    #[inline]
    #[doc(hidden)] pub fn pending_deadline(&self) -> Option<f64> {
        self.pending.front().map(|p| p.deadline)
    }

    /// Whether the front in-flight paste has reached its timeout deadline (or is already resolved).
    #[inline]
    #[doc(hidden)] pub fn pending_due(&self, clock: f64) -> bool {
        self.pending
            .front()
            .is_some_and(|p| p.resolved.is_some() || p.deadline <= clock)
    }

    /// Whether `action` must wait behind the in-flight paste barrier to preserve FIFO ordering.
    ///
    /// While no keys are buffered yet, back-to-back paste chords (`Cmd/Ctrl+V`, `Shift+Insert`
    /// off macOS), key releases, and modifier transitions pass through so rapid repeated pastes
    /// enqueue immediately without a round-trip stall. Once any keystroke or IME action is
    /// buffered, all subsequent keyboard/IME actions (except `FocusLost`) wait behind it.
    #[doc(hidden)] pub fn should_buffer(
        &self,
        action: &Action,
        platform: crate::KeyPlatform,
        ext: crate::KeyModifierState,
    ) -> bool {
        if self.pending.is_empty() {
            return false;
        }
        if self.buffered_count == 0 {
            if is_paste_key_action(action, platform, ext) || is_modifier_key_action(action) {
                return false;
            }
            matches!(
                action,
                Action::Key { .. }
                    | Action::Physical(crate::PhysicalInput::Key { pressed: true, .. }, ..)
                    | Action::Ime(_)
                    | Action::EditCommands(_)
                    | Action::FinishIme { .. }
                    | Action::KeyboardEdit { .. }
                    | Action::KeyboardClosed(_)
                    | Action::Keymap(_)
            )
        } else {
            matches!(
                action,
                Action::Key { .. }
                    | Action::KeyUp(_)
                    | Action::Keymap(_)
                    | Action::Ime(_)
                    | Action::EditCommands(_)
                    | Action::FinishIme { .. }
                    | Action::KeyboardEdit { .. }
                    | Action::KeyboardClosed(_)
            ) || matches!(
                action,
                Action::Physical(ev, ..) if !matches!(ev, crate::PhysicalInput::FocusLost)
            )
        }
    }

    /// Buffers `queued` behind the latest pending paste. If the buffer has reached
    /// [`MAX_BUFFERED_ACTIONS`], releases the stuck paste wait and returns all buffered actions
    /// (plus any already-resolved pastes and `queued`) in FIFO order so no keystrokes are lost.
    /// Unresolved pastes move into `expired` so slow clipboard replies still paste cleanly.
    #[doc(hidden)] pub fn buffer_or_overflow(&mut self, queued: Queued) -> Option<Vec<Queued>> {
        if self.buffered_count >= MAX_BUFFERED_ACTIONS {
            let mut out = Vec::with_capacity(self.buffered_count + 1);
            while let Some(front) = self.pending.pop_front() {
                match front.resolved {
                    Some(Some(content)) => {
                        self.outbound.retain(|r| r.id != front.id);
                        out.push(Queued::new(Action::Paste(content, PasteTarget::Targeted(front.target))));
                    }
                    Some(None) => {
                        self.outbound.retain(|r| r.id != front.id);
                    }
                    None => {
                        self.push_expired(front.id, front.target);
                    }
                }
                out.extend(front.buffered);
            }
            self.buffered_count = 0;
            out.push(queued);
            return Some(out);
        }
        if let Some(last) = self.pending.back_mut() {
            last.buffered.push(queued);
            self.buffered_count += 1;
            None
        } else {
            Some(vec![queued])
        }
    }

    /// Records the clipboard backend's answer (`Some(content)` or `None` on empty/error) for
    /// paste request `id`, returning its [`PasteCompletion`] status together with all newly ready
    /// front entries in FIFO order (or the late paste if `id` previously released its keystroke
    /// barrier via timeout or overflow).
    #[doc(hidden)] pub fn resolve(
        &mut self,
        id: u64,
        content: Option<crate::ClipboardContent>,
    ) -> (PasteCompletion, Vec<Queued>) {
        if let Some(entry) = self.pending.iter_mut().find(|p| p.id == id) {
            if entry.resolved.is_some() {
                return (PasteCompletion::Unmatched, Vec::new());
            }
            entry.resolved = Some(content);
            self.outbound.retain(|r| r.id != id);
            let mut out = Vec::new();
            let mut drained_target = false;
            while self.pending.front().is_some_and(|p| p.resolved.is_some()) {
                let Some(front) = self.pending.pop_front() else { break };
                if front.id == id {
                    drained_target = true;
                }
                self.buffered_count = self.buffered_count.saturating_sub(front.buffered.len());
                if let Some(Some(content)) = front.resolved {
                    out.push(Queued::new(Action::Paste(content, PasteTarget::Targeted(front.target))));
                }
                out.extend(front.buffered);
            }
            let outcome = if !out.is_empty() {
                PasteCompletion::Queued
            } else if drained_target {
                PasteCompletion::ResolvedIdle
            } else {
                PasteCompletion::BufferedBehindBarrier
            };
            return (outcome, out);
        }
        let Some(pos) = self.expired.iter().position(|e| e.id == id) else {
            return (PasteCompletion::Unmatched, Vec::new());
        };
        let Some(expired) = self.expired.remove(pos) else {
            return (PasteCompletion::Unmatched, Vec::new());
        };
        self.outbound.retain(|r| r.id != id);
        match content {
            Some(content) => (
                PasteCompletion::Queued,
                vec![Queued::new(Action::Paste(content, PasteTarget::Targeted(expired.target)))],
            ),
            None => (PasteCompletion::ResolvedIdle, Vec::new()),
        }
    }

    /// Releases all front pending pastes whose deadline is `<= clock` (and any already-resolved
    /// entries unblocked behind them), returning their ready pastes and buffered actions in FIFO
    /// order without losing keystrokes. Unresolved timed-out pastes move into `expired` so slow
    /// clipboard replies still paste cleanly until cancelled or evicted.
    #[doc(hidden)] pub fn expire_due(&mut self, clock: f64) -> Vec<Queued> {
        let mut out = Vec::new();
        while self
            .pending
            .front()
            .is_some_and(|p| p.resolved.is_some() || p.deadline <= clock)
        {
            let Some(front) = self.pending.pop_front() else { break };
            self.buffered_count = self.buffered_count.saturating_sub(front.buffered.len());
            match front.resolved {
                Some(Some(content)) => {
                    self.outbound.retain(|r| r.id != front.id);
                    out.push(Queued::new(Action::Paste(content, PasteTarget::Targeted(front.target))));
                }
                Some(None) => {
                    self.outbound.retain(|r| r.id != front.id);
                }
                None => {
                    self.push_expired(front.id, front.target);
                }
            }
            out.extend(front.buffered);
        }
        out
    }

    /// Number of `Action::Physical` entries currently buffered behind pending paste replies.
    #[inline]
    #[doc(hidden)] pub fn buffered_physical_count(&self) -> usize {
        if self.buffered_count == 0 {
            return 0;
        }
        self.pending
            .iter()
            .flat_map(|p| &p.buffered)
            .filter(|q| matches!(q.action, Action::Physical(..)))
            .count()
    }

    /// Cancels all outbound, pending, and expired pastes and drops stale buffered keystrokes
    /// waiting behind them. Returns whether anything was cancelled.
    #[doc(hidden)] pub fn cancel_all(&mut self) -> bool {
        let had = !self.outbound.is_empty()
            || !self.pending.is_empty()
            || !self.expired.is_empty();
        self.outbound.clear();
        self.pending.clear();
        self.expired.clear();
        self.buffered_count = 0;
        had
    }
}

impl RuntimeCore {
    /// Queues an interactive paste read for `target` (`Some(path)` for a focused editor, `None`
    /// for a root `on_paste` handler) on the bounded FIFO paste queue, arming the keystroke
    /// ordering barrier on the runtime logical clock (`self.now_clock()`).
    #[doc(hidden)] pub fn queue_paste_request(&mut self, target: Option<String>) {
        let now = self.now_clock();
        let _ = self.edit.paste_queue.enqueue(target, now);
    }

    /// Cancels all pending/outbound paste reads and discards stale buffered keystrokes waiting
    /// behind them (called on focus change, window blur/hide, and close).
    #[doc(hidden)] pub fn cancel_pending_pastes(&mut self) {
        let dropped_physical = if self.kbd.modifier_keys.pending_seeds.is_empty()
            && self.kbd.modifier_keys.pending_disarms.is_empty()
        {
            0
        } else {
            self.edit.paste_queue.buffered_physical_count()
        };
        let _ = self.edit.paste_queue.cancel_all();
        for _ in 0..dropped_physical {
            self.kbd.modifier_keys.tick_pending_seeds();
            self.kbd.tick_pending_disarms();
        }
    }

    /// Takes and clears outbound interactive paste requests queued since the last call, in FIFO
    /// order.
    #[inline]
    #[doc(hidden)] pub fn take_paste_requests(&mut self) -> Vec<PasteRequest> {
        self.edit.paste_queue.take_outbound()
    }

    /// Whether any interactive paste request is still waiting for a clipboard reply behind the
    /// keystroke ordering barrier.
    #[inline]
    #[doc(hidden)] pub fn has_pending_paste(&self) -> bool {
        self.edit.paste_queue.has_pending()
    }

    /// Completes an outbound paste request drained from [`Self::take_paste_requests`], sanitising
    /// any HTML as untrusted external clipboard data (matching [`crate::Runtime::paste_content`]),
    /// delivering `content` (when `Some`), and flushing any buffered keyboard/IME input in FIFO
    /// order ahead of later queued actions.
    #[doc(hidden)] pub fn complete_paste(
        &mut self,
        id: u64,
        content: Option<crate::ClipboardContent>,
    ) -> bool {
        self.try_complete_paste(id, content).queued_actions()
    }

    /// Like [`Self::complete_paste`], returning a [`PasteCompletion`] that distinguishes an
    /// unknown, duplicate, cancelled, or evicted `id` from a matched empty reply or a reply held
    /// behind an earlier unresolved paste.
    #[doc(hidden)] pub fn try_complete_paste(
        &mut self,
        id: u64,
        content: Option<crate::ClipboardContent>,
    ) -> PasteCompletion {
        self.paste_result_queued_outcome(id, content.map(crate::ClipboardContent::untrusted))
    }

    /// Resolves a queued interactive paste read (`Purpose::PasteQueued`) by id. Delivers any
    /// newly ready pastes and their buffered keystrokes in strict FIFO order ahead of later
    /// queued actions. Returns `true` when any action was queued for the next frame.
    #[doc(hidden)] pub fn paste_result_queued(
        &mut self,
        id: u64,
        content: Option<crate::ClipboardContent>,
    ) -> bool {
        self.paste_result_queued_outcome(id, content).queued_actions()
    }

    fn paste_result_queued_outcome(
        &mut self,
        id: u64,
        content: Option<crate::ClipboardContent>,
    ) -> PasteCompletion {
        let (outcome, ready) = self.edit.paste_queue.resolve(id, content);
        if !ready.is_empty() {
            self.frame.queue.insert_paste_resolved(ready);
        }
        outcome
    }

    /// Expires any in-flight paste reads whose logical-clock deadline has elapsed, flushing their
    /// buffered keyboard/IME actions into the frame queue in FIFO order without loss.
    #[doc(hidden)] pub fn fire_paste_timeout(&mut self) {
        if !self.edit.paste_queue.pending_due(self.clock) {
            return;
        }
        let flushed = self.edit.paste_queue.expire_due(self.clock);
        if !flushed.is_empty() {
            self.frame.queue.insert_paste_resolved(flushed);
        }
    }
}
