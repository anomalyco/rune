//! Browser-only access to the focused edit, kept beside Runtime so the shell sees no nodes.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
use super::*;
#[allow(unused_imports)]
use crate::runtime::web::ext::*;

/// Paired sibling credential input in the same form/scope, exposed beside the focused field
/// inside the browser bridge's hidden `<form>` so password managers can detect login forms
/// and fill username/email and password fields simultaneously.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct CredentialPeer {
    pub key: String,
    pub secure: bool,
    pub autofill: &'static str,
    pub html_type: &'static str,
}

/// Which hidden browser text proxy mode the web bridge should activate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WebImeTarget {
    /// No editable text field or app-drawn `El::ime_cursor` is active; park hidden proxies.
    None,
    /// A built-in editable `text_input` has keyboard focus (`mirror.key` carries its path).
    Field,
    /// An app-drawn editor owns an active `El::ime_cursor` with no `text_input` focused.
    AppCursor,
}

/// Chooses the active web text-proxy target from runtime focus and IME area flags.
///
/// A focused built-in `text_input` always takes precedence (even when read-only, disabled, or
/// secure), preventing an unrelated `El::ime_cursor` from claiming the hidden textarea.
#[doc(hidden)] pub fn classify_web_ime_target(
    has_focused_input: bool,
    has_editable_focus: bool,
    has_ime_area: bool,
    has_secure_focus: bool,
) -> WebImeTarget {
    if has_editable_focus {
        WebImeTarget::Field
    } else if !has_focused_input && !has_secure_focus && has_ime_area {
        WebImeTarget::AppCursor
    } else {
        WebImeTarget::None
    }
}

/// Parses a browser `{ kind: "ime", phase, ... }` event from the hidden app-IME textarea proxy
/// into a Rune [`Ime`](crate::Ime), converting UTF-16 preedit selection offsets into validated
/// UTF-8 byte offsets (falling back to the end of `text` if an offset is out of range or splits
/// a surrogate pair).
#[doc(hidden)] pub fn parse_web_ime_event(event: &impl crate::AsRuneJson) -> Option<crate::Ime> {
    let event = event.as_serde_json();
    match event["phase"].as_str()? {
        "enabled" => Some(crate::Ime::Enabled),
        "disabled" => Some(crate::Ime::Disabled),
        "preedit" => {
            let text = event["text"].as_str().unwrap_or_default().to_owned();
            if text.is_empty() {
                return Some(crate::Ime::Preedit(String::new(), None, Vec::new()));
            }
            let utf16 = |k: &str| event[k].as_u64().and_then(|n| usize::try_from(n).ok());
            let cursor = match utf16("start").zip(utf16("end")) {
                Some((s, e)) => match byte_at(&text, s).zip(byte_at(&text, e)) {
                    Some((a, b)) => Some((a.min(b), a.max(b))),
                    None => Some((text.len(), text.len())),
                },
                None => Some((text.len(), text.len())),
            };
            Some(crate::Ime::Preedit(text, cursor, Vec::new()))
        }
        "commit" => {
            let text = event["text"].as_str().filter(|s| !s.is_empty())?.to_owned();
            Some(crate::Ime::Commit(text))
        }
        _ => None,
    }
}

/// Whether a parsed browser app-IME event should be queued into `RuntimeCore::ime`.
///
/// In-flight app compositions may still finish (`Commit`, empty `Preedit`, or `Disabled`) after
/// focus moves to a built-in `text_input`, matching native `run_ime`; stale non-empty preedits,
/// commits without an open composition, and late `Enabled` notifications are dropped so they
/// never leak into a focused `text_input`.
#[doc(hidden)] pub fn should_accept_web_ime(
    ime: &crate::Ime,
    target: WebImeTarget,
    app_composing: bool,
) -> bool {
    match ime {
        crate::Ime::Enabled => target == WebImeTarget::AppCursor,
        crate::Ime::Disabled => true,
        crate::Ime::Preedit(text, ..) => {
            target == WebImeTarget::AppCursor || (text.is_empty() && app_composing)
        }
        crate::Ime::Commit(_) => target == WebImeTarget::AppCursor || app_composing,
        crate::Ime::Select(_) => false,
    }
}

/// When a web input event should activate the browser's editing proxy (`bridge.js::activate`)
/// after its immediate frame commits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WebActivate {
    /// Leave DOM focus alone.
    Never,
    /// Activate the editing proxy (or the canvas outside document mode when no field is focused).
    Always,
    /// Activate only when the committed frame has an editable text field focused, so a mouse
    /// release handler that calls `Tx::focus` moves DOM focus to the proxy without disturbing
    /// DOM focus on ordinary releases.
    IfFieldFocused,
}

#[cfg(any(test, feature = "test-helpers"))]
impl WebActivate {
    /// Resolves whether `sync_input` should call `activate()` for the post-frame runtime state.
    /// Never steals DOM focus while a pop-up menu is open.
    #[doc(hidden)] pub fn should_activate(self, rt: &RuntimeCore) -> bool {
        if rt.popup_menu().is_some() {
            return false;
        }
        match self {
            Self::Never => false,
            Self::Always => true,
            Self::IfFieldFocused => rt.web_has_editable_focus(),
        }
    }
}

/// Resolves whether `sync_input` should invoke `activate()` for the post-frame runtime state,
/// treating an active app-drawn `El::ime_cursor` like an editable field for `IfFieldFocused`
/// while never stealing focus from an open pop-up menu.
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub fn should_activate_web(activate: WebActivate, rt: &RuntimeCore) -> bool {
    if rt.popup_menu().is_some() {
        return false;
    }
    match activate {
        WebActivate::Never => false,
        WebActivate::Always => true,
        WebActivate::IfFieldFocused => rt.web_has_text_proxy_focus(),
    }
}

