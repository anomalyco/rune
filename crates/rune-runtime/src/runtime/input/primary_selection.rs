//! Linux's primary selection, as Chromium keeps it on X11 and Wayland: text selected by the
//! pointer (drag, double/triple click, Shift+click) or keyboard (Shift+Arrows, Ctrl+A), in
//! selectable text, caret browsing, or a text field, goes on the primary selection once per
//! frame; a middle click in a text field places the caret there and pastes the primary
//! selection. A secure field's text never goes on it, and collapsing or blurring never clears
//! it. An app's own selection goes on it through `Tx::offer_primary_selection`.
//!
//! The runtime claims it without handing the text over, and gives the text only when another app
//! (or a middle click here) asks for it (`serve_primary`). What's selected is read as it's
//! selected, so a paste gives that text even after the selection collapsed, moved or was edited,
//! unless it reaches rows a virtual list hasn't built: that one is claimed with a key of its ends
//! and built when asked for, from what's selected then, so Select All over a long virtual list
//! builds no row until someone pastes. The Wayland `zwp_primary_selection_v1` backend and arboard fallback worker
//! live in `platform/wayland/primary_selection` and `clipboard/primary.rs`; arboard takes the
//! text up front, so on X11 it's built when claimed.
use std::hash::BuildHasher;

use super::*;
use crate::clipboard::tx::PrimaryProvider;

/// What the primary selection, while ours, is read from when asked for.
#[derive(Clone, Default)]
enum Offer {
    #[default]
    None,
    /// The text selected, read as it was selected.
    Text(std::rc::Rc<str>),
    /// Selectable text reaching rows a virtual list hasn't built, read when asked for.
    Selection,
    /// An app's own selection (`Tx::offer_primary_selection`).
    #[cfg_attr(not(any(target_os = "linux", any(test, feature = "test-helpers"))), allow(dead_code))]
    App(PrimaryProvider),
    /// An app's own multi-MIME offer (`Tx::offer_primary_selection_formats`).
    #[cfg_attr(not(any(target_os = "linux", any(test, feature = "test-helpers"))), allow(dead_code))]
    Formats(rune_transfer::ClipboardOffer),
}

/// What the runtime asks of the primary selection, for the clipboard's flush to take.
#[derive(Default)]
#[doc(hidden)] pub struct PrimarySelection {
    /// A pointer release or keyboard selection changed what's selected: coalesced once per frame.
    pending: bool,
    /// A key of the selection last claimed (its texts' paths and ends, never the text), so a
    /// click that leaves the selection as it was claims nothing. Cleared by
    /// [`RuntimeCore::primary_selection_lost`] when another app takes primary selection.
    claimed: Option<u64>,
    offer: Offer,
    /// Take the selection: the flush claims it from the backend, without the text.
    #[doc(hidden)] pub claim: bool,
    /// Pending multi-MIME offer for the flush to publish to `PRIMARY`.
    #[doc(hidden)] pub pending_offer: Option<rune_transfer::ClipboardOffer>,
    /// The backend's source for our claim, which a request for its text names.
    #[doc(hidden)] pub source: Option<u64>,
    /// The text was asked for: the host builds it (`serve_primary`).
    #[doc(hidden)] pub wanted: bool,
    /// The text built for that request, for the flush to hand over; empty when there was none.
    #[doc(hidden)] pub served: Option<String>,
    /// The text field a middle click pastes it into.
    #[doc(hidden)] pub paste: Option<String>,
}

