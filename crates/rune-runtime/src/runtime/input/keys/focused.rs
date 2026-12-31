//! Focused-input inspection, IME queries, and keyboard/clipboard/URL action enqueuers on
//! [`RuntimeCore`].
use super::*;

macro_rules! queue_key_actions {
    ($($(#[$meta:meta])* $vis:vis fn $name:ident($($arg:ident: $ty:ty),*) => $action:expr;)*) => {$(
        $(#[$meta])*
        $vis fn $name(&mut self $(, $arg: $ty)*) {
            self.frame.queue.push($action);
        }
    )*};
}

impl RuntimeCore {
    /// Whether the focused field has an input method composition (preedit) open.
    #[doc(hidden)] pub fn composing(&mut self, app: &mut dyn AppDriver) -> bool {
        let Some(access) = self.focused_input().map(|i| i.access.clone()) else {
            return self.app_ime_composing(app);
        };
        match access {
            Some(access) => access(app.states()).is_some_and(|e| e.preedit().is_some()),
            None => self
                .focused_input()
                .is_some_and(|i| i.edit.preedit().is_some()),
        }
    }

    #[doc(hidden)] pub fn node_index(&self, path: &str) -> Option<usize> {
        self.tree.find_path(path, |i| {
            !self.subtree_exiting(i) && !self.subtree_unmounted(i)
        })
    }

    #[doc(hidden)] pub fn node(&self, path: &str) -> Option<&Node> {
        self.node_index(path).map(|i| self.tree.node(i))
    }

    fn input_at(&self, path: &str) -> Option<&InputSpec> {
        self.node(path)
            .and_then(|n| n.input.as_deref())
            .or_else(|| self.commit.virtual_inputs.get(path).map(Box::as_ref))
    }

    #[doc(hidden)] pub fn focused_input(&self) -> Option<&InputSpec> {
        self.input_at(self.kbd.focus.path()?)
    }

    #[doc(hidden)] pub fn focused_layout(&mut self) -> Option<TextLayout> {
        let path = self.kbd.focus.path()?;
        let s = self.env.scale;
        let i = self.node_index(path)?; let n = self.tree.node(i);
        // The field shows its edit's display text: the layout it drew is that text's. A secret
        // draws its mask, so the keys move through a layout of what it holds.
        if let Some(l) = n.text_layout().cloned().filter(|_| n.text().is_some_and(|t| !t.redacted)) {
            return Some(l);
        }
        let allow_custom = !n.has_unmasked_secret();
        let ins = self.node_inset(n);
        let nt = self.node_target(i); let (mut spec, w) = (n.text().cloned()?, nt[2] - nt[0] - ins[0] - ins[2]);
        let inp = n.input.as_ref()?;
        let is_masked = inp.edit.is_masked();
        spec.replace_content(inp.edit.display().0.into());
        let mut input = spec.as_text_input(s, false);
        input.masked_display = is_masked;
        if allow_custom && self.text.has_measurer() && spec.spans.is_empty() {
            let tw = if spec.wrap { crate::text::TextWidth::AtMost(w.max(0.0)) } else { crate::text::TextWidth::MaxContent };
            let pw = crate::runtime::commit::text_layout::plain_wrap(&spec);
            if let Some(custom) = self.text.try_layout_custom(&input, tw, pw, line_alignment(&spec), spec.exact_lines, s) {
                return Some(custom);
            }
        }
        Some(TextLayout::Single(self.text.layout_for_spec(&input, s, spec.wrap.then_some(w * s), line_alignment(&spec))))
    }

    /// Whether the currently focused element (if mounted) is marked disabled (`El::disabled`
    /// or `El::aria_disabled`) on itself or any ancestor.
    #[doc(hidden)] pub fn focused_input_disabled(&self) -> bool {
        self.focused_index().is_some_and(|i| self.node_disabled(i))
    }

    /// Whether node `i` or any of its ancestors marks it read-only (`El::read_only(true)`),
    /// or its `InputSpec` carries `read_only`.
    #[doc(hidden)] pub fn is_node_read_only(&self, i: usize) -> bool {
        if self.tree.node(i).input.as_ref().is_some_and(|inp| inp.read_only) {
            return true;
        }
        // Embedded `El::line_widget` subtrees do not inherit the host field's own `read_only`.
        let next = |&p: &usize| {
            let parent = self.tree.node(p).parent()?;
            if self.tree.node(parent).text().is_some_and(|t| !t.cold.line_widgets.is_empty()) {
                self.tree.node(parent).parent()
            } else {
                Some(parent)
            }
        };
        std::iter::successors(Some(i), next)
            .any(|k| self.tree.node(k).a11y.more.as_ref().is_some_and(|m| m.read_only()))
    }

    /// Whether the currently focused text input is read-only (`El::read_only(true)` on the field
    /// or an ancestor, including a focused field scrolled out of a virtual list).
    #[doc(hidden)] pub fn focused_input_read_only(&self) -> bool {
        match self.focused_index() {
            Some(i) => self.is_node_read_only(i),
            None => self.focused_input().is_some_and(|inp| inp.read_only),
        }
    }

    /// The focused text input when it is neither read-only nor disabled.
    fn editable_focused_input(&self) -> Option<&InputSpec> {
        if self.focused_input_read_only() || self.focused_input_disabled() {
            return None;
        }
        self.focused_input()
    }

    /// Whether a text field that takes typing currently has focus (not a read-only or disabled one).
    #[doc(hidden)] pub fn text_focused(&self) -> bool {
        self.editable_focused_input().is_some()
    }

    /// [`Self::text_focused`], given an already-resolved [`Self::focused_index`] and focus path.
    #[doc(hidden)] pub fn text_focused_at(&self, focused: Option<usize>, path: &str) -> bool {
        match focused {
            Some(i) => !self.is_node_read_only(i)
                && !self.node_disabled(i)
                && if !self.subtree_exiting(i) && !self.subtree_unmounted(i) {
                    self.tree.node(i).input.is_some()
                        || self.commit.virtual_inputs.contains_key(path)
                } else {
                    self.input_at(path).is_some()
                },
            None => self.commit.virtual_inputs.get(path).is_some_and(|inp| !inp.read_only),
        }
    }

    /// What [`Tx::focused`] reports: the focused link's id, else the focused element's key,
    /// else its path's last segment (a field in a virtual row that scrolled out has no node).
    #[doc(hidden)] pub fn focused_key(&self) -> Option<String> {
        self.focused_key_at(self.focused_index())
    }

    /// [`Self::focused_key`], given [`Self::focused_index`].
    #[doc(hidden)] pub fn focused_key_at(&self, focused: Option<usize>) -> Option<String> {
        let path = self.kbd.focus.path()?;
        if let Some(id) = focused.and_then(|i| self.edit.focused_link_id(self.tree.node(i))) {
            return Some(id);
        }
        Some(
            focused
                .and_then(|i| self.tree.node(i).key.as_deref().map(str::to_owned))
                .unwrap_or_else(|| {
                    let last = path.rsplit('/').next().unwrap_or(path);
                    element_path::decode_key_segment(last)
                        .map_or_else(|| last.to_owned(), std::borrow::Cow::into_owned)
                }),
        )
    }

    /// The focused element's index. Unlike [`Runtime::node`], this finds it while it exits.
    #[inline]
    #[doc(hidden)] pub fn focused_index(&self) -> Option<usize> {
        self.kbd.focused_index(&self.tree)
    }

    pub fn key(&mut self, ev: KeyEvent) {
        self.queue_key(ev, false);
    }

    /// Opt into hardware media transport keys (`Key::Media`). Off by default.
    #[inline]
    #[doc(hidden)] pub fn set_media_keys(&mut self, enabled: bool) {
        self.kbd.media_keys = enabled;
    }

    /// Whether this runtime accepts hardware media transport keys (`Key::Media`).
    #[inline]
    #[doc(hidden)] pub fn media_keys(&self) -> bool {
        self.kbd.media_keys
    }

    /// [`Runtime::key`]; `stage` routes it to the open playground's stage, for `Play::press`.
    #[doc(hidden)] pub fn queue_key(&mut self, ev: KeyEvent, stage: bool) {
        self.queue_key_inner(ev, stage, false);
    }

    fn queue_key_inner(&mut self, ev: KeyEvent, stage: bool, ime_commit: bool) {
        if matches!(ev.key, crate::Key::Media(_)) && !self.kbd.media_keys {
            return;
        }
        self.dismiss_help();
        // A key ends a middle-click autoscroll, and does nothing else.
        if self.pointer.autoscroll_key() {
            self.kbd.note_key_consumed(true);
            return;
        }
        // Escape cancels a held drag first, or releases an active pointer lock, and goes no further.
        if ev.key == crate::Key::Escape && (self.escape_drag() || self.release_pointer_lock()) {
            self.kbd.note_key_consumed(true);
            return;
        }
        self.pointer.hover_hold.hover_focus.note_logical_key(&ev.key);
        self.frame.queue.push(Action::Key {
            ev,
            repeat: false,
            stage,
            ime_commit,
        });
        if self.has_active_pointer_or_touch_contact()
            && let Some(q) = self.frame.queue.last_queued_mut()
        {
            q.space_suppressed = true;
        }
    }

    /// Queue an auto-repeat of a held key, as the OS sends after the first press. Handlers see
    /// `Tx::key_repeat` true for it.
    pub fn repeat_key(&mut self, ev: KeyEvent) {
        if matches!(ev.key, crate::Key::Media(_)) && !self.kbd.media_keys {
            return;
        }
        self.pointer.hover_hold.hover_focus.note_logical_key(&ev.key);
        self.frame.queue.push(Action::Key {
            ev,
            repeat: true,
            stage: false,
            ime_commit: false,
        });
    }

    /// The window went inactive mid-composition: what the composition shows becomes text, in
    /// event order, as a browser keeps it, and the field keeps focus. The platform's input
    /// method is told to drop its own copy (`ime_reset`), so it doesn't come back in the next
    /// field.
    pub fn finish_composition(&mut self) {
        self.frame.queue.push(Action::FinishIme { reset_ime: true });
        self.edit.ime_reset = true;
    }

    queue_key_actions! {
        pub fn ime(ev: Ime) => Action::Ime(ev);
        /// Commits any open composition at the input method's own request (for example Android's
        /// `InputConnection.finishComposingText`) without requesting a platform IME restart.
        #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
        #[doc(hidden)] pub fn finish_composition_from_ime() => Action::FinishIme { reset_ime: false };
        pub fn paste(text: String) => Action::Paste(crate::ClipboardContent::new(text), PasteTarget::Any);
        /// [`Runtime::paste`] with several forms, as from another app's clipboard: its HTML is
        /// sanitised as a real paste's is. For tests and scripts.
        pub fn paste_content(content: crate::ClipboardContent) => Action::Paste(content.untrusted(), PasteTarget::Any);
        #[doc(hidden)] pub fn paste_result(target: Option<String>, content: crate::ClipboardContent) => Action::Paste(content, PasteTarget::Targeted(target));
        /// Queues an Android `InputConnection.commitContent` payload bound to the originating
        /// non-secure `target` so delivery re-verifies target identity and non-secure eligibility.
        #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
        #[doc(hidden)] pub fn commit_content_paste(target: Option<String>, content: crate::ClipboardContent) => Action::Paste(content.untrusted(), PasteTarget::CommitContent(target));

        /// Queues a `Tx::open_url_then` callback with what came of its open.
        #[doc(hidden)] pub fn url_opened(f: crate::open_url::OpenedFn, result: Result<(), crate::open_url::OpenUrlError>) => Action::UrlOpened(f, result);
        /// Queues a `Tx::open_paths_with_then` or `Tx::open_with` callback with its launch outcome.
        #[doc(hidden)] pub fn open_with_done(f: crate::open_path::OpenWithFn, result: Result<(), crate::open_path::OpenPathError>) => Action::OpenWithDone(f, result);
    }

    /// Queues a `Tx::copy_then`, `Tx::copy_rich_then`, `Tx::copy_formats_then`, or
    /// `Tx::copy_image_then` callback with its write outcome, removing the callback immediately so
    /// unknown or duplicate `id`s are safe no-ops and return `false`.
    #[doc(hidden)] pub fn copy_image_result(
        &mut self,
        id: u64,
        result: Result<(), crate::CopyImageError>,
    ) -> bool {
        let Some(f) = self.edit.take_copy_image_callback(id) else {
            return false;
        };
        self.frame.queue.push(Action::CopyImageDone(f, result));
        true
    }

    /// Resolves a callback-bearing [`ClipboardWrite`](crate::ClipboardWrite) drained from
    /// [`Self::take_copy_request`], queueing its completion callback for the next frame.
    ///
    /// Unknown, already-settled, superseded, or not-yet-taken `id`s are safely ignored and return
    /// `false`. Returns `true` when a pending callback was queued for the next frame.
    #[doc(hidden)] pub fn complete_copy(
        &mut self,
        id: u64,
        result: Result<(), crate::CopyError>,
    ) -> bool {
        if self.copy_request.as_ref().and_then(crate::ClipboardWrite::id) == Some(id) {
            return false;
        }
        self.copy_image_result(id, result.map_err(Into::into))
    }

    fn is_clipboard_read_untaken(&self, id: u64) -> bool {
        self.edit
            .clipboard_read_requests
            .iter()
            .any(|req| req.id == id)
    }

    /// Queues a `Tx::read_clipboard` / `Tx::read_clipboard_erased` callback with its reply,
    /// marking it queued so unknown, wrong-kind, untaken, or duplicate `id`s are safe no-ops and
    /// return `false`.
    #[doc(hidden)] pub fn read_result(&mut self, id: u64, content: crate::ClipboardContent) -> bool {
        if self.is_clipboard_read_untaken(id) || !self.edit.mark_clipboard_read_queued(id) {
            return false;
        }
        self.frame.queue.push(Action::ClipboardRead(id, content));
        true
    }

    /// Queues a `Tx::read_primary_selection` / `Tx::read_primary_selection_erased` callback with
    /// its reply, marking it queued so unknown, wrong-kind, untaken, or duplicate `id`s are safe
    /// no-ops and return `false`.
    #[doc(hidden)] pub fn primary_read_result(&mut self, id: u64, text: Option<String>) -> bool {
        if self.is_clipboard_read_untaken(id) || !self.edit.mark_primary_read_queued(id) {
            return false;
        }
        self.frame.queue.push(Action::PrimarySelectionRead(id, text));
        true
    }

    /// Queues a `Tx::clipboard_formats` / `Tx::clipboard_formats_erased` callback with its
    /// reply, marking it queued so unknown, wrong-kind, untaken, or duplicate `id`s are safe
    /// no-ops and return `false`.
    #[doc(hidden)] pub fn formats_result(&mut self, id: u64, formats: Vec<String>) -> bool {
        if self.is_clipboard_read_untaken(id) || !self.edit.mark_clipboard_formats_read_queued(id) {
            return false;
        }
        self.frame.queue.push(Action::ClipboardFormats(id, formats));
        true
    }

    /// Queues a `Tx::read_clipboard_format` or `Tx::read_primary_selection_format` (and their
    /// `*_erased` variants) callback with its reply, marking it queued so unknown, wrong-kind,
    /// untaken, or duplicate `id`s are safe no-ops and return `false`.
    #[doc(hidden)] pub fn format_read_result(&mut self, id: u64, data: Option<Vec<u8>>) -> bool { self.format_read_result_typed(id, data.ok_or(crate::ClipboardReadError::Unavailable)) }
    #[doc(hidden)] pub fn format_read_result_typed(&mut self, id: u64, result: Result<Vec<u8>, crate::ClipboardReadError>) -> bool {
        if self.is_clipboard_read_untaken(id) || !self.edit.mark_clipboard_format_read_queued(id) { return false; }
        self.frame.queue.push(Action::ClipboardFormatRead(id, result));
        true
    }

    /// Resolves a drained `ClipboardReadKind::Content` request, sanitising any HTML via
    /// [`ClipboardContent::untrusted`](crate::ClipboardContent::untrusted).
    #[doc(hidden)] pub fn complete_clipboard_read(
        &mut self,
        id: u64,
        content: crate::ClipboardContent,
    ) -> bool {
        if self.is_clipboard_read_untaken(id) || !self.edit.mark_clipboard_read_queued(id) {
            return false;
        }
        self.frame
            .queue
            .push(Action::ClipboardRead(id, content.untrusted()));
        true
    }

    /// Resolves a drained `ClipboardReadKind::Formats` request.
    #[doc(hidden)] pub fn complete_clipboard_formats(&mut self, id: u64, formats: Vec<String>) -> bool {
        self.formats_result(id, formats)
    }

    /// Resolves a drained `ClipboardReadKind::Format` or
    /// `ClipboardReadKind::PrimarySelectionFormat` request.
    #[doc(hidden)] pub fn complete_clipboard_format_read(
        &mut self,
        id: u64,
        data: Option<Vec<u8>>,
    ) -> bool {
        self.format_read_result(id, data)
    }

    /// Resolves a drained `ClipboardReadKind::PrimarySelection` request.
    #[doc(hidden)] pub fn complete_primary_selection_read(
        &mut self,
        id: u64,
        text: Option<String>,
    ) -> bool {
        self.primary_read_result(id, text)
    }

    /// Resolves any drained [`ClipboardReadRequest`](crate::ClipboardReadRequest) by `id` with
    /// its empty/unavailable value (`ClipboardContent::default()`, `Vec::new()`, or `None`).
    #[doc(hidden)] pub fn complete_clipboard_read_empty(&mut self, id: u64) -> bool {
        if self.is_clipboard_read_untaken(id) {
            return false;
        }
        if self.edit.mark_clipboard_read_queued(id) {
            self.frame
                .queue
                .push(Action::ClipboardRead(id, crate::ClipboardContent::default()));
            true
        } else if self.edit.mark_clipboard_formats_read_queued(id) {
            self.frame.queue.push(Action::ClipboardFormats(id, Vec::new()));
            true
        } else if self.edit.mark_primary_read_queued(id) {
            self.frame.queue.push(Action::PrimarySelectionRead(id, None));
            true
        } else if self.edit.mark_clipboard_format_read_queued(id) {
            self.frame.queue.push(Action::ClipboardFormatRead(id, Err(crate::ClipboardReadError::Unavailable)));
            true
        } else {
            false
        }
    }

    #[doc(hidden)] pub fn app_paste_handler(&self) -> Option<crate::el::PasteFn> {
        self.tree
            .get_node(self.modal_tab_scope().unwrap_or_else(|| self.app_root()))?
            .handlers
            .on_paste
            .clone()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn accepts_paste(&self) -> bool {
        self.paste_target().is_some() || self.app_paste_handler().is_some()
    }

    #[doc(hidden)] pub fn paste_target(&self) -> Option<String> {
        self.editable_focused_input()
            .filter(|i| i.access.is_some())
            .and_then(|_| self.kbd.focus.owned())
    }

    /// What the paste target hears: every form, images too, for a field with
    /// `on_input_paste` or a root `on_paste_content` handler; text, HTML and RTF for a rich
    /// [`TextEdit`](crate::TextEdit); only the clipboard's text for anything else (including a
    /// plain field or a plain `on_paste`).
    #[doc(hidden)] pub fn paste_forms(&self, target: Option<&str>) -> crate::clipboard::Forms {
        use crate::clipboard::Forms;
        match target {
            Some(path) => match self.input_at(path) {
                Some(input) if input.paste.is_some() => Forms::All,
                Some(input) if input.edit.is_rich() && !input.edit.is_secure() => Forms::Rich,
                _ => Forms::Text,
            },
            None if self.app_paste_handler().is_some_and(|p| p.rich) => Forms::All,
            None => Forms::Text,
        }
    }

    /// Whether the currently focused field or node is secure (`TextEdit::is_secure`, inside an
    /// [`El::secure`](crate::El::secure) subtree, or carrying inherited `El::secure` ancestry on
    /// an offscreen virtual input).
    #[inline]
    #[doc(hidden)] pub fn focused_ime_is_secure(&self) -> bool {
        self.focused_input().is_some_and(|i| i.edit.is_secure() || i.secure)
            || self.focused_index().is_some_and(|idx| self.tree.node_is_secure(idx))
            || self.virtual_focus_is_secure() || self.shared_popup_ime_secure()
    }

    /// The active input method's cursor or preedit area in view points (`[x, y, width, height]`),
    /// or `None` when no editable text field (or [`El::ime_cursor`](crate::El::ime_cursor)) owns
    /// the input method, or when the focused field is secure or inside an
    /// [`El::secure`](crate::El::secure) subtree.
    #[inline]
    #[doc(hidden)] pub fn ime_area(&self) -> Option<[f32; 4]> {
        self.resolve_ime_area()
    }

    /// The active input method's cursor or preedit area in window points
    /// (`[x, y, width, height]`), converted via [`RuntimeCore::to_window`].
    #[inline]
    #[doc(hidden)] pub fn window_ime_area(&self) -> Option<[f32; 4]> {
        if let Some(area) = self.shared_popup_ime_area() { return area; }
        self.ime_area().map(|a| self.to_window(a))
    }

    /// Whether the active [`El::ime_cursor`](crate::El::ime_cursor) treats Option/Alt as Alt
    /// (`OptionAsAlt::None` when none is active or focused IME is secure).
    #[inline]
    #[doc(hidden)] pub fn ime_option_as_alt(&self) -> crate::OptionAsAlt {
        if let Some(v) = self.shared_popup_ime_option_as_alt() { return v; }
        if self.focused_ime_is_secure() {
            return crate::OptionAsAlt::None;
        }
        self.edit.ime_option_as_alt
    }

    /// The content purpose hint advertised by the active
    /// [`El::ime_cursor`](crate::El::ime_cursor) (`ImePurpose::Normal` when none is active or
    /// focused IME is secure).
    #[inline]
    #[doc(hidden)] pub fn ime_purpose(&self) -> crate::ImePurpose {
        if let Some(v) = self.shared_popup_ime_purpose() { return v; }
        if self.focused_ime_is_secure() {
            return crate::ImePurpose::Normal;
        }
        self.edit.ime_purpose
    }

    /// The focused field's text around its selection, for the platform's input method.
    #[doc(hidden)] pub fn ime_text(&self) -> Option<crate::edit::ImeText> {
        if let Some(v) = self.shared_popup_ime_text() { return v; }
        if self.focused_ime_is_secure() {
            return None;
        }
        self.editable_focused_input()
            .filter(|i| !i.edit.is_secure() && !i.secure)
            .and_then(|i| i.edit.ime_text())
    }

    /// The focused field's bounded multi-line text window around its selection, keeping
    /// `prev_start` steady while the selection stays comfortably inside `IME_WINDOW_BYTES`.
    #[cfg_attr(not(any(target_os = "android", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn ime_text_window(
        &self,
        prev_start: Option<usize>,
    ) -> Option<crate::edit::ImeText> {
        if self.focused_ime_is_secure() {
            return None;
        }
        self.editable_focused_input()
            .filter(|i| !i.edit.is_secure() && !i.secure)
            .and_then(|i| {
                i.edit
                    .ime_text_window(prev_start, crate::edit::IME_WINDOW_BYTES)
            })
    }

    /// The focused field's open composition and its cursor range, for a script's tree.
    #[doc(hidden)] pub fn focused_preedit(&self) -> Option<(&str, Option<(usize, usize)>)> {
        if self.focused_ime_is_secure() {
            return None;
        }
        self.focused_input()
            .filter(|i| !i.edit.is_secure() && !i.secure)
            .and_then(|i| i.edit.preedit())
    }

    /// Whether the focused editor requires secure native keyboard input.
    pub fn has_secure_focus(&self) -> bool {
        self.focused_input().is_some_and(|i| i.edit.is_secure())
    }

    /// Whether the focused secure field currently contains non-empty text (without revealing it).
    #[cfg_attr(not(any(target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn focused_secure_nonempty(&self) -> bool {
        self.focused_ime_is_secure()
            && self.focused_input().is_some_and(|i| !i.edit.text.is_empty())
    }

    /// Editing metadata of the currently focused editable text field (plain or secure), for
    /// mobile hosts that configure a soft keyboard (`InputMode`, `single_line`, `secure`).
    /// Returns `None` when no editable field is focused, or when the focused field is read-only,
    /// disabled, authored-hidden, or exiting.
    #[cfg_attr(
        not(any(target_os = "android", target_os = "ios", target_os = "windows", any(test, feature = "test-helpers"))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn focused_editable_input(&self) -> Option<(crate::InputMode, bool, bool)> {
        let input = self
            .editable_focused_input()
            .filter(|i| i.access.is_some())?;
        if self.focused_index().is_some_and(|i| !self.can_focus(i)) {
            return None;
        }
        Some((input.input_mode, input.single_line, input.edit.is_secure() || self.focused_ime_is_secure()))
    }

    /// Routes committed soft-keyboard text into the focused secure field as `Key::Text`,
    /// keeping `TextEdit::ime` closed to composition on passwords (matching `web_secure`).
    #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn commit_secure_text(&mut self, text: String) -> bool {
        if text.is_empty()
            || !self
                .editable_focused_input()
                .is_some_and(|i| i.edit.is_secure())
        {
            return false;
        }
        self.queue_key_inner(
            crate::KeyEvent {
                key: crate::Key::Text(text),
                mods: crate::Mods::default(),
            },
            false,
            true,
        );
        true
    }

    /// Returns and clears whether a finger tap focused or re-tapped an editable text field since
    /// the last check, so mobile hosts can re-show a soft keyboard hidden by Back while the field
    /// kept focus.
    #[inline]
    #[cfg_attr(
        not(any(target_os = "android", target_os = "ios", target_os = "windows", any(test, feature = "test-helpers"))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn take_field_tap(&mut self) -> bool {
        std::mem::take(&mut self.edit.field_tap)
    }

    #[inline]
    pub fn has_focus(&self) -> bool {
        self.kbd.has_focus()
    }

    /// Whether the currently focused editable text field accepts rich/image content from
    /// Android `InputConnection.commitContent` (has an `on_input_paste` hook and is not secure).
    #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn focused_editable_accepts_content(&self) -> bool {
        self.editable_focused_input().is_some_and(|i| {
            i.access.is_some()
                && !i.edit.is_secure()
                && i.paste.is_some()
                && self
                    .focused_index()
                    .is_none_or(|idx| self.can_focus(idx) && !self.tree.node_is_secure(idx))
        })
    }

    /// Whether an active soft-keyboard target (a focused editable non-secure field with
    /// `on_input_paste`, or an app-owned `El::ime_cursor` with root `on_paste_content`) accepts
    /// rich/image payloads from Android `InputConnection.commitContent`.
    #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn accepts_commit_content(&self) -> bool {
        if self.focused_input().is_some() {
            return self.focused_editable_accepts_content();
        }
        self.ime_area.is_some() && self.app_paste_handler().is_some_and(|p| p.rich)
    }

    /// Clears the recorded acceptance flag before dispatching a synchronous paste.
    #[inline]
    #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn clear_paste_accepted(&mut self) {
        self.edit.last_paste_accepted = false;
    }

    /// Returns and clears whether the most recently dispatched `Action::Paste` was accepted.
    #[inline]
    #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn take_paste_accepted(&mut self) -> bool {
        std::mem::take(&mut self.edit.last_paste_accepted)
    }

    /// Returns and clears whether the most recently dispatched key press was consumed by Rune.
    #[inline]
    #[cfg_attr(
        not(any(target_arch = "wasm32", target_os = "android", any(test, feature = "test-helpers"))),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn take_key_consumed(&mut self) -> bool {
        self.kbd.take_key_consumed()
    }

    /// Configures whether Tab at a boundary exits Rune focus back to the host page
    /// (`App::preserve_host_focus(true)` / `WebIsland::preserve_host_focus(true)`).
    #[inline]
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn set_preserve_host_focus(&mut self, enabled: bool) {
        self.kbd.preserve_host_focus = enabled;
    }

    /// Whether host-focus preservation (and Tab boundary exit) is active on this runtime.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn preserve_host_focus(&self) -> bool {
        self.kbd.preserve_host_focus
    }

    /// Returns and clears any pending Tab boundary exit recorded by the last key dispatch.
    #[inline]
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn take_tab_exit(&mut self) -> Option<crate::FocusExit> {
        self.kbd.take_tab_exit()
    }
}

