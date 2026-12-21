//! Text-field construction, security and editing callbacks.

use super::*;
use crate::el::layout::el_cold_setters;

mod adaptive_glyph;
mod types;

pub use adaptive_glyph::AdaptiveGlyph;
#[doc(hidden)] pub use types::InputModelFlags;
pub use types::{Autocapitalize, Autofill, EnterKeyHint, InputMode, InputSpec, MultiCaretClick, TextGeometryLine, WritingTools};

/// Which Option key acts as Alt on macOS and iOS (with a hardware keyboard) while an
/// [`El::ime_cursor`](crate::El::ime_cursor) caret holds the input method
/// ([`El::ime_option_as_alt_mode`](crate::El::ime_option_as_alt_mode)).
///
/// Mirrors winit's macOS `OptionAsAlt` (`None`, `OnlyLeft`, `OnlyRight`, `Both`). Ignored off
/// macOS and iOS.
///
/// ```
/// use rune::{OptionAsAlt, el};
///
/// let caret = el().ime_cursor().ime_option_as_alt_mode(OptionAsAlt::Left);
/// # let _ = caret;
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OptionAsAlt {
    /// Neither Option key acts as Alt: both compose the keyboard layout's characters and reach
    /// the input method as usual (the default).
    #[default]
    None,
    /// Only the left Option key acts as Alt; the right Option key keeps composing the layout's
    /// characters (such as `[` or `@` on a German keyboard).
    Left,
    /// Only the right Option key acts as Alt; the left Option key keeps composing the layout's
    /// characters.
    Right,
    /// Both Option keys act as Alt (same as `El::ime_option_as_alt(true)`).
    Both,
}

impl From<bool> for OptionAsAlt {
    #[inline]
    fn from(on: bool) -> Self {
        if on { Self::Both } else { Self::None }
    }
}

/// Content purpose hint published to the platform input method while an
/// [`El::ime_cursor`](crate::El::ime_cursor) caret holds the input method
/// ([`El::ime_purpose`](crate::El::ime_purpose)).
///
/// Mirrors winit's `ImePurpose` (`Normal`, `Password`, `Terminal`). Used on Wayland
/// (`zwp_text_input_v3.set_content_type`), where compositors and virtual keyboards adapt
/// their input behaviour to the surface (for example, KDE Plasma Keyboard skips its
/// hold-key accent popup for `Terminal` so key repeat works while IME composition stays
/// available), on macOS (where `Terminal` bypasses `NSTextInputContext` / press-and-hold
/// on idle auto-repeat `keyDown:` events so letter key repeat works while IME composition
/// stays available), and on iOS (for terminal soft-keyboard traits and held-Delete repeat).
/// Ignored on platforms that do not expose IME purpose.
///
/// ```
/// use rune::{ImePurpose, el};
///
/// let caret = el().ime_cursor().ime_purpose(ImePurpose::Terminal);
/// # let _ = caret;
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ImePurpose {
    /// Ordinary text input (the default).
    #[default]
    Normal,
    /// Password or secret input.
    Password,
    /// Terminal input.
    Terminal,
}

/// A text field showing `edit`; route edits back with `.on_edit(|s| &mut s.field)`.
///
/// Multi-line by default (see [`El::single_line`]), but multi-line layout does not imply newline
/// insertion on Return. By default, plain Return in a paragraph submits (calling [`El::on_submit`],
/// or pressing [`El::default_button`] when none is set) while Shift+Return and Option+Return
/// insert `\n` (plain Return already continues nonempty list and code blocks).
/// Editors should set [`.return_inserts_newline(true)`](El::return_inserts_newline) so plain
/// Return inserts a newline and primary+Return (`⌘Return` on macOS/iOS, `Ctrl+Return` elsewhere)
/// submits:
///
/// ```no_run
/// # use rune::{TextEdit, TextStyle, text_input};
/// # struct App { body: TextEdit }
/// # let s = App { body: TextEdit::default() };
/// let _ = text_input(&s.body, TextStyle::new(14.0, 400.0))
///     .min_h(160.0)
///     .return_inserts_newline(true)
///     .on_edit(|s: &mut App| &mut s.body);
/// ```
///
/// In rich multi-line fields, unmodified `Tab` indents list items and inserts `\t` inside code
/// blocks by default, and `Shift+Tab` outdents nested list items (releasing at depth `0` and
/// outside lists). Call [`.indent_with_tab(false)`](El::indent_with_tab) when `Tab` and
/// `Shift+Tab` should always move focus (WCAG 2.1.2).
pub fn text_input(edit: &TextEdit, style: TextStyle) -> El {
    crate::el::used::mark_edit();
    let model_flags = InputModelFlags::of(edit);
    let mut spec = if edit.is_secure() {
        let model_id = edit.model_id();
        InputSpec::evict_model_from_pool(model_id);
        crate::text::edit::hints::evict_model_edit_hints(model_id);
        Box::new(InputSpec::new(edit.view_snapshot(), model_flags))
    } else if let Some(mut pooled) = InputSpec::take_pooled(edit.model_id()) {
        edit.refresh_view_snapshot_certified_into(&mut pooled.edit);
        pooled.model_flags = model_flags; pooled.selectable = false;
        pooled
    } else {
        Box::new(InputSpec::new(edit.view_snapshot_certified(), model_flags))
    };
    // An app may have assigned `edit.text` directly: clamp stale marks, blocks and caret to it.
    spec.edit.set_single_line(false);
    spec.edit.sync_invariants();
    // `sync_input_content` borrows `spec.edit.text` directly on plain fields (certifying its
    // edit hint) and stores an exact-fit preedit `Box<str>` with a certified preedit hint while
    // composing, keeping settled multi-line paragraphs intact across IME lifecycles.
    let mut e = text(TextStr::EMPTY)
        .font(style);
    e.role = RoleTag::TEXTBOX;
    e.cold_mut().a11y.secure = spec.edit.is_secure();
    if let Some(t) = &mut e.text {
        t.wrap = true;
        t.set_wrap_anywhere(spec.edit.is_secure());
        t.redacted = spec.edit.is_secure();
        t.sync_input_content(&mut spec.edit);
        if spec.edit.is_byte_order() {
            t.set_dir(TextDir::ByteOrder);
        }
    }
    e.cold_mut().input = Some(spec);
    e.sync_input_pills();
    e.sync_input_rich();
    e
}

