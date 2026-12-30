//! Per-target iOS soft-keyboard input session state machine.
//!
//! Each focused editable field (for one focus generation and until Rune finishes its composition)
//! or `El::ime_cursor` element gets its own [`SessionId`] and hidden `RuneTextInput` responder.
//! Retiring an old session before UIKit moves first responder ensures late `insertText:`,
//! `deleteBackward`, `setMarkedText:`, `unmarkText`, or `resignFirstResponder` callbacks to the
//! outgoing responder are dropped cleanly.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::edit::{Ime, ImeText};
use crate::runtime::selection::field_lines::{FieldLine, FieldLinesStamp};
use crate::runtime::selection::field_lines_lazy::{FocusedFieldLinesOrLazy, WeakParagraphLayout};
use crate::runtime::{KeyboardEdit, KeyboardTarget, RuntimeCore};

use super::doc::{DocKind, TextDoc};
use super::geometry::{self, SelectionRect};
use super::lazy_lines::LazyFieldLines;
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
    lines_lazy: Option<LazyFieldLines>,
    /// Non-owning stamp paired with an exact snapshot of the non-secure display bytes when fresh
    /// eager lines are eligible for reuse on subsequent frames (`None` when reused, lazy, or ineligible).
    lines_reuse: Option<(FieldLinesStamp, Box<[u8]>)>,
    /// Set to `Some((prev.id, stamp))` when `sample_runtime_for` verified `prev`'s lines and exact
    /// display bytes are still equal so `SessionManager::sync` retains `cur.lines` in place.
    lines_reused_from: Option<(SessionId, FieldLinesStamp, Option<WeakParagraphLayout>)>,
    pub(crate) field_tap: bool,
}

#[cfg(test)]
impl SessionSnapshot {
    pub(crate) fn reused_lines(&self) -> bool {
        self.lines_reused_from.is_some()
    }

    pub(crate) fn is_lazy_lines(&self) -> bool {
        self.lines_lazy.is_some()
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
    /// Immediately disable Writing Tools on `id` and detach its coordinator without calling
    /// `reloadInputViews` (used when Writing Tools opts out during active composition).
    DisableWritingTools { id: SessionId },
    /// Immediately disable `supportsAdaptiveImageGlyph` on `id` without calling `reloadInputViews`
    /// (used when `El::on_adaptive_glyph` is removed during active composition).
    DisableAdaptiveImageGlyph { id: SessionId },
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
    /// Whether the shadow document's terminal sentinel changed synchronously when a deferred
    /// trait transition unlocked (emit `NotifyDocumentChanged` before `ReloadTraits`).
    pub(crate) notify_document_changed: bool,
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
    /// Oldest pre-reconcile shadow document awaiting UIKit's `*WillChange:` notification.
    prev_doc: std::cell::RefCell<Option<TextDoc>>,
    pub(crate) caret_rect: [f32; 4],
    pub(crate) lines: Vec<FieldLine>,
    lines_lazy: Option<LazyFieldLines>,
    lines_reuse: Option<(FieldLinesStamp, Box<[u8]>)>,
    responder: ResponderState,
}

impl ActiveSession {
    /// Takes the pre-reconcile shadow document snapshot recorded before
    /// [`SessionEffect::NotifyDocumentChanged`], if any.
    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) fn take_prev_doc(&self) -> Option<TextDoc> {
        self.prev_doc.borrow_mut().take()
    }