/// Host actions required to reconcile the browser DOM text proxy with [`Mirror`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct WebSyncStep { pub cancel_ime: bool, pub sync_mirror: bool }

impl WebSyncStep {
    /// Combines a `web_edit_context` diff with any pending host IME reset so `cancelIme` runs first.
    #[inline]
    #[doc(hidden)] pub const fn finalize_live(changed: bool, mirror_cancel: bool, reset: bool) -> Self {
        let cancel_ime = mirror_cancel || reset;
        Self { cancel_ime, sync_mirror: changed || cancel_ime }
    }
}

/// The last context sent to the DOM. Secure text never enters this cache.
#[derive(Default)]
#[doc(hidden)] pub struct Mirror {
    pub key: String,
    pub app_ime: bool,
    pub text: String,
    /// UTF-8 byte offset in the model; DOM offsets are UTF-16 relative to this window.
    pub base: usize,
    pub anchor: u32,
    pub focus: u32,
    pub secure: bool,
    pub single_line: bool,
    pub input_mode: crate::InputMode,
    pub enter_key_hint: Option<crate::EnterKeyHint>,
    pub autofill: Option<crate::Autofill>,
    pub autocapitalize: Option<crate::Autocapitalize>,
    pub autocorrect: Option<bool>,
    pub peer: Option<CredentialPeer>,
    pub test_id: String,
    /// True after the browser mutates the hidden input outside a Rust sync (a DOM edit or a
    /// deferred composition sync), so the next diff resyncs even if the model matches the cache.
    #[doc(hidden)] pub stale: bool,
    /// True while the mirrored built-in field has an open composition (`bridge.js` `h.composing`).
    #[doc(hidden)] pub composing: bool,
    /// Set by `web_edit_context` when `cancelIme` must precede the fast-path `sync()` call.
    pending_cancel_ime: bool,
    /// True when the pending `ime_reset` came solely from an empty no-op browser preedit.
    empty_preedit_reset: bool,
}

/// Read at most 512 UTF-16 units on each side, without scanning the document prefix.
#[doc(hidden)] pub fn context_window(edit: &crate::TextEdit) -> (usize, &str, u32, u32) {
    let (a, b) = edit.range();
    let (raw_anchor, raw_focus) = if edit.anchor <= edit.focus { (a, b) } else { (b, a) };
    let mut start = a;
    let mut units = 0;
    for (i, ch) in edit.text[..a].char_indices().rev() {
        if units + ch.len_utf16() > 512 { break; }
        units += ch.len_utf16();
        start = i;
    }
    let mut end = b;
    let mut units = 0;
    for ch in edit.text[b..].chars() {
        if units + ch.len_utf16() > 512 { break; }
        units += ch.len_utf16();
        end += ch.len_utf8();
    }
    let anchor = edit.text[start..raw_anchor].encode_utf16().count() as u32;
    let focus = edit.text[start..raw_focus].encode_utf16().count() as u32;
    (start, &edit.text[start..end], anchor, focus)
}

/// UTF-16 units a window may grow by at each end to take in the rest of a line it cuts.
const LINE_MORE: usize = 2048;

/// `window` grown to whole lines at either end, where the line it cuts ends within
/// [`LINE_MORE`] more units: a screen reader reads the page's field a line at a time, so the
/// caret's lines are whole however long the draft. A longer line stays cut.
fn whole_lines<'a>(edit: &'a crate::TextEdit, (start, text, anchor, focus): (usize, &'a str, u32, u32)) -> (usize, &'a str, u32, u32) {
    let s = edit.text.as_str();
    let end = start + text.len();
    // Only as far back and on as could be taken in (4 bytes a unit at most).
    let from = s.floor_char_boundary(start.saturating_sub(LINE_MORE * 4));
    let head = match s[from..start].rfind('\n') {
        Some(p) => from + p + 1,
        None if from == 0 => 0,
        None => start,
    };
    let to = s.ceil_char_boundary((end + LINE_MORE * 4).min(s.len()));
    let tail = match s[end..to].find('\n') {
        Some(p) => end + p,
        None if to == s.len() => to,
        None => end,
    };
    let units = |a: usize, b: usize| s[a..b].encode_utf16().count();
    let head = if units(head, start) <= LINE_MORE { head } else { start };
    let tail = if units(end, tail) <= LINE_MORE { tail } else { end };
    let shift = units(head, start) as u32;
    (head, &s[head..tail], anchor + shift, focus + shift)
}

impl Mirror {
    #[doc(hidden)] pub fn invalidate(&mut self) { self.stale = true; }

