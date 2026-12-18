//! Per-target iOS soft-keyboard input session state machine.
//!
//! Each focused editable field (for one focus generation and until Rune finishes its composition)
//! or `El::ime_cursor` element gets its own [`SessionId`] and hidden `RuneTextInput` responder.
//! Retiring an old session before UIKit moves first responder ensures late `insertText:`,
//! `deleteBackward`, `setMarkedText:`, `unmarkText`, or `resignFirstResponder` callbacks to the
//! outgoing responder are dropped cleanly.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::edit::ImeText;
use crate::runtime::selection::field_lines::{FieldLine, FieldLinesStamp, FocusedFieldLines};
use crate::runtime::{KeyboardEdit, KeyboardTarget, RuntimeCore};

use super::doc::{DocKind, TextDoc};
use super::traits::TextTraits;

/// Globally unique session identifier across all `RuneView` instances and focus transitions.
///
/// Embedded in every `RuneTextPosition` and `RuneTextRange` so stale or cross-view UIKit
/// positions/ranges are always rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SessionId(pub(crate) u64);

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

impl SessionId {
    /// Allocates a fresh process-wide non-zero session id.
    pub(crate) fn next() -> Self {
        Self(NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed))
    }
}

/// Authoritative text-input state sampled from [`RuntimeCore`] after a frame.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SessionSnapshot {
    pub(crate) target: Option<KeyboardTarget>,
    pub(crate) traits: Option<TextTraits>,
    pub(crate) ime_text: Option<ImeText>,
    pub(crate) preedit: Option<(String, Option<(usize, usize)>)>,
    pub(crate) secure_nonempty: bool,
    pub(crate) caret_rect: [f32; 4],
    pub(crate) lines: Vec<FieldLine>,
    /// Non-owning stamp paired with an exact snapshot of the non-secure display bytes when fresh
    /// lines are eligible for reuse on subsequent frames (`None` when reused or ineligible).
    lines_reuse: Option<(FieldLinesStamp, Box<[u8]>)>,
    /// Set to `Some((prev.id, stamp))` when `sample_runtime_for` verified `prev`'s lines and exact
    /// display bytes are still equal so `SessionManager::sync` retains `cur.lines` in place.
    lines_reused_from: Option<(SessionId, FieldLinesStamp)>,
    pub(crate) field_tap: bool,
}

#[cfg(test)]
impl SessionSnapshot {
    pub(crate) fn reused_lines(&self) -> bool {
        self.lines_reused_from.is_some()
    }
}

/// Declarative UIKit side effects emitted by [`SessionManager::sync`] and responder callbacks.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SessionEffect {
    /// Retire responder `id` immediately so late callbacks reach nothing. When `resign` is true,
    /// also resign first responder and remove it (returning first responder to `RuneView` for
    /// hardware keyboard shortcuts). When `resign` is false, either a new responder is about to
    /// take first responder in the same batch without hiding the keyboard, or UIKit already
    /// resigned this responder.
    RetireResponder { id: SessionId, resign: bool },
    /// Create and attach a hidden `RuneTextInput` for `id` with `traits` and make it first
    /// responder.
    OpenResponder { id: SessionId, traits: TextTraits },
    /// Re-call `becomeFirstResponder` on an already-open responder after the user re-tapped a
    /// focused field whose keyboard had been dismissed.
    ReopenResponder { id: SessionId },
    /// Call `resignFirstResponder` on an active responder to dismiss the soft keyboard (e.g.
    /// from `KeyboardDismissMode::OnDrag` or `Interactive`) without retiring the session.
    DismissResponder { id: SessionId },
    /// Apply updated `UITextInputTraits` on `id` and call `reloadInputViews`.
    ReloadTraits { id: SessionId, traits: TextTraits },
    /// Notify `id`'s `UITextInputDelegate` that document text or selection changed externally.
    NotifyDocumentChanged { id: SessionId },
}

/// Output of [`SessionManager::sync`].
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SyncOutput {
    pub(crate) effects: Vec<SessionEffect>,
    /// Target whose session was retired, to be queued as `Action::KeyboardClosed` if needed.
    pub(crate) closed_target: Option<KeyboardTarget>,
}