/// Fits a multi-line [`text_input`] to its text: `min_lines` tall at least, growing with each
/// wrapped line up to `max_lines`, then scrolling inside with the caret kept in view. The height
/// springs on the element's motion. Returns `field` inside a scroll viewport keyed `"scroll"`, so
/// key the field and attach its handlers first; any [`El::on_scroll_offset`] attached to `field`
/// is lifted onto the outer `"scroll"` viewport. A smaller `.max_h(..)` caps it in points.
#[cfg_attr(debug_assertions, track_caller)]
pub fn auto_grow(mut field: El, min_lines: usize, max_lines: usize) -> El {
    let line = field.text.as_ref().map_or(0.0, |t| t.style.line_px());
    let (min, max) = (min_lines.max(1), max_lines.max(min_lines.max(1)));
    let on_scroll_offset = field
        .handlers
        .get()
        .and_then(|h| h.rare_get())
        .is_some_and(|r| r.on_scroll_offset.is_some())
        .then(|| {
            field
                .handlers
                .get_mut_if_some()
                .and_then(|h| h.rare_mut_if_some())
                .and_then(|r| r.on_scroll_offset.take())
        })
        .flatten();
    let mut scroll = col()
        .key("scroll")
        .w_full()
        .shrink()
        .min_h(min as f32 * line)
        .max_h(max as f32 * line)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    if let Some(f) = on_scroll_offset {
        scroll.handlers.on_scroll_offset = Some(f);
    }
    scroll.child(field.animate_edit_layout())
}

/// Pins a closure to the signature [`El::on_edit`] needs, so Rust ties the returned borrow to
/// the state: `.on_edit(edit_access(move |s: &mut App| &mut s.rows[i].name))`.
pub fn edit_access<S, F: for<'a> Fn(&'a mut S) -> &'a mut TextEdit>(f: F) -> F {
    crate::el::used::mark_edit();
    f
}

impl El {
    /// The most characters this text field takes (Unicode scalar values, as PDF's `MaxLen`
    /// counts them), kept by the field itself as HTML's `maxlength`: typing past it does
    /// nothing, and a paste or an input method's commit is cut to fit, at a grapheme's edge. A
    /// composition shows in full while it's composed; only what's committed is cut. Rich paste
    /// takes the plain text. Text the app sets longer stays, only kept from growing.
    pub fn max_len(self, n: usize) -> Self {
        self.input_budget(crate::edit::InputBudget::chars(n))
    }