    #[doc(hidden)] pub fn take_cancel_ime(&mut self) -> bool { std::mem::take(&mut self.pending_cancel_ime) }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn update(&mut self, key: &str, edit: Option<&crate::TextEdit>) -> bool {
        self.update_step(key, edit, false, crate::InputMode::Text, None, None, None, None, None, "", false, false).sync_mirror
    }

    #[allow(clippy::too_many_arguments)]
    fn update_step(
        &mut self, key: &str, edit: Option<&crate::TextEdit>, single_line: bool,
        input_mode: crate::InputMode, enter_key_hint: Option<crate::EnterKeyHint>,
        autofill: Option<crate::Autofill>, autocapitalize: Option<crate::Autocapitalize>,
        autocorrect: Option<bool>, peer: Option<CredentialPeer>, test_id: &str,
        app_ime: bool, reset: bool,
    ) -> WebSyncStep {
        self.pending_cancel_ime = false; self.empty_preedit_reset = false;
        let secure = edit.is_some_and(|e| e.is_secure());
        let now_composing = !key.is_empty() && !secure && edit.is_some_and(|e| e.is_composing());
        let was_composing = self.composing;
        let same_target = (!key.is_empty() && self.key == key && !self.app_ime && !app_ime)
            || (key.is_empty() && self.key.is_empty() && self.app_ime && app_ime);
        let (base, text, anchor, focus) = edit.filter(|_| !secure).map(|e| whole_lines(e, context_window(e))).unwrap_or((0, "", 0, 0));
        let text_same = self.base == base && self.text == text && self.secure == secure
            && self.single_line == single_line && self.input_mode == input_mode && self.autofill == autofill;
        let meta_same = self.enter_key_hint == enter_key_hint && self.autocapitalize == autocapitalize
            && self.autocorrect == autocorrect && self.peer == peer && self.test_id == test_id;
        // Keep an active same-target composition intact while its backing buffer/element matches.
        if same_target && now_composing && !reset && text_same {
            self.composing = true;
            return WebSyncStep::default();
        }
        let target_changed = !same_target && (self.key != key || self.app_ime != app_ime);
        let cancel_ime = reset || (same_target && was_composing && !now_composing)
            || (same_target && (was_composing || now_composing) && !text_same)
            || (target_changed && was_composing);
        if !cancel_ime && !self.stale && !target_changed && text_same && meta_same && self.anchor == anchor && self.focus == focus {
            self.composing = false;
            return WebSyncStep::default();
        }
        self.stale = false; self.composing = false;
        self.key.clear(); self.key.push_str(key);
        self.app_ime = app_ime;
        self.text.clear(); self.text.push_str(text);
        self.base = base; self.anchor = anchor; self.focus = focus; self.secure = secure;
        self.single_line = single_line; self.input_mode = input_mode;
        self.enter_key_hint = enter_key_hint; self.autofill = autofill;
        self.autocapitalize = autocapitalize; self.autocorrect = autocorrect;
        self.peer = peer;
        self.test_id.clear(); self.test_id.push_str(test_id);
        WebSyncStep { cancel_ime, sync_mirror: true }
    }
}

/// Reject offsets in the middle of a surrogate pair, rather than corrupting the Rust string.
#[doc(hidden)] pub fn byte_at(text: &str, utf16: usize) -> Option<usize> {
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        if units == utf16 { return Some(byte); }
        units += ch.len_utf16();
    }
    (units == utf16).then_some(text.len())
}

#[allow(dead_code)]
pub(crate) trait WebRuntimeCoreExt {
    fn web_release_needs_frame(&self) -> bool;
    fn web_focus_field(&mut self, app: &mut dyn AppDriver) -> bool;
    fn web_edit_context(&mut self, app: &mut dyn AppDriver, mirror: &mut Mirror) -> Option<bool>;
    fn web_credential_peer(&self, focused_idx: usize) -> Option<CredentialPeer>;
    fn web_has_editable_focus(&self) -> bool;
    fn web_ime_target(&self) -> WebImeTarget;
    fn web_has_app_ime(&self) -> bool;
    fn web_has_text_proxy_focus(&self) -> bool;
    fn should_defer_web_mirror_sync(&self, focus: bool, dismiss_keyboard: bool) -> bool;
    fn web_context(&self, mirror: &mut Mirror) -> bool;
    fn web_context_step(&self, mirror: &mut Mirror, reset: bool) -> WebSyncStep;
    fn web_ime<E: crate::AsRuneJson>(&mut self, app: &dyn AppDriver, event: &E, mirror: &mut Mirror) -> bool;
    #[cfg(any(test, feature = "test-helpers"))]
    fn web_field_blur(&mut self, key: &str) -> bool;
    fn web_field_blur_with_escape(&mut self, key: &str, escape: bool) -> bool;
    fn web_canvas_blur(&mut self) -> bool;
    fn web_canvas_blur_with_escape(&mut self, escape: bool) -> bool;
    fn web_key<E: crate::AsRuneJson>(&mut self, app: &mut dyn AppDriver, event: &E) -> bool;
    fn web_secure(&mut self, key: &str, text: String);
    fn web_secure_replace(&mut self, app: &mut dyn AppDriver, key: &str, text: String);
    fn web_autofill(&mut self, app: &mut dyn AppDriver, key: &str, text: String, secure: bool);
    fn web_edit<E: crate::AsRuneJson>(&mut self, app: &mut dyn AppDriver, event: &E, mirror: &mut Mirror);
}

impl WebRuntimeCoreExt for RuntimeCore {
    /// Whether a release (or an edit) left a handler that has to run inside the input's event.
    fn web_release_needs_frame(&self) -> bool {
        self.frame.queue.iter().any(Self::web_needs_event)
    }

    /// A press whose only such action focuses a text field runs that action now, as a frame
    /// would (its double click and its composition included), so the page's own field takes
    /// focus inside the press and the next key goes to it; the rest of the queue and the frame
    /// wait for the display's. False, with nothing run, when any other such action is queued or
    /// a focus is already asked for.
    fn web_focus_field(&mut self, app: &mut dyn AppDriver) -> bool {
        if self.commit.relayout || self.kbd.focus_request.is_some() || self.frame.pending.cold().is_some_and(|cold| cold.focus_to.is_some()) { return false; }
        let needs: Vec<usize> = self.frame.queue.iter().enumerate().filter(|(_, a)| Self::web_needs_event(a)).map(|(i, _)| i).collect();
        let [pos] = needs[..] else { return false };
        if !matches!(self.frame.queue.iter().nth(pos), Some(Action::Focus(..))) { return false; }
        let mut tx = self.transaction(app);
        let queued = self.frame.queue.remove_queued(pos);
        let res = self.run_action(app, queued.action, queued.press_activation, queued.mods_snapshot, &mut tx);
        self.commit.dirty |= res.ran;
        if res.shared {
            app.notify_state_changed();
        }
        merge(&mut self.frame.pending, tx);
        true
    }