impl RuntimeCore {
    /// The primary button came up.
    #[doc(hidden)] pub fn primary_released(&mut self) {
        self.edit.primary.pending = true;
    }

    /// A keyboard selection (Shift+Arrows, Ctrl+A) changed what is selected.
    #[doc(hidden)] pub fn primary_selection_changed(&mut self) {
        self.edit.primary.pending = true;
    }

    /// Called when the compositor cancels our owned primary-selection source so re-selecting
    /// identical text publishes it again.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn primary_selection_lost(&mut self) {
        self.edit.primary.claimed = None;
        self.edit.primary.source = None;
        self.edit.primary.claim = false;
        if let Some(prev) = self.edit.primary.pending_offer.take() { prev.fire_lost(); }
        self.edit.primary.wanted = false;
        self.edit.primary.served = None;
    }

    /// Once per frame, after pointer releases and keyboard selection updates have landed:
    /// claims the primary selection for what's selected, if non-empty and changed.
    #[cfg_attr(not(any(target_os = "linux", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn note_primary_selection_impl(&mut self, app: &mut dyn AppDriver) {
        if !std::mem::take(&mut self.edit.primary.pending) { return; }
        let Some((key, offer)) = self.primary_offer(app) else { return };
        if self.edit.primary.claimed == Some(key) { return; }
        if let Some(prev) = self.edit.primary.pending_offer.take() { prev.fire_lost(); }
        self.edit.primary.claimed = Some(key);
        self.edit.primary.offer = offer;
        self.edit.primary.claim = true;
    }

    /// What's selected, as the primary selection offers it, and its key: the text itself, keyed
    /// by its hash, or for selectable text reaching rows a virtual list hasn't built, its ends
    /// (`primary_selection_key`), read when asked for. `None` when empty or secret.
    fn primary_offer(&mut self, app: &mut dyn AppDriver) -> Option<(u64, Offer)> {
        if self.focused_input().is_none()
            && (self.selection_spans_unmounted() || self.has_virtual_document_copy_selection())
        {
            return self.primary_selection_key(app).map(|key| (key, Offer::Selection));
        }
        let text = self.primary_selection_text(app)?;
        let key = std::hash::BuildHasherDefault::<std::hash::DefaultHasher>::default().hash_one(&text);
        Some((key, Offer::Text(text.into())))
    }

    /// Plain text for a selectable-text primary selection offer: uses `El::virtual_document_copy`
    /// when one covers the selection (without building intermediate virtual rows), falling back to
    /// drawn text otherwise.
    fn primary_selectable_text(&self, app: &dyn ViewDriver) -> Option<String> {
        if let Some(text) = self.try_virtual_document_copy() {
            return (!text.is_empty()).then_some(text);
        }
        self.selected_text(app)
    }

    /// Claims the primary selection for an app's own selection, read by `provider` when asked for.
    /// What's selected here now keeps its key, so the click that ended the app's selection (or
    /// any other that leaves this one as it was) doesn't take the primary selection back; a new
    /// selection does.
    #[cfg_attr(not(any(target_os = "linux", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn offer_primary(&mut self, app: &mut dyn AppDriver, provider: PrimaryProvider) {
        if let Some(prev) = self.edit.primary.pending_offer.take() { prev.fire_lost(); }
        self.edit.primary.claimed = self.primary_offer(app).map(|(key, _)| key);
        self.edit.primary.offer = Offer::App(provider);
        self.edit.primary.claim = true;
    }

    /// Claims the primary selection for a multi-MIME `ClipboardOffer` without touching `CLIPBOARD`.
    #[cfg_attr(not(any(target_os = "linux", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn offer_primary_formats(&mut self, app: &mut dyn AppDriver, offer: rune_transfer::ClipboardOffer) {
        if let Some(prev) = self.edit.primary.pending_offer.take() { prev.fire_lost(); }
        if offer.is_empty() {
            offer.fire_lost();
            return;
        }
        self.edit.primary.claimed = self.primary_offer(app).map(|(key, _)| key);
        self.edit.primary.offer = Offer::Formats(offer.clone());
        self.edit.primary.pending_offer = Some(offer);
        self.edit.primary.claim = false;
        self.edit.primary.wanted = false;
        self.edit.primary.served = None;
    }

    /// Whether this runtime currently holds an active in-process primary selection (either an
    /// unflushed claim or a live Wayland `zwp_primary_selection_v1` source that has not been
    /// cancelled by another client).
    #[doc(hidden)] pub fn owns_in_process_primary(&mut self) -> bool {
        #[cfg(target_os = "linux")]
        if self.edit.primary.source.is_some() {
            if crate::runtime::host_hooks::wayland_primary_dispatch_pending() {
                self.primary_selection_lost();
            } else if crate::runtime::host_hooks::wayland_primary_needs_wake() {
                return true;
            }
        }
        #[cfg(all(any(test, feature = "test-helpers"), not(target_os = "linux")))]
        if self.edit.primary.source.is_some() {
            return true;
        }
        self.edit.primary.claim || self.edit.primary.pending_offer.is_some() || self.edit.primary.wanted || self.edit.primary.served.is_some()
    }

    /// Evaluates this runtime's currently offered primary selection text without touching the OS
    /// backend, returning `None` when empty.
    #[doc(hidden)] pub fn owned_primary_text(&mut self, app: &mut dyn AppDriver) -> Option<String> {
        if let Some(served) = &self.edit.primary.served {
            return (!served.is_empty()).then(|| served.clone());
        }
        let text = match self.edit.primary.offer.clone() {
            Offer::None => None,
            Offer::Text(text) => Some(text.to_string()),
            Offer::Selection => self.primary_selectable_text(app),
            Offer::App(provider) => provider.text(app.states()),
            Offer::Formats(offer) => offer.resolve_text(),
        };
        text.filter(|t| !t.is_empty())
    }

    /// The backend's `source` was asked for its text: true when it's this runtime's claim,
    /// whose host then builds it (`serve_primary`).
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn primary_text_wanted(&mut self, source: u64) -> bool {
        let ours = self.edit.primary.source == Some(source);
        if ours { self.edit.primary.wanted = true; }
        ours
    }

    /// Builds the text the primary selection was asked for, from what's offered now.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn serve_primary_impl(&mut self, app: &mut dyn AppDriver) {
        if !std::mem::take(&mut self.edit.primary.wanted) { return; }
        let text = match self.edit.primary.offer.clone() {
            Offer::None => None,
            Offer::Text(text) => Some(text.to_string()),
            // The selection, though focus has moved since (a middle click into a field).
            Offer::Selection => self.primary_selectable_text(app),
            Offer::App(provider) => provider.text(app.states()),
            Offer::Formats(offer) => offer.resolve_text(),
        };
        self.edit.primary.served = Some(text.unwrap_or_default());
    }

    /// Whether the focus is in, or under, a secure element.
    fn primary_focus_secure(&self) -> bool {
        self.focused_index().is_some_and(|i| {
            std::iter::successors(Some(i), |&p| self.tree.node(p).parent()).any(|k| self.tree.node(k).is_secure())
        })
    }

    /// A key of what's selected, without building its text: a field's path and selected range,
    /// or selectable text's ends. `None` when nothing is selected or it's secret.
    fn primary_selection_key(&self, app: &mut dyn AppDriver) -> Option<u64> {
        let hasher = std::hash::BuildHasherDefault::<std::hash::DefaultHasher>::default();
        if let Some(input) = self.focused_input() {
            if input.edit.is_secure() || self.primary_focus_secure() { return None; }
            let (a, b) = match input.access.clone() {
                Some(access) => {
                    let edit = access(app.states())?;
                    if edit.is_secure() { return None; }
                    edit.range()
                }
                None => input.edit.range(),
            };
            if a == b { return None; }
            let path = self.focused_index().map(|i| self.tree.node(i).path.as_str());
            return Some(hasher.hash_one(("field", path, a, b)));
        }
        let s = self.edit.selectable.phase.selection()?;
        if s.anchor == s.focus && s.far.is_none() { return None; }
        Some(hasher.hash_one((
            "text",
            &s.path,
            s.anchor,
            s.focus,
            s.far.as_ref().map(|f| &f.path),
            s.between,
            self.virtual_document_copy_revision(),
        )))
    }

    /// What's selected, as the primary selection gives it: a field's selection (with its pills
    /// as they copy), or selectable text's; `None` when empty or secret.
    fn primary_selection_text(&mut self, app: &mut dyn AppDriver) -> Option<String> {
        let focused_secure = self.primary_focus_secure();
        let focused = self.focused_input().map(|i| (i.edit.is_secure(), i.access.clone(), i.pill_copy_text.clone()));
        match focused {
            Some((true, _, _)) => None,
            Some((_, _, _)) if focused_secure => None,
            Some((_, Some(access), pill_copy_text)) => {
                let edit = access(app.states())?;
                if edit.is_secure() {
                    None
                } else {
                    let text = match &pill_copy_text {
                        Some(f) => edit.selected_with_pills(|id| f(id)),
                        None => edit.selected().to_owned(),
                    };
                    (!text.is_empty()).then_some(text)
                }
            }
            Some((_, None, pill_copy_text)) => {
                let input = self.focused_input()?;
                let text = match &pill_copy_text {
                    Some(f) => input.edit.selected_with_pills(|id| f(id)),
                    None => input.edit.selected().to_owned(),
                };
                (!text.is_empty()).then_some(text)
            }
            None => self.primary_selectable_text(app),
        }
    }

    /// A middle press at (x, y): on a text field that takes text, it focuses the field with its
    /// caret there and asks for the primary selection to paste. True when it did.
    #[doc(hidden)] pub fn primary_paste_down(&mut self, x: f32, y: f32) -> bool {
        let Some(i) = self.primary_target(x, y)
            .filter(|&i| self.allowed(i) && !self.subtree_exiting(i))
            .and_then(|i| self.textbox_input(i))
        else { return false };
        let blocked = std::iter::successors(Some(i), |&p| self.tree.node(p).parent()).any(|k| {
            let n = self.tree.node(k);
            n.is_secure() || n.a11y.disabled || n.a11y.more.as_ref().is_some_and(|m| m.read_only())
        });
        if blocked { return false; }
        let takes = self.tree.node(i).input.as_ref().is_some_and(|input| input.access.is_some());
        if !takes { return false; }
        self.place_caret(i, x, y);
        self.edit.primary.paste = Some(self.tree.node(i).path.to_string());
        true
    }
}
