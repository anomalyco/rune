use rune::{Color, El, Icon, RichStyle, Span, TextEdit, Tx, col, row};

use crate::{Kit, ScrollBarStyle, State, TextAreaMetrics, headless};

use super::{EditActs, editor_input, field_shell};

// `Copy` per-view builder value; boxing would heap-allocate on every view build.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy)]
enum AreaScrollBar {
    None,
    Kit,
    Styled(ScrollBarStyle),
}

/// A multi-line field (`Textarea`): 80 points tall at least, 13/1.35 type, 8 points of padding
/// (or the kit's own type and padding, `Kit::metrics.text_area`).
/// Wrap in [`crate::Field`] with `.width(None)` for a visible label and wrapped help text.
pub struct TextArea {
    edit: TextEdit,
    label: Option<String>,
    description: Option<String>,
    placeholder: String,
    width: Option<f32>,
    rows: usize,
    grow: Option<(usize, usize)>,
    max_height: Option<f32>,
    plain: bool,
    trailing: Option<El>,
    scroll_bar: AreaScrollBar,
    stick_bottom: bool,
    invalid: bool,
    read_only: bool,
    state: State,
    edits: EditActs,
    key_preview: Option<Box<dyn FnOnce(El) -> El>>,
}

impl TextArea {
    /// Protect the model like a password field. Hidden non-empty values use a fixed one-line
    /// mask. Clicks and unshifted navigation move to the end; shifted navigation selects all.
    /// Typing/paste append, or replace the whole value if selected; Backspace deletes at the
    /// end. Reveal to edit an interior position. Enter inserts a newline; Cmd/Ctrl+Enter submits.
    pub fn secure(mut self) -> Self {
        self.edits.visual(El::secure);
        self
    }
    /// Show the text without enabling undo, copy, cut, IME or accessibility text.
    /// Toggling preserves the model selection until a hidden edit or navigation occurs.
    pub fn revealed(mut self, revealed: bool) -> Self {
        self.edits.visual(move |e| e.revealed(revealed));
        self
    }
    /// Mark misspelled words and offer their suggestions in the field's menu (`El::spellcheck`).
    pub fn spellcheck(mut self, on: bool) -> Self {
        self.edits.visual(move |e| e.spellcheck(on));
        self
    }
    /// Use visual line start/end for plain `Home` and `End` (and `Shift+Home` / `Shift+End`) on
    /// macOS instead of document start/end ([`El::line_home_end`](rune::El::line_home_end)),
    /// keeping `Cmd+Home`/`Cmd+End`, `Ctrl+Home`/`Ctrl+End`, and `Cmd+Up`/`Cmd+Down` on the
    /// document's ends. Off by default (`false`).
    ///
    /// ```
    /// # use rune::TextEdit;
    /// # use rune_kit::{Kit, TextArea};
    /// # struct App { code: TextEdit }
    /// # let s = App { code: TextEdit::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// TextArea::new(&s.code).line_home_end(true).on_edit(|s: &mut App| &mut s.code).build(&k)
    /// # ;
    /// ```
    pub fn line_home_end(mut self, on: bool) -> Self {
        self.edits.visual(move |e| e.line_home_end(on));
        self
    }
    /// Insert a newline on plain `Return` instead of submitting, and submit on the platform's
    /// primary shortcut modifier plus `Return` (`⌘Return` on macOS/iOS, `Ctrl+Return` elsewhere)
    /// ([`El::return_inserts_newline`](rune::El::return_inserts_newline)). Active IME compositions
    /// still reserve `Return` to commit composition. Off by default (`false`, chat-composer
    /// semantics).
    ///
    /// ```
    /// # use rune::{TextEdit, Tx};
    /// # use rune_kit::{Kit, TextArea};
    /// # struct App { body: TextEdit }
    /// # impl App { fn send(&mut self, _: &mut Tx) {} }
    /// # let s = App { body: TextEdit::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// TextArea::new(&s.body)
    ///     .return_inserts_newline(true)
    ///     .on_edit(|s: &mut App| &mut s.body)
    ///     .on_submit(|s: &mut App, tx: &mut Tx| s.send(tx))
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn return_inserts_newline(mut self, on: bool) -> Self {
        self.edits.visual(move |e| e.return_inserts_newline(on));
        self
    }
    /// Scroll enclosing scroll viewports (including this field's internal [`Self::auto_grow`] or
    /// [`Self::max_height`] viewport) to bring the caret into view when the field gains focus
    /// ([`El::reveal_caret_on_focus`](rune::El::reveal_caret_on_focus)). Off by default (`false`).
    ///
    /// ```
    /// # use rune::TextEdit;
    /// # use rune_kit::{Kit, TextArea};
    /// # struct App { notes: TextEdit }
    /// # let s = App { notes: TextEdit::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// TextArea::new(&s.notes)
    ///     .max_height(120.0)
    ///     .reveal_caret_on_focus(true)
    ///     .on_edit(|s: &mut App| &mut s.notes)
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn reveal_caret_on_focus(mut self, on: bool) -> Self {
        self.edits.visual(move |e| e.reveal_caret_on_focus(on));
        self
    }
    pub fn new(edit: &TextEdit) -> TextArea {
        TextArea {
            edit: edit.clone(),
            label: None,
            description: None,
            placeholder: String::new(),
            width: Some(280.0),
            rows: 3,
            grow: None,
            max_height: None,
            plain: false,
            trailing: None,
            scroll_bar: AreaScrollBar::None,
            stick_bottom: false,
            invalid: false,
            read_only: false,
            state: State::Rest,
            edits: EditActs::default(),
            key_preview: None,
        }
    }
    pub fn placeholder(mut self, p: impl Into<String>) -> Self {
        self.placeholder = p.into();
        self
    }
    /// The accessible name, as [`TextInput::label`](super::TextInput::label).
    pub fn label(mut self, l: impl Into<String>) -> Self {
        self.label = Some(l.into());
        self
    }
    /// Help or a validation error for the inner editor, separate from its name, as
    /// [`TextInput::description`](super::TextInput::description). Accessibility-only (not drawn).
    ///
    /// ```
    /// # use rune::TextEdit;
    /// # use rune_kit::{Kit, TextArea};
    /// # struct App { notes: TextEdit }
    /// # let s = App { notes: TextEdit::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// TextArea::new(&s.notes).label("Notes").description("Markdown supported").build(&k)
    /// # ;
    /// ```
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
    pub fn width(mut self, w: Option<f32>) -> Self {
        self.width = w;
        self
    }
    pub fn rows(mut self, r: usize) -> Self {
        self.rows = r.max(1);
        self
    }
    /// Fit the text: at least `min_rows` lines tall, growing with each wrapped line up to
    /// `max_rows`, then scrolling inside with the caret kept in view. The height springs on
    /// the kit's control motion.
    pub fn auto_grow(mut self, min_rows: usize, max_rows: usize) -> Self {
        let min = min_rows.max(1);
        self.grow = Some((min, max_rows.max(min)));
        self
    }
    /// Cap the field's height and scroll overflowing text. With [`TextArea::auto_grow`],
    /// also stop growing at this many points of text.
    pub fn max_height(mut self, h: f32) -> Self {
        self.max_height = Some(h);
        self
    }
    /// A borderless multi-line field for sitting inside a custom container, such as a chat
    /// composer: no fill, sheen, shadow, border, hover tint or focus outline, so the surrounding
    /// container draws the box. Focus shows as the caret and selection (in a forced-colors theme,
    /// the focus outline still draws), an invalid field shows as red text, and a disabled field
    /// dims. Inner 8-point padding, `width`, `rows`, `auto_grow`, `max_height`, `trailing`,
    /// `scroll_bar` and press-anywhere focus all keep working.
    ///
    /// ```
    /// # use rune::{TextEdit, col};
    /// # use rune_kit::{Kit, TextArea};
    /// # struct App { draft: TextEdit }
    /// # let s = App { draft: TextEdit::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// col().role("textbox").fill(k.c.layer_01).radius(k.radius.lg)
    ///     .child(TextArea::new(&s.draft).plain().auto_grow(1, 8).width(None).build(&k))
    /// # ;
    /// ```
    pub fn plain(mut self) -> Self {
        self.plain = true;
        self
    }
    /// Trailing accessory element inside the field's box, anchored at the bottom-end beside the
    /// editable viewport (such as a Send or Commit button). The editor reserves width clear of
    /// the accessory, wraps and scrolls inside `auto_grow` / `max_height`, and leaves the
    /// accessory independently focusable and clickable.
    ///
    /// ```
    /// # use rune::TextEdit;
    /// # use rune_kit::{Button, Kit, TextArea};
    /// # struct App { draft: TextEdit }
    /// # impl App { fn send(&mut self) {} }
    /// # let s = App { draft: TextEdit::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// TextArea::new(&s.draft)
    ///     .auto_grow(1, 4)
    ///     .width(None)
    ///     .trailing(Button::new("Send").on_press(|s: &mut App| s.send()).build(&k))
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn trailing(mut self, e: El) -> Self {
        self.trailing = Some(e);
        self
    }
    /// Draws a kit scroll bar on the field's internal scroll viewport using
    /// [`ScrollBarStyle::from_kit`] when `on` is true, following [`rune::system_scroll_bars`].
    /// Applies when [`Self::auto_grow`] or [`Self::max_height`] creates an internal scroll
    /// viewport; otherwise a no-op. Off by default.
    ///
    /// ```
    /// # use rune::TextEdit;
    /// # use rune_kit::{Kit, TextArea};
    /// # struct App { draft: TextEdit }
    /// # let s = App { draft: TextEdit::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// TextArea::new(&s.draft).auto_grow(2, 6).scroll_bar(true).build(&k)
    /// # ;
    /// ```
    pub fn scroll_bar(mut self, on: bool) -> Self {
        self.scroll_bar = if on { AreaScrollBar::Kit } else { AreaScrollBar::None };
        self
    }
    /// Draws a scroll bar on the field's internal scroll viewport in `style`, following
    /// [`rune::system_scroll_bars`]. Applies when [`Self::auto_grow`] or [`Self::max_height`]
    /// creates an internal scroll viewport; otherwise a no-op.
    ///
    /// ```
    /// # use rune::TextEdit;
    /// # use rune_kit::{Kit, ScrollBarStyle, TextArea};
    /// # struct App { draft: TextEdit }
    /// # let s = App { draft: TextEdit::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// TextArea::new(&s.draft)
    ///     .max_height(120.0)
    ///     .scroll_bar_styled(ScrollBarStyle::from_kit(&k).always_visible())
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn scroll_bar_styled(mut self, style: ScrollBarStyle) -> Self {
        self.scroll_bar = AreaScrollBar::Styled(style);
        self
    }
    /// Keep the internal scroll viewport pinned to its bottom while at the end as lines grow or
    /// are pasted (`ScrollSpec { stick_bottom: on }`, off by default). Scrolling up detaches and
    /// preserves the scroll position until the user returns to the bottom. Applies when
    /// [`Self::auto_grow`] or [`Self::max_height`] creates an internal scroll viewport; otherwise
    /// a no-op.
    ///
    /// ```
    /// # use rune::TextEdit;
    /// # use rune_kit::{Kit, TextArea};
    /// # struct App { draft: TextEdit }
    /// # let s = App { draft: TextEdit::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// TextArea::new(&s.draft).auto_grow(1, 6).stick_bottom(true).build(&k)
    /// # ;
    /// ```
    pub fn stick_bottom(mut self, on: bool) -> Self {
        self.stick_bottom = on;
        self
    }
    pub fn animate_edit_layout(mut self) -> Self {
        self.edits.animate_edit_layout();
        self
    }
    /// See [`El::wrap_anywhere`](rune::El::wrap_anywhere).
    pub fn wrap_anywhere(mut self) -> Self {
        self.edits.visual(El::wrap_anywhere);
        self
    }
    pub fn invalid(mut self, i: bool) -> Self {
        self.invalid = i;
        self
    }
    /// Make the field read-only ([`El::read_only`](rune::El::read_only)): keeps focus, caret,
    /// keyboard and pointer navigation/selection, and Copy while refusing typing, Cut, Paste,
    /// Undo/Redo, IME, and spellcheck edits. Pair with [`Self::on_edit`] so the runtime can
    /// move the caret and selection in your [`TextEdit`].
    ///
    /// ```
    /// # use rune::TextEdit;
    /// # use rune_kit::{Kit, TextArea};
    /// # struct App { preview: TextEdit }
    /// # let s = App { preview: TextEdit::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// TextArea::new(&s.preview).read_only(true).on_edit(|s: &mut App| &mut s.preview).build(&k)
    /// # ;
    /// ```
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }
    crate::controls::state_setters!();
    pub fn on_edit<S: 'static>(mut self, f: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static) -> Self {
        self.edits.edit(f);
        self
    }
    /// Fallible [`Self::on_edit`] ([`El::on_edit_opt`](rune::El::on_edit_opt)): returning `None`
    /// drops events and focus sync for this field when its [`TextEdit`] is gone.
    pub fn on_edit_opt<S: 'static>(mut self, f: impl for<'a> Fn(&'a mut S) -> Option<&'a mut TextEdit> + 'static) -> Self {
        self.edits.edit_opt(f);
        self
    }
    pub fn on_submit<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.edits.submit(f);
        self
    }
    pub fn on_key<S: 'static>(mut self, f: impl Fn(&mut S, &rune::KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        self.edits.key(f);
        self
    }
    /// Intercept key-down events on the outer field container before [`Self::on_key`], focus
    /// navigation, and editor text handling ([`El::on_key_preview`](rune::El::on_key_preview)).
    /// Runs outermost-first while the inner editor (or a [`Self::trailing`] accessory) holds
    /// focus. Return `true` to consume the key before the editor sees it (for example, to drive a
    /// slash-command or mention popup on Up/Down/Tab/Enter). Never runs on key-up, stops at an
    /// active modal or inert boundary, and does not make the outer container focusable. Skipped
    /// when disabled.
    ///
    /// ```
    /// # use rune::{Key, KeyEvent, TextEdit, Tx};
    /// # use rune_kit::{Kit, TextArea};
    /// # struct App { draft: TextEdit, popup_open: bool }
    /// # let s = App { draft: TextEdit::default(), popup_open: false };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// TextArea::new(&s.draft)
    ///     .on_edit(|s: &mut App| &mut s.draft)
    ///     .on_key_preview(|s: &mut App, ev: &KeyEvent, _| {
    ///         s.popup_open && matches!(ev.key, Key::Up | Key::Down | Key::Tab | Key::Enter)
    ///     })
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn on_key_preview<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &rune::KeyEvent, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.key_preview = Some(Box::new(move |e: El| e.on_key_preview(f)));
        self
    }
    pub fn on_change<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.edits.change(f);
        self
    }
    field_hook_forwarders!("TextArea::new(&s.edit)");
    rich_forwarders!();

    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let disabled = self.state == State::Disabled;
        let TextAreaMetrics { style, padding } = k.text_area_metrics();
        let min_height = k.text_area_min_height();
        let red = self.invalid && !disabled && (k.invalid_text || self.plain);
        let ink = if red { c.danger.fg } else { c.text_base };
        let hint = if red { c.danger.fg } else { k.field_placeholder_color() };
        let raw = editor_input(k, &self.edit, style, ink, self.placeholder.clone(), hint).w_full();
        let field = headless::TextField::wrap(raw)
            .label_opt(self.label)
            .placeholder_text(self.placeholder)
            .description_opt(self.description)
            .disabled(disabled)
            .invalid(self.invalid)
            .read_only(self.read_only)
            .with_edits(self.edits)
            .build();
        let line = style.line_px();
        let bar_style = match self.scroll_bar {
            AreaScrollBar::None => None,
            AreaScrollBar::Kit => Some(ScrollBarStyle::from_kit(k)),
            AreaScrollBar::Styled(s) => Some(s),
        };
        let attach_bar = |viewport: El| match bar_style {
            Some(s) => crate::ScrollBar::scroll_bar_styled(viewport, s),
            None => viewport,
        };
        let (content, min_h) = if let Some((min_rows, max_rows)) = self.grow {
            let mut viewport = rune::auto_grow(field, min_rows, max_rows);
            if self.stick_bottom {
                viewport = viewport.scroll(rune::ScrollSpec::stick_bottom());
            }
            let viewport = match self.max_height {
                Some(h) => viewport.max_h(h.min(max_rows as f32 * line).max(line)),
                None => viewport,
            };
            (attach_bar(viewport), None)
        } else if let Some(h) = self.max_height {
            let max_inner = (h - 2.0 * padding).max(line);
            let min_inner = (self.rows as f32 * line).max(min_height - 2.0 * padding).min(max_inner);
            let viewport = col()
                .key("scroll")
                .w_full()
                .shrink()
                .min_h(min_inner)
                .max_h(max_inner)
                .scroll(rune::ScrollSpec { stick_bottom: self.stick_bottom })
                .child(field.animate_edit_layout());
            (attach_bar(viewport), Some(min_inner + 2.0 * padding))
        } else {
            // A <textarea rows=3>: rows of its line height plus padding, at least min_height.
            (field, Some((self.rows as f32 * line + 2.0 * padding).max(min_height)))
        };
        let mut e = if let Some(t) = self.trailing {
            headless::TextField::textbox_container(row())
                .padding(padding)
                .gap(8.0)
                .child(content.grow(1.0).shrink().min_w(0.0))
                .child(row().key("trailing").self_end().child(t))
        } else {
            headless::TextField::textbox_container(col()).padding(padding).child(content)
        };
        if let Some(h) = min_h {
            e = e.min_h(h);
        }
        e = match self.width {
            Some(w) => e.w(w),
            None => e.w_full(),
        };
        let mut e = field_shell(k, e, self.plain, self.state, self.invalid, self.edit.focused);
        if !disabled && let Some(preview) = self.key_preview {
            e = preview(e);
        }
        e
    }
}