    /// The focused field's context from the model, which an edit or a focus just changed, for
    /// the page's field before its next key; None when what's pending needs a whole frame now
    /// (a handler that asked for the clipboard, a link, focus or a selection).
    fn web_edit_context(&mut self, app: &mut dyn AppDriver, mirror: &mut Mirror) -> Option<bool> {
        let tx = &self.frame.pending;
        if self.web_release_needs_frame() || self.kbd.focus_request.is_some() || tx.blur || self.keyboard_dismiss_requested()
            || tx.cold().is_some_and(|cold| cold.focus_to.is_some() || cold.select.is_some() || !cold.touch_handle_ops.is_empty() || !cold.keys.is_empty() || !cold.dispatch_actions.is_empty() || cold.keymap_op.is_some()
                || cold.copy.is_some() || cold.paste > 0 || !cold.clipboard_reads.is_empty() || !cold.pick_reads.is_empty() || !cold.gpu_resource_reads.is_empty() || cold.release_damage_copy || cold.cold_trim || !cold.highlight_reads.is_empty()
                || !cold.open_urls.is_empty() || !cold.history_urls.is_empty() || !cold.open_paths.is_empty() || !cold.open_with_paths.is_empty() || !cold.url_schemes.is_empty() || !cold.file_dialogs.is_empty() || !cold.shares.is_empty() || !cold.user_presence.is_empty() || !cold.frame_captures.is_empty() || !cold.after_presented.is_empty() || !cold.anim_completions.is_empty() || !cold.popups.is_empty() || cold.field_menu_resolution.is_some() || cold.popup_menu_resolution.is_some() || !cold.drop_finishes.is_empty() || cold.clear_secret || cold.full_screen.is_some()) {
            return None;
        }
        if self.focused_input_read_only() || self.focused_input_disabled() { return None; }
        let input = self.focused_input()?;
        let access = input.access.clone()?;
        let (single_line, input_mode, enter_key_hint, autofill, autocapitalize, autocorrect) = (
            input.single_line,
            input.input_mode,
            input.enter_key_hint,
            input.autofill,
            input.autocapitalize,
            input.autocorrect,
        );
        let peer = self.focused_index().and_then(|idx| self.web_credential_peer(idx));
        let test_id = self.focused_input_test_id();
        let key = self.kbd.focus.path()?;
        let reset = self.edit.ime_reset;
        let edit = access(app.states())?;
        let step = mirror.update_step(key, Some(&*edit), single_line, input_mode, enter_key_hint, autofill, autocapitalize, autocorrect, peer, test_id, false, reset);
        if step.cancel_ime && edit.is_composing() { edit.cancel_composition(); self.commit.dirty = true; }
        mirror.pending_cancel_ime = step.cancel_ime;
        Some(step.sync_mirror)
    }

    /// Finds the paired credential sibling (username/email <-> password) in the same form or
    /// dialog scope so the browser bridge can keep both inside its hidden `<form>`.
    fn web_credential_peer(&self, focused_idx: usize) -> Option<CredentialPeer> {
        let focused = self.tree.nodes.get(focused_idx)?.input.as_deref()?;
        if matches!(focused.autofill, Some(crate::Autofill::Off | crate::Autofill::OneTimeCode)) {
            return None;
        }
        let scope = self.credential_scope(focused_idx);
        let eligible = |j: usize| -> Option<&crate::el::InputSpec> {
            if j == focused_idx { return None; }
            let node = &self.tree.nodes[j];
            if node.inert() || self.node_disabled(j) || self.is_node_read_only(j) { return None; }
            if self.credential_scope(j) != scope { return None; }
            let inp = node.input.as_deref()?;
            if inp.access.is_none() || matches!(inp.autofill, Some(crate::Autofill::Off | crate::Autofill::OneTimeCode)) {
                return None;
            }
            Some(inp)
        };
        if focused.edit.is_secure() {
            let mut best: Option<(u8, usize, CredentialPeer)> = None;
            for j in 0..self.tree.nodes.len() {
                let Some(inp) = eligible(j) else { continue };
                if inp.edit.is_secure() { continue; }
                let (prio, autofill, html_type) = match (inp.autofill, inp.input_mode) {
                    (Some(crate::Autofill::Username), crate::InputMode::Email) => (0, "username", "email"),
                    (Some(crate::Autofill::Username), _) => (0, "username", "text"),
                    (Some(crate::Autofill::Email), _) => (1, "email", "email"),
                    (None, crate::InputMode::Email) => (2, "username", "email"),
                    _ => continue,
                };
                let prefer = match &best {
                    None => true,
                    Some((bp, bi, _)) => prio < *bp || (prio == *bp && j < focused_idx && (*bi > focused_idx || j > *bi)),
                };
                if prefer {
                    best = Some((prio, j, CredentialPeer {
                        key: self.tree.nodes[j].path.to_string(),
                        secure: false,
                        autofill,
                        html_type,
                    }));
                }
            }
            best.map(|(_, _, p)| p)
        } else {
            let is_login_id = matches!(focused.autofill, Some(crate::Autofill::Username | crate::Autofill::Email))
                || focused.input_mode == crate::InputMode::Email;
            if !is_login_id { return None; }
            let mut first = None;
            for j in 0..self.tree.nodes.len() {
                let Some(inp) = eligible(j) else { continue };
                if !inp.edit.is_secure() { continue; }
                let peer = CredentialPeer {
                    key: self.tree.nodes[j].path.to_string(),
                    secure: true,
                    autofill: inp.autofill.map_or("current-password", crate::Autofill::as_html),
                    html_type: "password",
                };
                if j > focused_idx { return Some(peer); }
                if first.is_none() { first = Some(peer); }
            }
            first
        }
    }