impl RuntimeCore {
    /// Like [`Self::route_key`], preserving an explicit [`crate::InputCause`] override (such as
    /// [`crate::InputCause::ImeCommit`] for secure-field IME commits routed as `Key::Text`) with a
    /// panic-safe guard so the override never leaks to later events.
    #[doc(hidden)] pub fn route_key_with_cause(
        &mut self,
        app: &mut dyn AppDriver,
        ev: &KeyEvent,
        repeat: bool,
        cause: crate::InputCause,
        one: &mut Tx,
    ) -> input::KeyOutcome {
        struct Guard<'a> {
            rt: &'a mut RuntimeCore,
            prev: Option<crate::InputCause>,
        }
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.rt.edit.key_cause_override = self.prev;
            }
        }
        let prev = self.edit.key_cause_override.replace(cause);
        let guard = Guard { rt: self, prev };
        guard.rt.route_key(app, ev, repeat, one)
    }
}

/// Maps a keyboard event routed into a focused text field to its [`crate::InputCause`].
#[doc(hidden)] pub fn key_input_cause(
    ev: &KeyEvent,
    platform: crate::KeyPlatform,
    single_line: bool,
) -> crate::InputCause {
    use crate::InputCause;
    if let Some(c) = ev.control_binding_on(platform) {
        return match c {
            'd' | 'h' | 'k' => InputCause::Delete,
            _ => InputCause::Other,
        };
    }
    if let Some(cmd) = ev.edit_command_on(platform) {
        return match cmd {
            'z' if ev.mods.shift => InputCause::Redo,
            'z' => InputCause::Undo,
            'y' if platform != crate::KeyPlatform::Mac => InputCause::Redo,
            'x' => InputCause::Cut,
            _ => InputCause::Other,
        };
    }
    match &ev.key {
        crate::edit::Key::Text(s) if !single_line && s.contains(['\r', '\n']) => {
            InputCause::LineBreak
        }
        crate::edit::Key::Text(_) | crate::edit::Key::Tab => InputCause::Typed,
        crate::edit::Key::Enter | crate::edit::Key::Right | crate::edit::Key::Down => {
            InputCause::LineBreak
        }
        crate::edit::Key::Backspace | crate::edit::Key::Delete => InputCause::Delete,
        _ => InputCause::Other,
    }
}