    el_cold_setters! {
        /// Configure a length budget on this text field (counting unit and enforcement scope).
        ///
        /// Use [`InputBudget::utf16_user`](crate::InputBudget::utf16_user) for browser HTML
        /// `maxlength` / JS `String.length` parity: UTF-16 code units (surrogate pairs such as emoji
        /// count as 2) enforced on user typing, paste, and IME commits with a shared budget across
        /// multi-caret insertions, while programmatic [`TextEdit::insert`](crate::TextEdit::insert)
        /// and active [`Ime::Preedit`](crate::Ime::Preedit) stay unrestricted.
        [input(i)] input_budget(budget: crate::edit::InputBudget) => {
            i.input_budget = Some(budget);
            i.edit.set_input_budget(Some(budget));
        };
        /// Beside [`El::on_spellcheck`], where the platform has dictionaries to choose
        /// ([`crate::spell::available_languages`]): the fields' menus add a Spellcheck Languages
        /// submenu, as Chromium's do off macOS. Picking a dictionary checks with the new choice at
        /// once ([`crate::spell::set_languages`]) and calls `f` with it, for the app to keep and
        /// pass to `set_languages` at its next launch.
        [handlers_cb1(on_spellcheck_languages)] on_spellcheck_languages<S>(
            f: impl Fn(&mut S, Vec<String>, &mut Tx) + 'static,
        );
        /// Use visual line start/end for plain `Home` and `End` (and `Shift+Home` / `Shift+End`) on
        /// macOS instead of document start/end, keeping `Cmd+Home`/`Cmd+End`, `Ctrl+Home`/`Ctrl+End`,
        /// and `Cmd+Up`/`Cmd+Down` on the document's ends. Off by default (`false`) so native macOS
        /// text navigation is unchanged; on Windows and Linux plain `Home` and `End` already move to
        /// the current visual line's edges.
        ///
        /// ```no_run
        /// # use rune::{TextEdit, TextStyle, text_input};
        /// let code = TextEdit::new("first\nsecond");
        /// let editor = text_input(&code, TextStyle::new(13.0, 400.0).mono()).line_home_end(true);
        /// ```
        [input(i)] line_home_end(on: bool) => {
            i.edit.set_line_home_end(on);
            i.line_home_end_override = Some(on);
        };
        /// Insert a newline on plain `Return` (`Key::Enter`) in a multi-line text field instead of
        /// submitting, and submit on the platform's primary shortcut modifier plus `Return`
        /// (`⌘Return` on macOS/iOS, `Ctrl+Return` elsewhere). Single-line fields still submit on
        /// `Return`, and active IME compositions keep `Return` to commit composition. Off by default
        /// (`false`, chat-composer semantics); applies as a view override without mutating app state.
        [input(i)] return_inserts_newline(on: bool) => {
            i.edit.set_return_inserts_newline(on);
            i.return_inserts_newline_override = Some(on);
        };
        /// Whether unmodified `Tab` indents rich list items (`Block::Bullet` / `Block::Numbered`)
        /// and inserts `\t` inside `Block::Code`, and `Shift+Tab` outdents nested list items,
        /// instead of moving focus. On by default (`true`); in plain paragraphs, plain-text fields,
        /// and single-line fields `Tab` and `Shift+Tab` always move focus, `Shift+Tab` also exits
        /// backward from `Block::Code` and depth-`0` list items, and `Escape` blurs the field when
        /// no composition, extra caret, popover, or modal claims it.
        ///
        /// Set to `false` so `Tab` and `Shift+Tab` always fall through to focus navigation
        /// (matching `CodeEditor::indent_with_tab(false)` and avoiding keyboard traps under WCAG
        /// 2.1.2). Callers can still indent programmatically via [`TextEdit::indent_list`] and
        /// [`TextEdit::outdent_list`], or intercept `Tab` earlier via [`El::on_key_preview`] or
        /// [`El::on_input_key`].
        [input(i)] indent_with_tab(on: bool) => i.indent_with_tab = on;
        /// Scroll enclosing scroll viewports to bring this text field's caret into view when it gains
        /// focus (via Tab, F6, [`Tx::focus`](crate::Tx::focus), `TextEdit::focused`, modal focus, a
        /// click on a clipped line, or assistive technology), matching Chrome's focus scroll for
        /// `<textarea>` and `<input>`.
        ///
        /// Off by default (`false`). A caret already inside the viewport moves nothing, and while the
        /// field keeps focus, wheel scrolling away from the caret or empty IME events leave the scroll
        /// position untouched. Respects [`El::scroll_margin`].
        ///
        /// ```no_run
        /// # use rune::{ScrollSpec, TextEdit, TextStyle, col, text_input};
        /// let edit = TextEdit::new("line 1\nline 2\nline 3");
        /// let view = col()
        ///     .h(80.0)
        ///     .scroll(ScrollSpec::default())
        ///     .child(text_input(&edit, TextStyle::new(13.0, 400.0)).reveal_caret_on_focus(true));
        /// ```
        [input(i)] reveal_caret_on_focus(on: bool) => i.reveal_caret_on_focus = on;
        /// Select all text on keyboard focus (`Tab`), `autofocus`, or programmatic focus; off by default.
        /// Pointer clicks still place the caret where clicked.
        [input(i)] select_all_on_focus(on: bool) => i.select_all_on_focus = on;
        /// Whether pressing inside an existing non-empty selection and dragging past the drag
        /// threshold starts a text drag to move or copy text within this field, into another
        /// editable text field, or out to another application. On by default (`true`); secure
        /// fields never drag selected text, and read-only fields only copy/drag out.
        [input(i)] drag_selection(on: bool) => i.drag_selection = on;
        /// Whether dropping plain text from another editable field or external application inserts
        /// it at the drop caret in this field. On by default (`true`) for editable fields; read-only
        /// and disabled fields never accept text drops. An explicit [`El::on_drop_text`] handler
        /// takes precedence for external text drops, whereas internal selection drags resolve an
        /// accepting editable field first and fall back to [`El::on_drop_text`] when disabled. Pair
        /// with [`.drag_selection(false)`](El::drag_selection) to disable all built-in text
        /// drag-and-drop on a text field.
        [input(i)] accepts_text_drop(on: bool) => i.accepts_text_drop = on;
        /// Declare that plain built-in text edits (without running any app callback) leave this
        /// field mounted with the same [`El::on_edit`] binding, edit policy ([`El::read_only`],
        /// [`El::disabled`], [`El::inert`], length budget), and key interceptors across queued
        /// events in the same frame. When `true`, consecutive plain text keys and non-empty
        /// `Ime::Commit` events coalesce their mid-queue pre-route rebuilds into a single frame
        /// commit while keeping per-event ordering and `content_revision` increments. When two or
        /// more consecutive plain text keys or `Ime::Commit` events arrive without `on_change` or
        /// `on_selection_change`, the runtime may invoke [`El::on_edit`] once and hold its
        /// `&mut TextEdit` borrow exclusively across the contiguous burst so it can publish one
        /// verified combined edit range; `on_edit` must therefore be a side-effect-free field
        /// accessor and must not expect to observe intermediate per-event revisions. Off by
        /// default (`false`) so views that derive `read_only`, `disabled`, or the binding
        /// directly from `TextEdit::text` without a callback still rebuild between queued events.
        [input(i)] coalesce_edits(on: bool) => i.coalesce_edits = on;
        /// Configure modifier+click additive multi-caret placement and dragging on this
        /// [`text_input`]. Accepts a [`MultiCaretClick`] mode or `bool` (`true` ->
        /// [`MultiCaretClick::Primary`], `false` -> [`MultiCaretClick::Off`]).
        ///
        /// Defaults to [`MultiCaretClick::Off`]. Always suppressed on [`El::secure`] fields, touch
        /// taps, and active IME composition.
        [input(i)] multi_caret_click(mode: impl Into<MultiCaretClick>) => i.multi_caret_click = mode.into();
        /// Called after a focused field's text changes, with the updated model available.
        /// Use [`TextEdit::amend_text`](crate::TextEdit::amend_text) here to shape or filter the
        /// edited text while keeping the field's undo history, active IME composition, and caret,
        /// and read [`Tx::input_cause`](crate::Tx::input_cause) to inspect what edit triggered it.
        [input_cb0(change)] on_input_change<S>(f: impl Fn(&mut S, &mut Tx) + 'static);
        /// Called after a focused text field's caret or selection (`anchor`, `focus`) changes from
        /// runtime input (arrow keys, `Home`/`End`, `Shift` navigation, `Cmd/Ctrl+A`, clicks,
        /// double/triple clicks, pointer drags, edge autoscroll, field context-menu caret moves,
        /// assistive-technology selection actions, or text edits), in the same turn before the view
        /// rebuilds.
        ///
        /// When an edit changes both the text and the caret/selection, [`El::on_input_change`] runs
        /// first and `on_input_selection` runs immediately after it. No-op moves (such as `Left` at
        /// offset 0) do not fire it, and direct app-side mutations to `TextEdit` outside runtime
        /// input do not re-trigger it.
        ///
        /// ```no_run
        /// # use rune::{TextEdit, TextStyle, text_input};
        /// # struct App { edit: TextEdit, sel: (usize, usize) }
        /// # let s = App { edit: TextEdit::new("hello"), sel: (0, 0) };
        /// let _ = text_input(&s.edit, TextStyle::new(14.0, 400.0))
        ///     .on_edit(|s: &mut App| &mut s.edit)
        ///     .on_input_selection(|s: &mut App, _tx| {
        ///         s.sel = (s.edit.anchor, s.edit.focus);
        ///     });
        /// ```
        [input_cb0(selection_change)] on_input_selection<S>(f: impl Fn(&mut S, &mut Tx) + 'static);
        /// Handle a paste into this focused text field before the editor, with every form the
        /// clipboard held ([`ClipboardContent`](crate::ClipboardContent): plain text, and sanitised
        /// HTML and RTF when the source offered them). Return true when the app took it; false lets
        /// the editor paste the plain text as usual. Without it a field pastes plain text only.
        ///
        /// ```
        /// # use rune::{TextEdit, TextStyle, text_input};
        /// # struct Chat { draft: TextEdit, draft_rich: TextEdit }
        /// # let s = Chat { draft: TextEdit::default(), draft_rich: TextEdit::new("").rich() };
        /// # let style = TextStyle::new(14.0, 400.0);
        /// # let _ =
        /// text_input(&s.draft, style).on_input_paste(|s: &mut Chat, content, _| match content.html() {
        ///     Some(html) => { s.draft_rich.paste_html(html, content.text()); true }
        ///     None => false,
        /// })
        /// # ;
        /// ```
        [input_cb1(paste)] on_input_paste<S>(
            f: impl Fn(&mut S, &crate::ClipboardContent, &mut Tx) -> bool + 'static,
        );
        /// Intercept Copy and Cut on this focused text field across both keyboard shortcuts
        /// (`Cmd/Ctrl+C`, `Cmd/Ctrl+X`) and the field's context menu. The `bool` argument is `true`
        /// for Cut and `false` for Copy.
        ///
        /// Return `Some(content)` to write it via [`Tx::copy_rich`], or queue a clipboard write on
        /// `tx` (such as [`Tx::copy_secret`] or [`Tx::copy_formats`]) and return `None` to suppress
        /// the default copy (Cut still deletes the selection and records undo); returning `None` with
        /// no queued write falls back to default copy. Skipped for secure fields and empty selections.
        ///
        /// ```no_run
        /// # use rune::{ClipboardContent, TextEdit, TextStyle, text_input};
        /// # struct App { draft: TextEdit }
        /// # let s = App { draft: TextEdit::new("hello").rich() };
        /// let _ = text_input(&s.draft, TextStyle::new(14.0, 400.0))
        ///     .on_edit(|s: &mut App| &mut s.draft)
        ///     .on_input_copy(|s: &mut App, _cut, _| {
        ///         let plain = s.draft.selected().to_uppercase();
        ///         Some(ClipboardContent::new(plain).with_html(s.draft.selected_html()))
        ///     });
        /// ```
        [input_cb1(copy)] on_input_copy<S>(
            f: impl Fn(&mut S, bool, &mut Tx) -> Option<crate::ClipboardContent> + 'static,
        );
        /// Plain-text copy/cut payload for each [`Mark::Pill`](crate::Mark::Pill) in this
        /// [`text_input`], by the pill's id (`None` falls back to the pill's display label).
        ///
        /// During Copy and Cut (both keyboard and context menu), wholly selected pills are expanded
        /// with [`TextEdit::selected_with_pills`](crate::TextEdit::selected_with_pills) for the plain
        /// clipboard representation while rich fields keep `<span data-pill="id">label</span>` in
        /// HTML so pasting back into Rune restores the pill. Defaults to `None` (copies the display
        /// label).
        ///
        /// ```no_run
        /// # use rune::{TextEdit, TextStyle, text_input};
        /// # let draft = TextEdit::new("").rich();
        /// let _ = text_input(&draft, TextStyle::new(14.0, 400.0))
        ///     .pill_copy_text(|id| id.strip_prefix("url:").map(str::to_owned));
        /// ```
        [input(i)] pill_copy_text(f: impl Fn(&str) -> Option<String> + 'static) =>
            i.pill_copy_text = Some(Rc::new(f));
        /// Handle a focused text field's key before the editor. Return true to consume it.
        [input_cb1(key)] on_input_key<S>(f: impl Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static);
        /// Set the virtual keyboard layout and input mode hint for this [`text_input`] (HTML
        /// `inputmode`). Defaults to [`InputMode::Text`].
        ///
        /// ```
        /// # use rune::{InputMode, TextEdit, TextStyle, text_input};
        /// # let edit = TextEdit::default();
        /// let _ = text_input(&edit, TextStyle::new(14.0, 400.0))
        ///     .single_line()
        ///     .input_mode(InputMode::Search);
        /// ```
        [input(i)] input_mode(mode: InputMode) => i.input_mode = mode;
        /// Set the virtual keyboard Enter/Return key action hint for this [`text_input`] (HTML
        /// `enterkeyhint`). Defaults to `None` (using `enterkeyhint="search"` when
        /// [`InputMode::Search`] is active, and omitting the attribute otherwise).
        ///
        /// ```
        /// # use rune::{EnterKeyHint, TextEdit, TextStyle, text_input};
        /// # let edit = TextEdit::default();
        /// let _ = text_input(&edit, TextStyle::new(14.0, 400.0))
        ///     .enter_key_hint(EnterKeyHint::Send);
        /// ```
        [input(i)] enter_key_hint(hint: EnterKeyHint) => i.enter_key_hint = Some(hint);
        /// Set the browser and OS autofill hint for this [`text_input`] (HTML `autocomplete`,
        /// distinct from ARIA [`El::auto_complete`]). Defaults to `None` (no explicit hint on plain
        /// fields; `"current-password"` on [`El::secure`] fields).
        ///
        /// ```
        /// # use rune::{Autofill, TextEdit, TextStyle, text_input};
        /// # let edit = TextEdit::default();
        /// let _ = text_input(&edit, TextStyle::new(14.0, 400.0))
        ///     .single_line()
        ///     .secure()
        ///     .autofill(Autofill::NewPassword);
        /// ```
        [input(i)] autofill(hint: Autofill) => i.autofill = Some(hint);
        /// Override virtual keyboard auto-capitalization for this [`text_input`] (HTML
        /// `autocapitalize`). Defaults to unset, keeping the platform default for
        /// [`El::input_mode`]. Ignored on [`El::secure`] fields.
        ///
        /// ```
        /// # use rune::{Autocapitalize, TextEdit, TextStyle, text_input};
        /// # let edit = TextEdit::default();
        /// let _ = text_input(&edit, TextStyle::new(14.0, 400.0))
        ///     .single_line()
        ///     .autocapitalize(Autocapitalize::None);
        /// ```
        [input(i)] autocapitalize(mode: Autocapitalize) => i.autocapitalize = Some(mode);
        /// Override virtual keyboard autocorrection, suggestions, and smart punctuation for this
        /// [`text_input`] (HTML `autocorrect`). Defaults to unset, keeping the platform default
        /// for [`El::input_mode`]. Ignored on [`El::secure`] fields.
        ///
        /// ```
        /// # use rune::{TextEdit, TextStyle, text_input};
        /// # let edit = TextEdit::default();
        /// let _ = text_input(&edit, TextStyle::new(14.0, 400.0))
        ///     .single_line()
        ///     .autocorrect(false);
        /// ```
        [input(i)] autocorrect(on: bool) => i.autocorrect = Some(on);
        /// Configure system Writing Tools (proofread, rewrite, summarize) for this [`text_input`].
        ///
        /// Defaults to [`WritingTools::Default`]. Automatically clamped to [`WritingTools::None`]
        /// on [`El::secure`] fields (including fields inside a secure subtree) and on non-prose
        /// [`InputMode`] values (`Email`, `Url`, `Numeric`, `Decimal`, `Tel`, `None`). Ignored
        /// on platforms without system Writing Tools.
        ///
        /// ```
        /// # use rune::{TextEdit, TextStyle, WritingTools, text_input};
        /// # let edit = TextEdit::default();
        /// let _ = text_input(&edit, TextStyle::new(14.0, 400.0))
        ///     .writing_tools(WritingTools::None);
        /// ```
        [input(i)] writing_tools(mode: WritingTools) => {
            i.writing_tools = if i.secure || i.edit.is_secure() {
                WritingTools::None
            } else {
                mode
            };
        };
        /// Configure automatic text substitutions (Smart Quotes, Smart Dashes, and system Text
        /// Replacement) for this [`text_input`]. Off by default ([`TextSubstitutions::NONE`]);
        /// automatically suppressed on [`El::secure`] password fields and non-prose
        /// [`InputMode`] values (`Email`, `Url`, `Numeric`, `Decimal`, `Tel`, `None`).
        [input(i)] text_substitutions(subs: crate::edit::TextSubstitutions) => {
            i.substitutions_override = Some(subs);
            if !i.edit.is_secure() {
                i.edit.set_substitutions(subs);
            }
        };
        /// Enable or disable Smart Quotes (`“`/`”`, `‘`/`’`) on this [`text_input`].
        /// Automatically suppressed on secure and non-prose fields.
        [input(i)] smart_quotes(on: bool) => {
            let next = i.substitutions_override.unwrap_or_else(|| i.edit.substitutions()).with_smart_quotes(on);
            i.substitutions_override = Some(next);
            if !i.edit.is_secure() {
                i.edit.set_substitutions(next);
            }
        };
        /// Enable or disable Smart Dashes (`--` -> `–`, `---` -> `—`) on this [`text_input`].
        /// Automatically suppressed on secure and non-prose fields.
        [input(i)] smart_dashes(on: bool) => {
            let next = i.substitutions_override.unwrap_or_else(|| i.edit.substitutions()).with_smart_dashes(on);
            i.substitutions_override = Some(next);
            if !i.edit.is_secure() {
                i.edit.set_substitutions(next);
            }
        };
        /// Enable or disable automatic period substitution on double-space (`"  "` -> `". "`) on
        /// this [`text_input`]. Automatically suppressed on secure and non-prose fields.
        [input(i)] smart_period(on: bool) => {
            let next = i.substitutions_override.unwrap_or_else(|| i.edit.substitutions()).with_smart_period(on);
            i.substitutions_override = Some(next);
            if !i.edit.is_secure() {
                i.edit.set_substitutions(next);
            }
        };
        /// Enable or disable system Text Replacement (e.g. macOS System Settings shortcuts such
        /// as `omw` -> `On my way!`) on this [`text_input`]. Automatically suppressed on secure
        /// and non-prose fields.
        [input(i)] text_replacement(on: bool) => {
            let next = i.substitutions_override.unwrap_or_else(|| i.edit.substitutions()).with_text_replacement(on);
            i.substitutions_override = Some(next);
            if !i.edit.is_secure() {
                i.edit.set_substitutions(next);
            }
        };
        /// Supply custom per-field text replacements (`replace` -> `with`) applied alongside
        /// system text replacements when [`El::text_replacement`] is enabled.
        [input(i)] text_replacements(
            replacements: impl IntoIterator<Item = crate::edit::TextReplacement>,
        ) => {
            let list: std::sync::Arc<[crate::edit::TextReplacement]> = replacements.into_iter().collect();
            i.text_replacements = (!list.is_empty()).then_some(list);
        };
    }

    /// On the root or around text fields: the app's spell checking setting, `on`, which the
    /// fields' menus show as a Spellcheck item with a check mark, as a browser's do. Picking it
    /// calls `f` with the setting flipped; the app keeps it and passes it to its fields'
    /// [`El::spellcheck`].
    pub fn on_spellcheck<S: 'static>(
        mut self,
        on: bool,
        f: impl Fn(&mut S, bool, &mut Tx) + 'static,
    ) -> Self {
        rune_core::render_used::mark_layer_isolation(); self.handlers.on_spellcheck =
            Some((on, Rc::new(move |s, on, tx| f(downcast::<S>(s), on, tx))));
        self
    }

    /// Mask a text element or text input before layout; disable undo, copy, cut, selection and
    /// IME composition, omit accessibility text, redact [`Debug`], bypass layout/raster caches,
    /// and zeroize owned buffers on conceal and drop.
    ///
    /// Non-empty read-only [`text`] and [`rich`] labels show a fixed twelve-bullet mask on
    /// one line, hiding their length as well as their content. Explicit labels and help must
    /// describe the field, not contain its secret value. Links and rolling text are disabled.
    /// Pair with [`revealed`](Self::revealed) to toggle plaintext display.
    pub fn secure(mut self) -> Self {
        self.cold_mut().a11y.secure = true;
        if let Some(input) = self.cold
            .get_mut_if_some()
            .and_then(|c| c.input.as_deref_mut())
        {
            InputSpec::evict_model_from_pool(input.edit.model_id());
            crate::text::edit::hints::evict_model_edit_hints(input.edit.model_id());
            input.edit.set_secure(true);
            input.edit.set_substitutions(crate::edit::TextSubstitutions::NONE);
            input.substitutions_override = Some(crate::edit::TextSubstitutions::NONE);
            input.writing_tools = WritingTools::None;
            input.adaptive_glyph = None;
            input.concealed_override = None;
            input.replacements_override = None;
            let single = input.single_line;
            let dropped: Vec<usize> = input
                .line_widgets
                .drain(..)
                .map(|w| w.child as usize)
                .collect();
            if let Some(text) = &mut self.text {
                text.redacted = true;
                text.replace_content(input.edit.display().0.into());
                if !single {
                    text.set_wrap_anywhere(true);
                }
            }
            if !dropped.is_empty() {
                self.drop_widget_children(dropped);
            }
            self.sync_input_pills();
            self.sync_input_rich();
        } else if let Some(text) = &mut self.text {
            crate::el::TextSpec::ensure_unsealed_isolates(text);
            text.redacted = true;
            text.content.materialize_owned();
            if text.selectable {
                text.selectable = false;
                text.flags
                    .set(crate::el::text_spec::TextFlags::SELECTABLE_CURSOR, false);
                if self.handlers.cursor == Some(Cursor::Text) {
                    self.handlers.cursor = None;
                }
            }
        }
        self
    }

    /// Show the plain characters of a [`secure`](Self::secure) text element or text input while
    /// keeping all other secure protections (no undo, copy, cut, selection, IME or accessibility
    /// text, redacted [`Debug`], uncached shaping/raster, and zeroized buffers). Prefer
    /// [`TextEdit::revealed`] or [`TextEdit::set_revealed`] when an input model owns the state.
    pub fn revealed(mut self, revealed: bool) -> Self {
        if let Some(input) = self
            .cold
            .get_mut_if_some()
            .and_then(|c| c.input.as_deref_mut())
        {
            input.edit.set_revealed(revealed);
            input.revealed_override = Some(revealed);
            if let Some(text) = &mut self.text {
                text.sync_input_content(&mut input.edit);
            }
            self.sync_input_pills();
            self.sync_input_rich();
        } else if let Some(text) = &mut self.text {
            text.cold.secure_revealed = revealed;
            if revealed {
                text.cold.secure_concealed = false;
            }
        }
        self
    }

    /// Like [`El::on_input_key`], preserving any previously installed input-key handler instead of
    /// overwriting it. No-op when this element is not a [`text_input`].
    ///
    /// Runs existing-first with short-circuiting on `true`, clearing any declined [`Tx::live_only`]
    /// or [`Tx::local_only`] flags before calling `f`. Zero extra `Rc` indirection when empty.
    pub fn chain_on_input_key<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static,
    ) -> Self {
        rune_core::render_used::mark_layer_isolation(); if let Some(input) = self
            .cold
            .get_mut_if_some()
            .and_then(|c| c.input.as_deref_mut())
        {
            input.key = Some(match input.key.take() {
                Some(prev) => Rc::new(move |mut s, key, tx| {
                    Tx::took(prev(s.reborrow(), key, tx), tx) || f(downcast::<S>(s), key, tx)
                }),
                None => Rc::new(move |s, key, tx| f(downcast::<S>(s), key, tx)),
            });
        }
        self
    }

    /// Like [`El::on_submit`], preserving any previously installed submit handler instead of
    /// overwriting it. No-op when this element is not a [`text_input`].
    ///
    /// Runs existing-first, reborrowing state across layers and meeting [`Tx::live_only`] /
    /// [`Tx::local_only`] flags. Zero extra `Rc` indirection when empty.
    pub fn chain_on_submit<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        rune_core::render_used::mark_layer_isolation(); if let Some(input) = self
            .cold
            .get_mut_if_some()
            .and_then(|c| c.input.as_deref_mut())
        {
            input.submit = Some(match input.submit.take() {
                Some(prev) => Rc::new(move |mut s, tx| {
                    prev(s.reborrow(), tx);
                    let flags = super::handlers::take_chain_flags(tx);
                    f(downcast::<S>(s), tx);
                    super::handlers::merge_chain_flags(tx, flags);
                }),
                None => Rc::new(move |s, tx| f(downcast::<S>(s), tx)),
            });
        }
        self
    }
}