    /// Whether Rune currently has keyboard focus on an editable text input (plain or secure),
    /// matching the condition under which [`Self::web_context`] populates `mirror.key`.
    fn web_has_editable_focus(&self) -> bool {
        !self.focused_input_read_only()
            && !self.focused_input_disabled()
            && self.focused_input().is_some_and(|i| i.access.is_some())
    }

    /// Classifies which hidden browser text proxy mode should be active for the current frame.
    fn web_ime_target(&self) -> WebImeTarget {
        classify_web_ime_target(
            self.focused_input().is_some(),
            self.web_has_editable_focus(),
            self.ime_area.is_some(),
            self.has_secure_focus(),
        )
    }

    /// Whether an app-drawn [`El::ime_cursor`](crate::El::ime_cursor) owns the web IME proxy
    /// (drawn `ime_area` present with no built-in `text_input` focused).
    fn web_has_app_ime(&self) -> bool {
        self.web_ime_target() == WebImeTarget::AppCursor
    }

    /// Whether either a built-in editable `text_input` or an app-drawn `El::ime_cursor` wants DOM
    /// focus on the hidden browser text proxy.
    fn web_has_text_proxy_focus(&self) -> bool {
        self.web_ime_target() != WebImeTarget::None
    }

    /// Whether `sync_input` must defer pushing mirror/IME updates while a finger is still down.
    #[inline]
    fn should_defer_web_mirror_sync(&self, focus: bool, dismiss_keyboard: bool) -> bool { !dismiss_keyboard && !focus && self.touching() }

    fn web_context(&self, mirror: &mut Mirror) -> bool { self.web_context_step(mirror, false).sync_mirror }

    /// Computes the mirror update and whether `cancelIme` must precede `sync` on the web bridge.
    fn web_context_step(&self, mirror: &mut Mirror, reset: bool) -> WebSyncStep {
        match self.focused_input().filter(|i| i.access.is_some() && !self.focused_input_read_only() && !self.focused_input_disabled()) {
            Some(input) => {
                let peer = self.focused_index().and_then(|idx| self.web_credential_peer(idx));
                mirror.update_step(
                    self.kbd.focus.path().unwrap_or_default(), Some(&input.edit),
                    input.single_line, input.input_mode, input.enter_key_hint, input.autofill,
                    input.autocapitalize, input.autocorrect, peer, self.focused_input_test_id(),
                    false, reset,
                )
            }
            None => mirror.update_step("", None, false, crate::InputMode::Text, None, None, None, None, None, "", self.web_has_app_ime(), reset),
        }
    }

    /// Queues a browser `{ kind: "ime", phase, ... }` event for an app-drawn `El::ime_cursor`
    /// editor when accepted by [`should_accept_web_ime`]. Returns whether an event was queued.
    fn web_ime<E: crate::AsRuneJson>(&mut self, app: &dyn AppDriver, event: &E, mirror: &mut Mirror) -> bool {
        let Some(ime) = parse_web_ime_event(event) else { return false };
        let target = self.web_ime_target();
        let app_composing = self.app_ime_composing_queued(app);
        if !should_accept_web_ime(&ime, target, app_composing) { return false; }
        // Empty preedit on `AppCursor` sets a soft reset so a newer preedit/commit during touch
        // deferral clears it without losing a hard reset (`FinishIme` or `Disabled`). Keep
        // `ime_reset` clear on `Commit` (`appImeJustEnded`) and after focus moved away.
        if target == WebImeTarget::AppCursor {
            let has_queued_finish = self.frame.queue.iter().any(|a| matches!(a, Action::FinishIme { reset_ime: true }));
            let soft_reset = !has_queued_finish && self.edit.ime_reset && mirror.empty_preedit_reset;
            let hard_reset = has_queued_finish || (self.edit.ime_reset && !soft_reset);
            match &ime {
                crate::Ime::Preedit(t, ..) if t.is_empty() => if !hard_reset { self.edit.ime_reset = true; mirror.empty_preedit_reset = true; },
                crate::Ime::Disabled if app_composing => { self.edit.ime_reset = true; mirror.empty_preedit_reset = false; }
                crate::Ime::Preedit(..) | crate::Ime::Commit(_) if soft_reset => { self.edit.ime_reset = false; mirror.empty_preedit_reset = false; }
                _ => {}
            }
        }
        self.ime(ime);
        true
    }

    /// Blurs the focused editable field when the browser's hidden input lost DOM focus externally
    /// (for example, iOS keyboard dismissal or focus moving outside the canvas). Matches `key` so
    /// a stale blur never clears a field that took focus afterwards.
    #[cfg(any(test, feature = "test-helpers"))]
    fn web_field_blur(&mut self, key: &str) -> bool {
        self.web_field_blur_with_escape(key, false)
    }

