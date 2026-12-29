use rune::{Color, El, Icon, RichStyle, Span, TextEdit, Tx, col, row};

use crate::{Kit, ScrollBarStyle, State, TextAreaMetrics, headless};

use super::{EditActs, editor_input_spec, field_shell};

// `Copy` per-view builder value; boxing would heap-allocate on every view build.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy)]
enum AreaScrollBar {
    None,
    Kit,
    Styled(ScrollBarStyle),
}

/// A multi-line field (`Textarea`): 80 points tall at least, 13/1.35 type, 8 points of padding
/// (or the kit's own type and padding, `Kit::metrics.text_area`). Breaks long unbroken tokens
/// inside words by default ([`El::wrap_anywhere`](rune::El::wrap_anywhere)) while wrapping
/// ordinary prose at spaces. Wrap in [`crate::Field`] with `.width(None)` or
/// [`Kit::with_fill_fields`] for a visible label and wrapped help text.
///
/// Multi-line layout does not imply newline insertion on Return: by default plain Return submits
/// (chat-composer semantics). Document and code editors should set
/// [`.return_inserts_newline(true)`](Self::return_inserts_newline):
///
/// ```
/// # use rune::TextEdit;
/// # use rune_kit_core::{Kit, TextArea};
/// # struct App { body: TextEdit }
/// # let s = App { body: TextEdit::default() };
/// # let k = Kit::neutral(true);
/// # let _ =
/// TextArea::new(&s.body)
///     .rows(6)
///     .return_inserts_newline(true)
///     .on_edit(|s: &mut App| &mut s.body)
///     .build(&k)
/// # ;
/// ```
pub struct TextArea {
    pub(super) spec: Box<rune::el::InputSpec>,
    label: Option<String>,
    description: Option<String>,
    placeholder: String,
    width: Option<Option<f32>>,
    rows: usize,
    grow: Option<(usize, usize)>,
    max_height: Option<f32>,
    plain: bool,
    trailing: Option<El>,
    scroll_bar: AreaScrollBar,
    scroll_fade: Option<rune::ScrollFade>,
    stick_bottom: bool,
    wrap_trailing_spaces: bool,
    invalid: bool,
    read_only: bool,
    required: Option<bool>,
    auto_complete: Option<rune::AutoComplete>,
    active: Option<String>,
    state: State,
    edits: EditActs,
    key_preview: Option<Box<dyn FnOnce(El) -> El>>,
}

impl TextArea {
    pub fn new(edit: &TextEdit) -> TextArea {
        TextArea {
            spec: rune::el::InputSpec::acquire_snapshot_certified(edit),
            label: None,
            description: None,
            placeholder: String::new(),
            width: None,
            rows: 3,
            grow: None,
            max_height: None,
            plain: false,
            trailing: None,
            scroll_bar: AreaScrollBar::None,
            scroll_fade: None,
            stick_bottom: false,
            wrap_trailing_spaces: false,
            invalid: false,
            read_only: false,
            required: None,
            auto_complete: None,
            active: None,
            state: State::Rest,
            edits: EditActs::default(),
            key_preview: None,
        }
    }