impl El {
    /// Owned counterpart of [`text_input`]: moves an already-detached [`TextEdit`] view snapshot
    /// into the element without cloning `edit.text` a second time.
    #[doc(hidden)]
    pub fn text_input_owned(mut edit: TextEdit, style: TextStyle) -> El {
        crate::el::used::mark_edit();
        let model_flags = InputModelFlags::of(&edit);
        edit.set_single_line(false);
        edit.sync_invariants();
        let mut e = text(TextStr::EMPTY).font(style);
        e.role = RoleTag::TEXTBOX;
        e.cold_mut().a11y.secure = edit.is_secure();
        if let Some(t) = &mut e.text {
            t.wrap = true;
            t.set_wrap_anywhere(edit.is_secure());
            t.redacted = edit.is_secure();
            edit.clear_certified_text_hash();
            t.sync_input_content(&mut edit);
            if edit.is_byte_order() {
                t.set_dir(TextDir::ByteOrder);
            }
        }
        let spec = if edit.is_secure() {
            let model_id = edit.model_id();
            InputSpec::evict_model_from_pool(model_id);
            crate::text::edit::hints::evict_model_edit_hints(model_id);
            Box::new(InputSpec::new(edit, model_flags))
        } else if let Some(mut pooled) = InputSpec::take_pooled(edit.model_id()) {
            *pooled.edit = edit;
            pooled.model_flags = model_flags; pooled.selectable = false;
            pooled
        } else {
            Box::new(InputSpec::new(edit, model_flags))
        };
        e.cold_mut().input = Some(spec);
        e.sync_input_pills();
        e.sync_input_rich();
        e
    }
}