    /// Like [`Self::web_field_blur`], also firing `on_focus_exit(FocusExit::Escape)` when
    /// triggered by an unhandled `Escape` under `App::preserve_host_focus(true)`.
    fn web_field_blur_with_escape(&mut self, key: &str, escape: bool) -> bool {
        if key.is_empty() || self.kbd.focus.path() != Some(key) || self.focused_input().is_none() {
            return false;
        }
        self.frame.queue.push(Action::HostBlur(escape.then_some(crate::FocusExit::Escape)));
        true
    }

    /// Blurs any focused Rune control when the canvas lost DOM focus to an external host element
    /// under `App::preserve_host_focus(true)`.
    fn web_canvas_blur(&mut self) -> bool {
        self.web_canvas_blur_with_escape(false)
    }

    /// Like [`Self::web_canvas_blur`], also firing `on_focus_exit(FocusExit::Escape)` when
    /// triggered by an unhandled `Escape` under `App::preserve_host_focus(true)`.
    fn web_canvas_blur_with_escape(&mut self, escape: bool) -> bool {
        if !self.has_focus() {
            return false;
        }
        self.frame.queue.push(Action::HostBlur(escape.then_some(crate::FocusExit::Escape)));
        true
    }

    fn web_key<E: crate::AsRuneJson>(&mut self, app: &mut dyn AppDriver, event: &E) -> bool {
        let event = event.as_serde_json();
        let flag = |key: &str| event[key].as_bool().unwrap_or(false);
        let mods = crate::input::key_table::web_mods(flag("shift"), flag("ctrl"), flag("alt"), flag("meta"));
        let name = event["key"].as_str().unwrap_or_default();
        let code = event["code"].as_str().and_then(crate::input::key_table::physical_key_from_dom);
        let key = match crate::input::key_table::named_key_from_str(name) {
            Some(crate::Key::Media(_)) if !self.kbd.media_keys => return false,
            Some(key) => key,
            None if name == " " => crate::Key::Text(" ".into()),
            None if mods.cmd => {
                let mut chars = name.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) if !c.is_control() => {
                        let c = if !c.is_ascii() { code.and_then(crate::shortcuts::us_char).unwrap_or(c) } else { c };
                        crate::Key::Command(c.to_ascii_lowercase())
                    }
                    _ => return false,
                }
            }
            None if !self.web_has_editable_focus() || self.autoscroll_active() => {
                let mut chars = name.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) if !c.is_control() => crate::Key::Text(name.into()),
                    _ => return false,
                }
            }
            None => return false,
        };
        let base = crate::window::web_key_base_str(name, mods);
        let event_key = crate::KeyEvent { key, mods };
        let activate = event_key.key == crate::Key::Tab || !self.web_has_text_proxy_focus();
        let repeat = flag("repeat");
        if let Some(key) = code {
            // Only Space or stray non-editing keys reach here as text (ordinary field typing
            // arrives via `web_edit`), so `base` is the unmodified key when known.
            let text = match &event_key.key { crate::Key::Text(t) => Some(t.clone()), _ => None };
            let consumed_mods = crate::window::consumed_from(false, mods, text.as_deref(), base.map(String::from).as_deref());
            self.physical_then_with_modifier(app, crate::PhysicalInput::Key { key, mods, pressed: true, repeat, text, consumed_mods }, Some(event_key), base, None, None);
        } else if repeat {
            self.repeat_key(event_key);
        } else {
            self.key(event_key);
        }
        activate
    }

    fn web_secure(&mut self, key: &str, text: String) {
        let event = crate::KeyEvent { key: crate::Key::Text(text), mods: crate::Mods::default() };
        if self.kbd.focus.path() == Some(key) && self.has_secure_focus() && !self.focused_input_read_only() {
            self.key(event);
        }
    }

    /// Replaces the focused secure field's whole text as one edit (browser autofill or password
    /// manager fill). Keeps the incoming value in a `Zeroizing` buffer and writes nothing to
    /// event logs, traces or DOM mirrors.
    fn web_secure_replace(&mut self, app: &mut dyn AppDriver, key: &str, text: String) {
        let text = rune_core::zeroize::Zeroizing::new(text);
        if self.kbd.focus.path() != Some(key) || !self.has_secure_focus() || self.focused_input_read_only() { return; }
        let mut tx = self.transaction(app);
        let changed = self.with_focused(app, crate::InputCause::Replace, |edit| {
            let len = edit.text.len();
            edit.set_selection(0, len);
            edit.paste(&text)
        }, &mut tx);
        if changed { self.commit.dirty = true; }
        merge(&mut self.frame.pending, tx);
    }

    /// Applies a browser password-manager autofill that wrote to the unfocused paired credential
    /// sibling (`web_credential_peer`) in the hidden `<form>`. Validates that `key` is the
    /// active focused field's current credential peer, wipes incoming text via `Zeroizing`, and
    /// writes nothing to event logs or traces.
    fn web_autofill(&mut self, app: &mut dyn AppDriver, key: &str, text: String, secure: bool) {
        let text = rune_core::zeroize::Zeroizing::new(text);
        if key.is_empty() || self.focused_input_read_only() || self.focused_input_disabled() { return; }
        let Some(focused_idx) = self.focused_index() else { return };
        let Some(peer) = self.web_credential_peer(focused_idx) else { return };
        if peer.key != key || peer.secure != secure { return; }
        let Some(peer_idx) = self.tree.find_path(key, |_| true) else { return };
        if self.node_disabled(peer_idx) || self.is_node_read_only(peer_idx) { return; }
        let Some((access, change, selection_change, single_line, revealed_override, line_home_end_override, input_budget)) =
            self.tree.nodes[peer_idx].input.as_deref().and_then(|i| {
                if i.edit.is_secure() != secure { return None; }
                Some((
                    i.access.clone()?,
                    i.change.clone(),
                    i.selection_change.clone(),
                    i.single_line,
                    i.revealed_override,
                    i.line_home_end_override,
                    i.input_budget,
                ))
            })
        else { return };
        let Some((changed, before_sel, after_sel)) = access(app.states()).map(|edit| {
            edit.set_single_line(single_line);
            if secure && !edit.is_secure() { edit.set_secure(true); }
            if let Some(rev) = revealed_override { edit.set_revealed(rev); }
            if let Some(lhe) = line_home_end_override { edit.set_line_home_end(lhe); }
            let before = rune_core::zeroize::Zeroizing::new(edit.text.clone());
            let before_sel = (edit.anchor, edit.focus);
            let prev_budget = input_budget.map(|b| {
                let prev = edit.input_budget();
                edit.set_input_budget(Some(b));
                prev
            });
            let len = edit.text.len();
            edit.set_selection(0, len);
            drop(edit.paste(&text));
            if let Some(prev) = prev_budget {
                edit.set_input_budget(prev);
            }
            (before.as_str() != edit.text.as_str(), before_sel, (edit.anchor, edit.focus))
        }) else { return };
        let mut tx = self.transaction(app);
        if changed {
            if let Some(cb) = change { tx.with_input_cause(crate::InputCause::Replace, |tx| cb(app.states(), tx)); }
            if let Some(edit) = access(app.states()) { edit.mark_edited(); }
            self.commit.dirty = true;
        }
        if before_sel != after_sel {
            if let Some(cb) = selection_change { cb(app.states(), &mut tx); }
            self.commit.dirty = true;
        }
        merge(&mut self.frame.pending, tx);
    }

    fn web_edit<E: crate::AsRuneJson>(&mut self, app: &mut dyn AppDriver, event: &E, mirror: &mut Mirror) {
        let event = event.as_serde_json();
        let kind = event["kind"].as_str().unwrap_or_default();
        let Some(key) = event["key"].as_str() else { if kind == "edit" { mirror.invalidate(); } return; };
        let matches_focus = self.kbd.focus.path() == Some(key);
        // Browser mutated its hidden textarea, so invalidate the cached mirror even on rejection
        // or revert; skip late events naming a field already replaced in both focus and `mirror`.
        if kind == "edit" && (matches_focus || mirror.key == key || mirror.key.is_empty()) { mirror.invalidate(); }
        if !matches_focus { return; }
        let number = |k: &str| event[k].as_u64().and_then(|n| usize::try_from(n).ok());
        let has_queued_finish = self.frame.queue.iter().any(|a| matches!(a, Action::FinishIme { reset_ime: true }));
        let editable = !self.has_secure_focus() && !self.focused_input_read_only();
        let Some((base, expected)) = editable.then(|| number("base").zip(event["expected"].as_str())).flatten() else {
            if kind == "preedit" {
                if editable && !has_queued_finish && self.composing(app) {
                    let mut tx = self.transaction(app);
                    if self.with_focused(app, crate::InputCause::Other, |e| { e.cancel_composition(); EditOutcome::default() }, &mut tx) {
                        self.commit.dirty = true;
                    }
                    merge(&mut self.frame.pending, tx);
                }
                mirror.invalidate(); self.edit.ime_reset = true; mirror.empty_preedit_reset = false;
            }
            return;
        };
        // A reset latched solely by an empty no-op browser preedit (e.g. while touch deferred
        // sync) must not discard a newer preedit/commit that arrives before sync flushes.
        let soft_reset = !has_queued_finish && self.edit.ime_reset && mirror.empty_preedit_reset;
        let hard_reset = has_queued_finish || (self.edit.ime_reset && !soft_reset);
        let mirror_was_composing = mirror.composing;
        let mut tx = self.transaction(app);
        let composing_before = self.composing(app);
        let (mut reset_ime, mut empty_reset, mut invalidate_mirror, mut mirror_composing) = (None, None, false, None);
        let changed = self.with_focused(app, crate::InputCause::Other, |edit| {
            // Drop composition events from a session invalidated by a host/runtime reset; keep
            // `edit`'s preedit intact while a queued `FinishIme` awaits its commit.
            if hard_reset && (kind == "preedit" || (kind == "edit" && (mirror_was_composing || composing_before))) {
                if !has_queued_finish { edit.cancel_composition(); }
                invalidate_mirror = true; reset_ime = Some(true); empty_reset = Some(false);
                return EditOutcome::default();
            }
            // Browser edits belong to the snapshot from which its context was mirrored.
            if !edit.text.get(base..).is_some_and(|s| s.starts_with(expected)) {
                if kind == "preedit" || (kind == "edit" && composing_before) {
                    edit.cancel_composition(); invalidate_mirror = true; reset_ime = Some(true); empty_reset = Some(false);
                }
                return EditOutcome::default();
            }
            if kind == "edit" || kind == "preedit" {
                let Some((a, b)) = number("start").zip(number("end"))
                    .and_then(|(s, e)| byte_at(expected, s).zip(byte_at(expected, e))).filter(|&(a, b)| a <= b)
                else {
                    if kind == "preedit" || composing_before {
                        edit.cancel_composition(); invalidate_mirror = true; reset_ime = Some(true); empty_reset = Some(false);
                    }
                    return EditOutcome::default();
                };
                edit.ime(&Ime::Preedit(String::new(), None, Vec::new()));
                let raw = (base + a, base + b);
                edit.anchor = raw.0; edit.focus = raw.1;
                edit.snap_to_pills();
                let snapped = (edit.anchor, edit.focus) != raw;
                let text = event["text"].as_str().unwrap_or_default();
                if kind == "preedit" {
                    if text.is_empty() && a == b {
                        // Empty no-op preedit (cancel/backspace without `compositionend`): soft reset.
                        invalidate_mirror = true; reset_ime = Some(true); empty_reset = Some(true);
                    } else if text.is_empty() {
                        // Recomposition range deleted to empty: await `compositionend` intact.
                        if soft_reset { reset_ime = Some(false); empty_reset = Some(false); }
                        mirror_composing = Some(false);
                    } else {
                        if soft_reset { reset_ime = Some(false); empty_reset = Some(false); }
                        edit.ime(&Ime::Preedit(text.to_owned(), Some((text.len(), text.len())), Vec::new()));
                        mirror_composing = Some(true);
                    }
                    return EditOutcome::default();
                }
                let from = base + a;
                let expected_len = edit.text.len().saturating_sub(b - a).saturating_add(text.len());
                edit.insert_user(text);
                // Keep `insert_user`'s caret when pill snapping, `max_len`/`input_budget`
                // clamping or rejection (including equal-UTF-8-byte replacements), single-line
                // stripping, or multi-caret editing diverged from the browser's optimistic edit.
                let applied = edit.text.len() == expected_len
                    && edit.text.get(from..from.saturating_add(text.len())) == Some(text);
                if snapped || !applied {
                    return EditOutcome::default();
                }
            }
            if let Some((anchor, focus)) = number("anchor").zip(number("focus"))
                && let Some((a, f)) = byte_at(&edit.text[base..], anchor).zip(byte_at(&edit.text[base..], focus)) {
                edit.anchor = base + a; edit.focus = base + f;
                edit.snap_to_pills();
            }
            EditOutcome::default()
        }, &mut tx);
        if invalidate_mirror { mirror.invalidate(); }
        if let Some(r) = reset_ime { self.edit.ime_reset = r; }
        if let Some(er) = empty_reset { mirror.empty_preedit_reset = er; }
        if let Some(comp) = mirror_composing && mirror.key == key && !mirror.app_ime {
            mirror.composing = comp;
        }
        if composing_before || kind == "preedit" { self.kbd.ime_took_key(); }
        if changed { self.commit.dirty = true; }
        merge(&mut self.frame.pending, tx);
    }
}