fn edit_cmd_cause(cmd: crate::edit::EditCmd) -> crate::InputCause {
    use crate::InputCause;
    use crate::edit::EditCmd;
    match cmd {
        EditCmd::DeleteBackward
        | EditCmd::DeleteForward
        | EditCmd::DeleteWordBackward
        | EditCmd::DeleteWordForward
        | EditCmd::DeleteToBeginningOfLine
        | EditCmd::DeleteToBeginningOfParagraph
        | EditCmd::DeleteToEndOfLine
        | EditCmd::DeleteToEndOfParagraph => InputCause::Delete,
        EditCmd::InsertNewline
        | EditCmd::InsertNewlineIgnoringFieldEditor
        | EditCmd::InsertLineBreak => InputCause::LineBreak,
        EditCmd::InsertTab | EditCmd::InsertBacktab => InputCause::Typed,
        EditCmd::Yank => InputCause::Paste,
        _ => InputCause::Other,
    }
}

/// Runs a sequence of platform [`crate::edit::EditCmd`]s in order, latching the
/// [`crate::InputCause`] of the first command that actually mutates the buffer (so a leading
/// no-op such as `DeleteBackward` at offset 0 never masks a subsequent `InsertLineBreak`).
#[doc(hidden)] pub fn apply_commands_with_cause(
    edit: &mut crate::edit::TextEdit,
    cmds: &[crate::edit::EditCmd],
    mut layout: Option<TextFlow<'_>>,
    read_only: bool,
    mut kill_buffer: Option<&mut String>,
    page_lines: usize,
) -> (EditOutcome, crate::InputCause) {
    let mut combined = EditOutcome::default();
    let mut cause = None;
    let secure = edit.is_secure();
    for &cmd in cmds {
        let rev_before = edit.content_revision();
        let fp_before = secure.then(|| edit.text_fingerprint());
        let out = edit.apply_command(
            cmd,
            layout.as_ref().map(|f| crate::text::EditFlowRef(f)),
            read_only,
            kill_buffer.as_deref_mut(),
            page_lines,
        );
        combined.submit |= out.submit;
        combined.blur |= out.blur;
        if out.copy.is_some() {
            combined.copy = out.copy;
        }
        let modified = if secure {
            fp_before != Some(edit.text_fingerprint())
        } else {
            edit.content_revision() != rev_before
        };
        if modified {
            layout = None;
            if cause.is_none() {
                cause = Some(edit_cmd_cause(cmd));
            }
        }
    }
    (combined, cause.unwrap_or(crate::InputCause::Other))
}