impl InputSpec {
    fn acquire_snapshot_inner(edit: &TextEdit, certify: bool) -> Box<Self> {
        crate::el::used::mark_edit();
        let model_flags = InputModelFlags::of(edit);
        let mut spec = if edit.is_secure() {
            let model_id = edit.model_id();
            Self::evict_model_from_pool(model_id);
            crate::text::edit::hints::evict_model_edit_hints(model_id);
            Box::new(Self::new(edit.view_snapshot(), model_flags))
        } else if let Some(mut pooled) = Self::take_pooled(edit.model_id()) {
            if certify { edit.refresh_view_snapshot_certified_into(&mut pooled.edit); }
            else { edit.refresh_view_snapshot_into(&mut pooled.edit); }
            pooled.model_flags = model_flags; pooled.selectable = false;
            pooled
        } else {
            let snap = if certify { edit.view_snapshot_certified() } else { edit.view_snapshot() };
            Box::new(Self::new(snap, model_flags))
        };
        spec.edit.sync_invariants();
        spec
    }

    /// Acquires a pooled [`InputSpec`] view snapshot for `edit` (non-secure) or allocates a fresh
    /// unpooled snapshot (secure or pool miss), capturing [`InputModelFlags`] before any view
    /// mutation and matching [`text_input`]'s exact pool and eviction invariants.
    ///
    /// Leaves the returned snapshot uncertified because `edit.text` is publicly mutable before
    /// [`Self::into_text_input`]; in-place same-length writes would otherwise keep the previous
    /// `(ptr, capacity, len)` and revision and feed a stale hash into paragraph layout.
    #[doc(hidden)]
    pub fn acquire_snapshot(edit: &TextEdit) -> Box<Self> {
        Self::acquire_snapshot_inner(edit, false)
    }