trait WebRuntimeHelpers {
    fn web_needs_event(action: &Action) -> bool;
    fn credential_scope(&self, idx: usize) -> Option<usize>;
    fn focused_input_test_id(&self) -> &str;
    fn app_ime_composing_queued(&self, app: &dyn AppDriver) -> bool;
}

impl WebRuntimeHelpers for RuntimeCore {
    /// An action whose handler may ask for what a browser allows only inside the input's event
    /// (the clipboard, a new tab, a menu, a dialog) or that routes keys and focus: it runs in a
    /// frame inside that event. The rest (a move's hover, enter and leave, what a frame reports
    /// for the next: layout, visibility, rows shown, a selection's change) waits for the display.
    fn web_needs_event(action: &Action) -> bool {
        matches!(action, Action::Press(..) | Action::DoublePress(..) | Action::MiddlePress(..) | Action::ModifiedPress(..) | Action::AnyPress(..) | Action::Link(..) | Action::LinkSecondary(..)
            | Action::SecondaryPress(..) | Action::SecondaryRepost { .. } | Action::LongPress(..) | Action::LongPressDrag(..) | Action::Drag(..) | Action::DragRepeat(..) | Action::DragStart(_) | Action::DragEnd(..) | Action::EdgeDrag(..) | Action::Touch(..) | Action::GestureArena(..) | Action::Dismiss(_) | Action::ScrimWheelDismiss(_)
            | Action::FieldMenu(..) | Action::Files(_) | Action::Paste(..) | Action::ClipboardRead(..) | Action::PrimarySelectionRead(..) | Action::ClipboardFormats(..) | Action::ClipboardFormatRead(..) | Action::FileDialog(..) | Action::UserPresence(..) | Action::Key { .. }
            | Action::KeyUp(_) | Action::Keymap(_) | Action::Physical(..) | Action::Ime(..) | Action::FinishIme { .. } | Action::Focus(..) | Action::FocusControl(_) | Action::Blur | Action::HostBlur(_)
            | Action::A11y(_, crate::a11y::actions::A11yAct::CustomAction(_)))
    }

    fn credential_scope(&self, idx: usize) -> Option<usize> {
        std::iter::successors(self.tree.nodes[idx].parent(), |&p| self.tree.nodes[p].parent()).find(|&p| {
            let n = &self.tree.nodes[p];
            n.role() == "form" || n.role() == "dialog" || n.role() == "alertdialog"
        })
    }

    fn focused_input_test_id(&self) -> &str {
        self.focused_index()
            .and_then(|idx| self.tree.nodes.get(idx))
            .filter(|n| n.role() != "combobox")
            .and_then(|n| n.a11y.more.as_deref())
            .and_then(|m| m.test_id.as_deref())
            .unwrap_or("")
    }

    fn app_ime_composing_queued(&self, app: &dyn AppDriver) -> bool {
        app.has_on_ime() && self.frame.queue.iter().fold(self.app_ime_composing(app), |c, a| match a {
            Action::Ime(Ime::Preedit(s, ..)) => !s.is_empty(),
            Action::Ime(Ime::Commit(_) | Ime::Disabled) | Action::FinishIme { .. } => false,
            _ => c,
        })
    }
}