/// Output of a mutating `UITextInput` responder callback handled by [`SessionManager`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ResponderOutcome {
    pub(crate) target: KeyboardTarget,
    pub(crate) edits: Vec<KeyboardEdit>,
    /// Deferred traits reload unlocked now that composition ended.
    pub(crate) reload_traits: Option<(SessionId, TextTraits)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResponderState {
    Active,
    Dismissing,
    Dismissed,
}

#[derive(Clone, Debug)]
pub(crate) struct ActiveSession {
    pub(crate) id: SessionId,
    pub(crate) target: KeyboardTarget,
    pub(crate) traits: TextTraits,
    pending_traits: Option<TextTraits>,
    pub(crate) doc: TextDoc,
    pub(crate) caret_rect: [f32; 4],
    pub(crate) lines: Vec<FieldLine>,
    lines_reuse: Option<(FieldLinesStamp, Box<[u8]>)>,
    responder: ResponderState,
}

/// Owns the currently active iOS text-input session (at most one per `RuneView`).
#[derive(Clone, Debug, Default)]
pub(crate) struct SessionManager {
    active: Option<ActiveSession>,
}

/// Samples a [`SessionSnapshot`] from `rt` after a frame, always building fresh line geometry.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn sample_runtime(rt: &mut RuntimeCore) -> SessionSnapshot {
    sample_runtime_for(rt, None)
}

/// Samples a [`SessionSnapshot`] from `rt` after a frame, skipping the full `Vec<FieldLine>`
/// rebuild when `previous` is the same non-secure focused field and both its verified
/// [`FieldLinesStamp`] and exact live display bytes match.
pub(crate) fn sample_runtime_for(
    rt: &mut RuntimeCore,
    previous: Option<&ActiveSession>,
) -> SessionSnapshot {
    let field_tap = rt.take_field_tap();
    let Some(target) = rt.keyboard_target() else {
        return SessionSnapshot {
            target: None,
            traits: None,
            ime_text: None,
            preedit: None,
            secure_nonempty: false,
            caret_rect: [0.0; 4],
            lines: Vec::new(),
            lines_reuse: None,
            lines_reused_from: None,
            field_tap,
        };
    };

    match &target {
        KeyboardTarget::Field { .. } => {
            let Some((mode, single_line, secure)) = rt.focused_editable_input() else {
                return SessionSnapshot {
                    target: None,
                    traits: None,
                    ime_text: None,
                    preedit: None,
                    secure_nonempty: false,
                    caret_rect: [0.0; 4],
                    lines: Vec::new(),
                    lines_reuse: None,
                    lines_reused_from: None,
                    field_tap,
                };
            };
            let return_inserts_newline = rt.focused_editable_return_inserts_newline();
            let enter_key_hint = rt.focused_editable_enter_key_hint();
            let autofill = rt.focused_editable_autofill();
            let autocapitalize = rt.focused_editable_autocapitalize();
            let autocorrect = rt.focused_editable_autocorrect();
            let traits = TextTraits::from_field_with_overrides(
                mode,
                single_line,
                secure,
                return_inserts_newline,
                enter_key_hint,
                autofill,
                autocapitalize,
                autocorrect,
            );
            let ime_text = if secure { None } else { rt.ime_text() };
            let preedit = if secure {
                None
            } else {
                rt.focused_preedit().map(|(s, c)| (s.to_owned(), c))
            };
            let secure_nonempty = secure && rt.focused_secure_nonempty();
            let caret_rect = rt
                .ime_area
                .or_else(|| rt.edit.caret_rect())
                .unwrap_or([0.0, 0.0, 2.0, 18.0]);
            let plain_active = !secure && traits.is_some_and(|t| !t.secure_text_entry);
            let prev_reuse = previous.filter(|_| plain_active).and_then(|prev| {
                if prev.target == target && !prev.traits.secure_text_entry {
                    prev.lines_reuse
                        .as_ref()
                        .map(|(stamp, bytes)| (prev.id, *stamp, bytes.as_ref()))
                } else {
                    None
                }
            });
            let (lines, lines_reuse, lines_reused_from) = if !plain_active {
                (Vec::new(), None, None)
            } else {
                match rt.focused_field_lines_with_reuse(prev_reuse.map(|(_, s, b)| (s, b))) {
                    FocusedFieldLines::None => (Vec::new(), None, None),
                    FocusedFieldLines::Reused(stamp) => {
                        (Vec::new(), None, prev_reuse.map(|(id, _, _)| (id, stamp)))
                    }
                    FocusedFieldLines::Fresh { lines, reuse } => (lines, reuse, None),
                }
            };
            SessionSnapshot {
                target: traits.map(|_| target),
                traits,
                ime_text,
                preedit,
                secure_nonempty,
                caret_rect,
                lines,
                lines_reuse,
                lines_reused_from,
                field_tap,
            }
        }
        KeyboardTarget::App { .. } => {
            let traits = Some(TextTraits::for_app(rt.edit.ime_purpose));
            let preedit = rt
                .edit
                .app_preedit()
                .map(|s| (s.to_owned(), Some((s.len(), s.len()))));
            let caret_rect = rt.ime_area.unwrap_or([0.0, 0.0, 2.0, 18.0]);
            SessionSnapshot {
                target: Some(target),
                traits,
                ime_text: None,
                preedit,
                secure_nonempty: false,
                caret_rect,
                lines: Vec::new(),
                lines_reuse: None,
                lines_reused_from: None,
                field_tap,
            }
        }
    }
}