    /// Like [`Self::acquire_snapshot`], and certifies non-empty plain direct-display snapshots
    /// during the copy (or a fused read-only equality check on unchanged parked text).
    ///
    /// Callers must keep the returned [`InputSpec`] encapsulated and never mutate `edit.text`
    /// directly before [`Self::into_text_input`]; pool reset and refresh always re-hash live bytes.
    #[doc(hidden)]
    pub fn acquire_snapshot_certified(edit: &TextEdit) -> Box<Self> {
        Self::acquire_snapshot_inner(edit, true)
    }

    /// Wraps this [`InputSpec`] snapshot into a textbox [`El`], matching [`text_input`]'s
    /// invariants identically without re-cloning or discarding the pooled buffer.
    #[doc(hidden)]
    pub fn into_text_input(mut self: Box<Self>, style: TextStyle) -> El {
        crate::el::used::mark_edit();
        self.edit.set_single_line(false);
        self.edit.sync_invariants();
        let mut e = text(TextStr::EMPTY).font(style);
        e.role = RoleTag::TEXTBOX;
        e.cold_mut().a11y.secure = self.edit.is_secure();
        if let Some(t) = &mut e.text {
            t.wrap = true;
            t.set_wrap_anywhere(self.edit.is_secure());
            t.redacted = self.edit.is_secure();
            t.sync_input_content(&mut self.edit);
            if self.edit.is_byte_order() {
                t.set_dir(TextDir::ByteOrder);
            }
        }
        e.cold_mut().input = Some(self);
        e.sync_input_pills();
        e.sync_input_rich();
        e
    }
}