    fn reuse_ref(&self) -> Option<(FieldLinesStamp, &[u8])> {
        if let Some(lazy) = &self.lines_lazy {
            Some((lazy.stamp(), lazy.content_bytes()))
        } else {
            self.lines_reuse.as_ref().map(|(s, b)| (*s, b.as_ref()))
        }
    }

    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) fn first_rect_for_range(&self, start_u16: usize, end_u16: usize) -> [f32; 4] {
        match &self.lines_lazy {
            Some(lazy) => lazy.first_rect_for_range(&self.doc, self.caret_rect, start_u16, end_u16),
            None => geometry::first_rect_for_range(&self.doc, &self.lines, self.caret_rect, start_u16, end_u16),
        }
    }

    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) fn caret_rect_for_position(&self, pos_u16: usize) -> [f32; 4] {
        match &self.lines_lazy {
            Some(lazy) => lazy.caret_rect_for_position(&self.doc, self.caret_rect, pos_u16),
            None => geometry::caret_rect_for_position(&self.doc, &self.lines, self.caret_rect, pos_u16),
        }
    }

    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) fn selection_rects_for_range(&self, start_u16: usize, end_u16: usize) -> Vec<SelectionRect> {
        match &self.lines_lazy {
            Some(lazy) => lazy.selection_rects_for_range(&self.doc, start_u16, end_u16),
            None => geometry::selection_rects_for_range(&self.doc, &self.lines, start_u16, end_u16),
        }
    }

    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) fn closest_position_to_point(&self, point: (f32, f32), clamp_range: Option<(usize, usize)>) -> usize {
        match &self.lines_lazy {
            Some(lazy) => lazy.closest_position_to_point(&self.doc, point, clamp_range),
            None => geometry::closest_position_to_point(&self.doc, &self.lines, point, clamp_range),
        }
    }

    /// Closest full-field UTF-8 byte offset to `point`, without clamping to `self.doc`'s current
    /// paragraph window.
    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) fn closest_field_byte_to_point(&self, point: (f32, f32)) -> Option<usize> {
        match &self.lines_lazy {
            Some(lazy) => lazy.closest_field_byte_to_point(&self.doc, point),
            None => {
                let full_bytes = self.lines_reuse.as_ref().map(|(_, b)| b.as_ref());
                geometry::closest_field_byte_to_point(&self.doc, &self.lines, full_bytes, point)
            }
        }
    }

    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) fn character_range_at_point(&self, point: (f32, f32)) -> Option<(usize, usize)> {
        match &self.lines_lazy {
            Some(lazy) => lazy.character_range_at_point(&self.doc, point),
            None => geometry::character_range_at_point(&self.doc, &self.lines, point),
        }
    }

    #[cfg(test)]
    pub(crate) fn is_lazy_lines(&self) -> bool { self.lines_lazy.is_some() }

    #[cfg(test)]
    pub(crate) fn lazy_lines(&self) -> Option<&LazyFieldLines> { self.lines_lazy.as_ref() }

    #[cfg(test)]
    pub(crate) fn has_no_lines(&self) -> bool { self.lines.is_empty() && self.lines_lazy.is_none() }

    #[cfg(test)]
    pub(crate) fn lines_ptr(&self) -> usize {
        self.lines_lazy.as_ref().map_or(self.lines.as_ptr() as usize, LazyFieldLines::identity_ptr)
    }

    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    #[inline]
    pub(crate) fn needs_layout_rebind(&self) -> bool {
        self.lines_lazy.as_ref().is_some_and(LazyFieldLines::needs_layout_rebind)
    }

    #[cfg(test)]
    pub(crate) fn materialized_line_count(&self) -> usize {
        self.lines_lazy.as_ref().map_or(self.lines.len(), LazyFieldLines::materialized_line_count)
    }

    #[cfg(test)]
    pub(crate) fn cached_slice_count(&self) -> usize {
        self.lines_lazy.as_ref().map_or(0, LazyFieldLines::cached_slice_count)
    }

    #[cfg(test)]
    pub(crate) fn all_lines(&self) -> std::borrow::Cow<'_, [FieldLine]> {
        match &self.lines_lazy {
            Some(lazy) => std::borrow::Cow::Owned(lazy.materialize_all()),
            None => std::borrow::Cow::Borrowed(&self.lines),
        }
    }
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
            lines_lazy: None,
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
                    lines_lazy: None,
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
            let writing_tools = rt
                .focused_editable_writing_tools()
                .unwrap_or(crate::WritingTools::None);
            let adaptive_glyph = !secure && rt.focused_editable_accepts_adaptive_glyph();
            let traits = TextTraits::from_field_with_overrides(
                mode,
                single_line,
                secure,
                return_inserts_newline,
                enter_key_hint,
                autofill,
                autocapitalize,
                autocorrect,
            )
            .map(|t| {
                t.with_writing_tools(mode, writing_tools)
                    .with_adaptive_image_glyph(adaptive_glyph)
            });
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
                    let is_lazy = prev.lines_lazy.is_some();
                    prev.reuse_ref().map(|(stamp, bytes)| (prev.id, stamp, bytes, is_lazy))
                } else {
                    None
                }
            });
            let (lines, lines_lazy, lines_reuse, lines_reused_from) = if !plain_active {
                (Vec::new(), None, None, None)
            } else {
                match rt.focused_field_lines_with_reuse_or_lazy(prev_reuse.map(|(_, s, b, l)| (s, b, l))) {
                    FocusedFieldLinesOrLazy::None => (Vec::new(), None, None, None),
                    FocusedFieldLinesOrLazy::Reused { stamp, layout } => {
                        (Vec::new(), None, None, prev_reuse.map(|(id, _, _, _)| (id, stamp, layout)))
                    }
                    FocusedFieldLinesOrLazy::Fresh { lines, reuse } => (lines, None, reuse, None),
                    FocusedFieldLinesOrLazy::Lazy(src) => (Vec::new(), Some(LazyFieldLines::new(src)), None, None),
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
                lines_lazy,
                lines_reuse,
                lines_reused_from,
                field_tap,
            }
        }
        KeyboardTarget::App { .. } => {
            let secure = rt.focused_ime_is_secure();
            let purpose = if secure {
                crate::ImePurpose::Password
            } else {
                rt.edit.ime_purpose
            };
            let traits = Some(TextTraits::for_app(purpose));
            // `AppComposition` stores only preedit text, not cursor; pass `None` so `TextDoc`
            // preserves any interior marked-text selection across frames.
            let preedit = if secure {
                None
            } else {
                rt.edit.app_preedit().map(|s| (s.to_owned(), None))
            };
            let caret_rect = rt.ime_area.unwrap_or([0.0, 0.0, 2.0, 18.0]);
            SessionSnapshot {
                target: Some(target),
                traits,
                ime_text: None,
                preedit,
                secure_nonempty: false,
                caret_rect,
                lines: Vec::new(),
                lines_lazy: None,
                lines_reuse: None,
                lines_reused_from: None,
                field_tap,
            }
        }
    }
}