fn doc_kind_for(target: &KeyboardTarget, traits: TextTraits) -> DocKind {
    match target {
        KeyboardTarget::Field { .. } if traits.secure_text_entry => DocKind::SecureField,
        KeyboardTarget::Field { .. } => DocKind::PlainField,
        KeyboardTarget::App { .. } => DocKind::AppEditor,
    }
}

impl SessionManager {
    /// Returns the active session, if any.
    #[inline]
    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) fn active(&self) -> Option<&ActiveSession> {
        self.active.as_ref()
    }

    /// Returns the active session only if its id matches `id` (rejecting retired responders).
    #[inline]
    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    pub(crate) fn active_for(&self, id: SessionId) -> Option<&ActiveSession> {
        self.active.as_ref().filter(|s| s.id == id)
    }

    /// Reconciles the session state machine against a post-frame [`SessionSnapshot`].
    pub(crate) fn sync(&mut self, snapshot: SessionSnapshot) -> SyncOutput {
        let mut out = SyncOutput::default();
        let next = match (snapshot.target, snapshot.traits) {
            (Some(target), Some(traits)) => Some((target, traits)),
            _ => None,
        };

        let same_target = match (&self.active, &next) {
            (Some(cur), Some((next_target, next_traits))) => {
                // Also rotate session if a field switches between plain and secure so UIKit
                // never reuses a plain responder's document/cache for a secret field.
                cur.target == *next_target
                    && cur.traits.secure_text_entry == next_traits.secure_text_entry
            }
            _ => false,
        };

        if !same_target {
            let opening_next = next.is_some();
            if let Some(old) = self.active.take() {
                let was_resigned = old.responder == ResponderState::Dismissed;
                out.effects.push(SessionEffect::RetireResponder {
                    id: old.id,
                    resign: !opening_next && !was_resigned,
                });
                if !was_resigned {
                    out.closed_target = Some(old.target);
                }
            }
            if let Some((target, traits)) = next {
                let id = SessionId::next();
                let kind = doc_kind_for(&target, traits);
                let preedit_ref = snapshot
                    .preedit
                    .as_ref()
                    .map(|(s, c)| (s.as_str(), *c));
                let doc = TextDoc::new(
                    kind,
                    traits.single_line,
                    traits.return_inserts_newline,
                    snapshot.ime_text.as_ref(),
                    preedit_ref,
                    snapshot.secure_nonempty,
                );
                let (lines, lines_reuse) =
                    if traits.secure_text_entry || snapshot.lines_reused_from.is_some() {
                        (Vec::new(), None)
                    } else {
                        (snapshot.lines, snapshot.lines_reuse)
                    };
                self.active = Some(ActiveSession {
                    id,
                    target,
                    traits,
                    pending_traits: None,
                    doc,
                    caret_rect: snapshot.caret_rect,
                    lines,
                    lines_reuse,
                    responder: ResponderState::Active,
                });
                out.effects.push(SessionEffect::OpenResponder { id, traits });
            }
            return out;
        }

        // Same active target: reconcile document, caret rect, traits, and re-tap restore.
        let Some(cur) = self.active.as_mut() else {
            return out;
        };
        let Some((_, next_traits)) = next else {
            return out;
        };

        cur.caret_rect = snapshot.caret_rect;
        if let Some((from_id, stamp)) = snapshot.lines_reused_from
            && from_id == cur.id
            && !next_traits.secure_text_entry
            && cur
                .lines_reuse
                .as_ref()
                .is_some_and(|(cur_stamp, _)| *cur_stamp == stamp)
        {
            // Verified geometry and exact display bytes matched: retain `cur.lines` in place.
        } else {
            cur.lines = snapshot.lines;
            cur.lines_reuse =
                if next_traits.secure_text_entry || snapshot.lines_reused_from.is_some() {
                    None
                } else {
                    snapshot.lines_reuse
                };
        }
        let preedit_ref = snapshot
            .preedit
            .as_ref()
            .map(|(s, c)| (s.as_str(), *c));
        let doc_changed = cur.doc.reconcile(
            next_traits.single_line,
            next_traits.return_inserts_newline,
            snapshot.ime_text.as_ref(),
            preedit_ref,
            snapshot.secure_nonempty,
        );
        if doc_changed {
            out.effects
                .push(SessionEffect::NotifyDocumentChanged { id: cur.id });
        }

        if next_traits != cur.traits {
            if cur.doc.is_composing() {
                cur.pending_traits = Some(next_traits);
            } else {
                cur.traits = next_traits;
                cur.pending_traits = None;
                out.effects.push(SessionEffect::ReloadTraits {
                    id: cur.id,
                    traits: next_traits,
                });
            }
        } else {
            cur.pending_traits = None;
        }

        if cur.responder != ResponderState::Active && snapshot.field_tap {
            cur.responder = ResponderState::Active;
            out.effects
                .push(SessionEffect::ReopenResponder { id: cur.id });
        }

        out
    }

    /// Closes any active session (on `WindowDetached` or `Destroy`), returning retirement effects
    /// and any closed target.
    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    pub(crate) fn close_all(&mut self) -> SyncOutput {
        let mut out = SyncOutput::default();
        if let Some(old) = self.active.take() {
            let was_resigned = old.responder == ResponderState::Dismissed;
            out.effects.push(SessionEffect::RetireResponder {
                id: old.id,
                resign: !was_resigned,
            });
            if !was_resigned {
                out.closed_target = Some(old.target);
            }
        }
        out
    }

    /// Runs a mutating `UITextInput` operation on `id`'s shadow doc if `id` is still active.
    /// Returns `None` if `id` is already retired.
    pub(crate) fn mutate<F>(&mut self, id: SessionId, f: F) -> Option<ResponderOutcome>
    where
        F: FnOnce(&mut TextDoc) -> Vec<KeyboardEdit>,
    {
        let cur = self.active.as_mut().filter(|s| s.id == id)?;
        let edits = f(&mut cur.doc);
        let reload_traits = if !cur.doc.is_composing()
            && let Some(pending) = cur.pending_traits.take()
            && pending != cur.traits
        {
            cur.traits = pending;
            Some((id, pending))
        } else {
            None
        };
        Some(ResponderOutcome {
            target: cur.target.clone(),
            edits,
            reload_traits,
        })
    }

    /// Called when UIKit resigns first responder on `id` externally (for example iPad Hide
    /// Keyboard or focus moving to a sibling native SwiftUI text field) or after
    /// [`SessionEffect::DismissResponder`].
    ///
    /// Returns the target to queue `Action::KeyboardClosed` if `id` was still the active session
    /// and had not already been resigned; returns `None` if `id` was already retired or dismissed.
    pub(crate) fn on_resigned(&mut self, id: SessionId) -> Option<KeyboardTarget> {
        let cur = self.active.as_mut().filter(|s| s.id == id)?;
        if cur.responder == ResponderState::Dismissed {
            return None;
        }
        cur.responder = ResponderState::Dismissed;
        // Clear any local marked range because `Action::KeyboardClosed` will commit/cancel it.
        cur.doc.clear_marked();
        Some(cur.target.clone())
    }

    /// Dismisses the active soft-keyboard responder without retiring the session (triggered by a
    /// scroll viewport's `KeyboardDismissMode::OnDrag` or `Interactive` gesture).
    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) fn dismiss_active(&mut self) -> Option<SessionEffect> {
        let cur = self.active.as_mut()?;
        if cur.responder != ResponderState::Active {
            return None;
        }
        cur.responder = ResponderState::Dismissing;
        cur.doc.clear_marked();
        Some(SessionEffect::DismissResponder { id: cur.id })
    }
}