mod clone;
mod pool;

#[cfg(test)]
#[cfg(feature = "text-edit")]
mod acquire_certified_tests {
    use super::{InputSpec, TextEdit};

    #[test]
    fn acquire_snapshot_certified_certifies_and_reuses_parked_non_secure_only() {
        std::thread::spawn(|| {
            InputSpec::clear_pool();
            let mut model = TextEdit::new("alpha beta gamma\nsecond line");
            let h0 = TextEdit::hash_bytes(model.text.as_bytes());

            let fresh = InputSpec::acquire_snapshot_certified(&model);
            assert_eq!(fresh.edit.certified_text_hash(), Some(h0));
            let (ptr, cap) = (fresh.edit.text.as_ptr(), fresh.edit.text.capacity());
            InputSpec::recycle_box(model.model_id(), fresh);
            assert_eq!(InputSpec::pool_len(), 1);

            let reused = InputSpec::acquire_snapshot_certified(&model);
            assert_eq!((reused.edit.text.as_ptr(), reused.edit.text.capacity()), (ptr, cap));
            assert_eq!(reused.edit.certified_text_hash(), Some(h0));
            InputSpec::recycle_box(model.model_id(), reused);

            let uncert = InputSpec::acquire_snapshot(&model);
            assert_eq!(uncert.edit.text.as_ptr(), ptr);
            assert_eq!(uncert.edit.certified_text_hash(), None);
            InputSpec::recycle_box(model.model_id(), uncert);

            model.text.replace_range(0..1, "Z");
            let h1 = TextEdit::hash_bytes(model.text.as_bytes());
            assert_ne!(h1, h0);
            let mut updated = InputSpec::acquire_snapshot_certified(&model);
            assert_eq!(updated.edit.text.as_ptr(), ptr);
            assert_eq!(updated.edit.certified_text_hash(), Some(h1));
            updated.edit.text.replace_range(0..1, "Q");
            InputSpec::recycle_box(model.model_id(), updated);

            // In-place mutation before recycling must never survive as a stale certified hash.
            model.text.replace_range(0..1, "Q");
            let h2 = TextEdit::hash_bytes(model.text.as_bytes());
            assert_ne!(h2, h1);
            let refreshed = InputSpec::acquire_snapshot_certified(&model);
            assert_eq!(refreshed.edit.text.as_ptr(), ptr);
            assert_eq!(refreshed.edit.certified_text_hash(), Some(h2));
            InputSpec::recycle_box(model.model_id(), refreshed);

            model.set_secure(true);
            let sec = InputSpec::acquire_snapshot_certified(&model);
            assert!(sec.edit.is_secure());
            assert_eq!(sec.edit.certified_text_hash(), None);
            assert_eq!(InputSpec::pool_len(), 0);
            InputSpec::clear_pool();
        })
        .join()
        .unwrap();
    }
}