/// Moves a `PlainField` session's caret to a full-field UTF-8 byte offset.
///
/// In-window offsets update `doc` synchronously via [`TextDoc::set_selected_range`]. Offsets
/// outside `doc`'s current paragraph window finish any open composition and emit
/// [`Ime::Select`] directly so the next post-frame reconcile shifts the window to follow.
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) fn select_caret_field_byte(doc: &mut TextDoc, field_byte: usize) -> Vec<KeyboardEdit> {
    if doc.kind() != DocKind::PlainField {
        return Vec::new();
    }
    if let Some(pos) = doc.offset_of(field_byte) {
        return doc.set_selected_range(pos, pos);
    }
    let mut edits = doc.unmark_text();
    edits.push(KeyboardEdit::Ime(Ime::Select(field_byte..field_byte)));
    edits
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
    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) fn active_for(&self, id: SessionId) -> Option<&ActiveSession> {
        self.active.as_ref().filter(|s| s.id == id)
    }

    /// Detaches any weak layout handle held by the active lazy session so `Rc::weak_count` stays
    /// zero across a runtime frame step (allowing in-place fill and eviction).
    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    #[inline]
    pub(crate) fn detach_layout_refs(&self) {
        if let Some(lazy) = self.active.as_ref().and_then(|s| s.lines_lazy.as_ref()) {
            lazy.detach_layout();
        }
    }

    /// Re-attaches the active lazy session's weak layout handle from `rt` when stamp and exact
    /// display bytes still match (used when a query runs after a skipped frame).
    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) fn rebind_active_from(&self, id: SessionId, rt: &RuntimeCore) {
        if let Some(lazy) = self.active_for(id).and_then(|s| s.lines_lazy.as_ref())
            && lazy.needs_layout_rebind()
            && let Some(weak) = rt.focused_field_lines_weak_for(lazy.stamp(), lazy.content_bytes())
        {
            lazy.rebind_layout(weak);
        }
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
                let mut doc = TextDoc::new(
                    kind,
                    traits.single_line,
                    traits.return_inserts_newline,
                    snapshot.ime_text.as_ref(),
                    preedit_ref,
                    snapshot.secure_nonempty,
                );
                if traits.delete_sentinel {
                    let _ = doc.set_delete_sentinel(true);
                }
                let (lines, lines_lazy, lines_reuse) =
                    if traits.secure_text_entry || snapshot.lines_reused_from.is_some() {
                        (Vec::new(), None, None)
                    } else {
                        (snapshot.lines, snapshot.lines_lazy, snapshot.lines_reuse)
                    };
                self.active = Some(ActiveSession {
                    id,
                    target,
                    traits,
                    pending_traits: None,
                    doc,
                    prev_doc: std::cell::RefCell::new(None),
                    caret_rect: snapshot.caret_rect,
                    lines,
                    lines_lazy,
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
        let had_reused_from = snapshot.lines_reused_from.is_some();
        if let Some((from_id, stamp, weak_pl)) = snapshot.lines_reused_from
            && from_id == cur.id
            && !next_traits.secure_text_entry
            && cur.reuse_ref().is_some_and(|(cur_stamp, _)| cur_stamp == stamp)
        {
            if let (Some(lazy), Some(w)) = (&cur.lines_lazy, weak_pl) {
                lazy.rebind_layout(w.into_inner());
            }
        } else {
            cur.lines = snapshot.lines;
            if next_traits.secure_text_entry || had_reused_from {
                cur.lines_lazy = None;
                cur.lines_reuse = None;
            } else {
                cur.lines_lazy = snapshot.lines_lazy;
                cur.lines_reuse = snapshot.lines_reuse;
            }
        }
        let preedit_ref = snapshot
            .preedit
            .as_ref()
            .map(|(s, c)| (s.as_str(), *c));
        let before_doc = cur.prev_doc.borrow().is_none().then(|| cur.doc.clone());
        let reconciled = cur.doc.reconcile(
            next_traits.single_line,
            next_traits.return_inserts_newline,
            snapshot.ime_text.as_ref(),
            preedit_ref,
            snapshot.secure_nonempty,
        );
        // Defer sentinel transitions while marked text is active so UIKit's composition offsets
        // never shift out from under an open IME session (matching `pending_traits` below).
        let sentinel_changed =
            !cur.doc.is_composing() && cur.doc.set_delete_sentinel(next_traits.delete_sentinel);
        if reconciled || sentinel_changed {
            if let Some(prev) = before_doc {
                *cur.prev_doc.borrow_mut() = Some(prev);
            }
            out.effects
                .push(SessionEffect::NotifyDocumentChanged { id: cur.id });
        }

        if next_traits != cur.traits {
            if cur.doc.is_composing() {
                // Never retain an enabled Writing Tools trait across a mid-composition opt-out;
                // detach any plain-field coordinator right away without reloading input views
                // (which would abort the open IME composition).
                if cur.traits.writing_tools_enabled() && !next_traits.writing_tools_enabled() {
                    cur.traits.writing_tools_behavior = next_traits.writing_tools_behavior;
                    cur.traits.allowed_writing_tools_result_options =
                        next_traits.allowed_writing_tools_result_options;
                    if cur.doc.kind() == DocKind::PlainField {
                        out.effects
                            .push(SessionEffect::DisableWritingTools { id: cur.id });
                    }
                }
                if cur.traits.adaptive_image_glyph_enabled()
                    && !next_traits.adaptive_image_glyph_enabled()
                {
                    cur.traits.supports_adaptive_image_glyph = false;
                    if cur.doc.kind() == DocKind::PlainField {
                        out.effects
                            .push(SessionEffect::DisableAdaptiveImageGlyph { id: cur.id });
                    }
                }
                cur.pending_traits = (next_traits != cur.traits).then_some(next_traits);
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
        let mut notify_document_changed = false;
        let reload_traits = if !cur.doc.is_composing()
            && let Some(pending) = cur.pending_traits.take()
            && pending != cur.traits
        {
            cur.traits = pending;
            notify_document_changed = cur.doc.set_delete_sentinel(pending.delete_sentinel);
            Some((id, pending))
        } else {
            None
        };
        Some(ResponderOutcome {
            target: cur.target.clone(),
            edits,
            notify_document_changed,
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