    /// Fit the text: at least `min_rows` lines tall, growing with each wrapped line up to
    /// `max_rows`, then scrolling inside with the caret kept in view. The height springs on
    /// the kit's control motion.
    pub fn auto_grow(mut self, min_rows: usize, max_rows: usize) -> Self {
        let min = min_rows.max(1);
        self.grow = Some((min, max_rows.max(min)));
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
    /// # use rune_kit_core::{Kit, TextArea};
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

    field_setters! {
        /// Protect the model like a password field. Hidden non-empty values use a fixed one-line
        /// mask. Clicks and unshifted navigation move to the end; shifted navigation selects all.
        /// Typing/paste append, or replace the whole value if selected; Backspace deletes at the
        /// end. Reveal to edit an interior position. Enter inserts a newline; Cmd/Ctrl+Enter submits.
        [vis_unit] secure;
        /// Use visual line start/end for plain `Home` and `End` (and `Shift+Home` / `Shift+End`) on
        /// macOS instead of document start/end ([`El::line_home_end`](rune::El::line_home_end)),
        /// keeping `Cmd+Home`/`Cmd+End`, `Ctrl+Home`/`Ctrl+End`, and `Cmd+Up`/`Cmd+Down` on the
        /// document's ends. Off by default (`false`).
        ///
        /// ```
        /// # use rune::TextEdit;
        /// # use rune_kit_core::{Kit, TextArea};
        /// # struct App { code: TextEdit }
        /// # let s = App { code: TextEdit::default() };
        /// # let k = Kit::neutral(true);
        /// # let _ =
        /// TextArea::new(&s.code).line_home_end(true).on_edit(|s: &mut App| &mut s.code).build(&k)
        /// # ;
        /// ```
        [vis] line_home_end(on: bool);
        /// Insert a newline on plain `Return` instead of submitting, and submit on the platform's
        /// primary shortcut modifier plus `Return` (`⌘Return` on macOS/iOS, `Ctrl+Return` elsewhere)
        /// ([`El::return_inserts_newline`](rune::El::return_inserts_newline)). Active IME compositions
        /// still reserve `Return` to commit composition. Off by default (`false`, chat-composer
        /// semantics).
        ///
        /// ```
        /// # use rune::{TextEdit, Tx};
        /// # use rune_kit_core::{Kit, TextArea};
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
        [vis] return_inserts_newline(on: bool);
        /// Whether unmodified `Tab` / `Shift+Tab` indent or outdent rich list items and code blocks
        /// instead of moving focus ([`El::indent_with_tab`](rune::El::indent_with_tab)). On by
        /// default (`true`); set to `false` so `Tab` and `Shift+Tab` always move focus.
        [vis] indent_with_tab(on: bool);
        /// The accessible name, as [`TextInput::label`](super::TextInput::label).
        [some_into] label(l: impl Into<String>) => label;
        /// Help or a validation error for the inner editor, separate from its name, as
        /// [`TextInput::description`](super::TextInput::description). Accessibility-only (not drawn).
        ///
        /// ```
        /// # use rune::TextEdit;
        /// # use rune_kit_core::{Kit, TextArea};
        /// # struct App { notes: TextEdit }
        /// # let s = App { notes: TextEdit::default() };
        /// # let k = Kit::neutral(true);
        /// # let _ =
        /// TextArea::new(&s.notes).label("Notes").description("Markdown supported").build(&k)
        /// # ;
        /// ```
        [some_into] description(description: impl Into<String>) => description;
        /// Width in points (default 280, or full parent width when [`Kit::fill_fields`] is `true`);
        /// `None` always fills the parent.
        [some] width(w: Option<f32>) => width;
        [val] rows(r: usize) => rows = r.max(1);
        /// Cap the field's height and scroll overflowing text. With [`TextArea::auto_grow`],
        /// also stop growing at this many points of text.
        [val] max_height(h: f32) => max_height = crate::controls::finite_pos(h);
        /// A borderless multi-line field for sitting inside a custom container, such as a chat
        /// composer: no fill, sheen, shadow, border, hover tint or focus outline, so the surrounding
        /// container draws the box. Focus shows as the caret and selection (in a forced-colors theme,
        /// the focus outline still draws), an invalid field shows as red text, and a disabled field
        /// dims. Inner 8-point padding, `width`, `rows`, `auto_grow`, `max_height`, `trailing`,
        /// `scroll_bar` and press-anywhere focus all keep working.
        ///
        /// ```
        /// # use rune::{TextEdit, col};
        /// # use rune_kit_core::{Kit, TextArea};
        /// # struct App { draft: TextEdit }
        /// # let s = App { draft: TextEdit::default() };
        /// # let k = Kit::neutral(true);
        /// # let _ =
        /// col().role("textbox").fill(k.c.layer_01).radius(k.radius.lg)
        ///     .child(TextArea::new(&s.draft).plain().auto_grow(1, 8).width(None).build(&k))
        /// # ;
        /// ```
        [flag] plain => plain;
        /// Trailing accessory element inside the field's box, anchored at the bottom-end beside the
        /// editable viewport (such as a Send or Commit button). The editor reserves width clear of
        /// the accessory, wraps and scrolls inside `auto_grow` / `max_height`, and leaves the
        /// accessory independently focusable and clickable.
        ///
        /// ```
        /// # use rune::TextEdit;
        /// # use rune_kit_core::{Button, Kit, TextArea};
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
        [some] trailing(e: El) => trailing;
        /// Draws a kit scroll bar on the field's internal scroll viewport using
        /// [`ScrollBarStyle::from_kit`] when `on` is true, following [`rune::system_scroll_bars`].
        /// Applies when [`Self::auto_grow`] or [`Self::max_height`] creates an internal scroll
        /// viewport; otherwise a no-op. Off by default.
        ///
        /// ```
        /// # use rune::TextEdit;
        /// # use rune_kit_core::{Kit, TextArea};
        /// # struct App { draft: TextEdit }
        /// # let s = App { draft: TextEdit::default() };
        /// # let k = Kit::neutral(true);
        /// # let _ =
        /// TextArea::new(&s.draft).auto_grow(2, 6).scroll_bar(true).build(&k)
        /// # ;
        /// ```
        [val] scroll_bar(on: bool) => scroll_bar = if on { AreaScrollBar::Kit } else { AreaScrollBar::None };
        /// Draws a scroll bar on the field's internal scroll viewport in `style`, following
        /// [`rune::system_scroll_bars`]. Applies when [`Self::auto_grow`] or [`Self::max_height`]
        /// creates an internal scroll viewport; otherwise a no-op.
        ///
        /// ```
        /// # use rune::TextEdit;
        /// # use rune_kit_core::{Kit, ScrollBarStyle, TextArea};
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
        [val] scroll_bar_styled(style: ScrollBarStyle) => scroll_bar = AreaScrollBar::Styled(style);
        /// Fades the top and bottom edges of the field's internal scroll viewport with
        /// [`El::scroll_fade`](rune::El::scroll_fade) whenever text is hidden beyond them
        /// (`None` by default). The fade applies strictly to the inner scroll viewport so any
        /// [`Self::scroll_bar`], [`Self::trailing`] accessory, and the outer field shell stay
        /// crisp. Applies when [`Self::auto_grow`] or [`Self::max_height`] creates an internal
        /// scroll viewport; otherwise a no-op.
        ///
        /// ```
        /// # use rune::{ScrollFade, TextEdit};
        /// # use rune_kit_core::{Kit, TextArea};
        /// # struct App { draft: TextEdit }
        /// # let s = App { draft: TextEdit::default() };
        /// # let k = Kit::neutral(true);
        /// # let _ =
        /// TextArea::new(&s.draft)
        ///     .auto_grow(2, 6)
        ///     .scroll_fade(ScrollFade::strength(12.0))
        ///     .build(&k)
        /// # ;
        /// ```
        [some] scroll_fade(fade: rune::ScrollFade) => scroll_fade;
        /// Keep the internal scroll viewport pinned to its bottom while at the end as lines grow or
        /// are pasted (`ScrollSpec { stick_bottom: on }`, off by default). Scrolling up detaches and
        /// preserves the scroll position until the user returns to the bottom. Applies when
        /// [`Self::auto_grow`] or [`Self::max_height`] creates an internal scroll viewport; otherwise
        /// a no-op.
        ///
        /// ```
        /// # use rune::TextEdit;
        /// # use rune_kit_core::{Kit, TextArea};
        /// # struct App { draft: TextEdit }
        /// # let s = App { draft: TextEdit::default() };
        /// # let k = Kit::neutral(true);
        /// # let _ =
        /// TextArea::new(&s.draft).auto_grow(1, 6).stick_bottom(true).build(&k)
        /// # ;
        /// ```
        [set] stick_bottom(on: bool) => stick_bottom;
    }

    /// Kept for source compatibility: `TextArea` enables
    /// [`El::wrap_anywhere`](rune::El::wrap_anywhere) by default so long unbroken tokens wrap
    /// inside the field instead of overflowing its border, while ordinary prose still breaks at
    /// spaces.
    #[inline]
    pub fn wrap_anywhere(self) -> Self {
        self
    }

    /// Wrap overflowing trailing spaces, tabs, and ideographic spaces onto the next line instead
    /// of letting them hang past the field edge, keeping the caret inside the viewport (matches
    /// [`El::wrap_trailing_spaces`](rune::El::wrap_trailing_spaces) and CSS
    /// `white-space: break-spaces`). Off by default.
    #[inline]
    pub fn wrap_trailing_spaces(mut self) -> Self {
        self.wrap_trailing_spaces = true;
        self
    }

    edit_core_forwarders!();
    common_field_setters!("TextArea::new(&s.edit)");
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
        let edit_focused = self.spec.edit.focused;
        let mut raw = editor_input_spec(k, self.spec, style, ink, self.placeholder.clone(), hint)
            .w_full()
            .wrap_anywhere();
        if self.wrap_trailing_spaces {
            raw = raw.wrap_trailing_spaces();
        }
        let field = headless::TextField::wrap(raw)
            .label_opt(self.label)
            .placeholder_text(self.placeholder)
            .description_opt(self.description)
            .disabled(disabled)
            .invalid(self.invalid)
            .read_only(self.read_only)
            .required_opt(self.required)
            .auto_complete_opt(self.auto_complete)
            .active_descendant(self.active)
            .with_edits(self.edits)
            .build();
        let line = style.line_px();
        let bar_style = match self.scroll_bar {
            AreaScrollBar::None => None,
            AreaScrollBar::Kit => Some(ScrollBarStyle::from_kit(k)),
            AreaScrollBar::Styled(s) => Some(s),
        };
        let scroll_fade = self.scroll_fade;
        let finish_viewport = |mut viewport: El| {
            if let Some(fade) = scroll_fade {
                viewport = viewport.scroll_fade(fade);
            }
            match bar_style {
                Some(s) => crate::ScrollBar::scroll_bar_styled(viewport, s),
                None => viewport,
            }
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
            (finish_viewport(viewport), None)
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
            (finish_viewport(viewport), Some(min_inner + 2.0 * padding))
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
        let default_w = (!k.fill_fields()).then_some(280.0);
        let width = self.width.map_or(default_w, |w| crate::controls::sanitize_opt_width(w, default_w));
        e = match width {
            Some(w) => e.w(w),
            None => e.w_full(),
        };
        let mut e = field_shell(k, e, self.plain, self.state, self.invalid, edit_focused);
        if !disabled && let Some(preview) = self.key_preview {
            e = preview(e);
        }
        e
    }
}
