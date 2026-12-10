use rune::{Color, El, Icon, RichStyle, Span, TextEdit, TextStyle, Tx, el, icon, row};

use crate::{Acts, Kit, State, headless};

use super::{ActionButton, EditActs, action_button, editor_input, field_shell, trailing_slot};

enum Leading {
    Icon(&'static Icon),
    El(El),
}

/// A single-line field: `TextInput::new(&s.name).placeholder("Name").on_edit(|s: &mut S| &mut s.name)`.
///
/// For a visible label and wrapped help text, wrap it in [`crate::Field`] and pass `.width(None)`
/// so it fills the field (the default width is 280 pt). [`Self::label`] and [`Self::description`]
/// are accessibility-only and are not drawn; still pass `.label(..)` on the inner `TextInput` to
/// name the editor itself for assistive technology.
pub struct TextInput {
    edit: TextEdit,
    secure: bool,
    label: Option<String>,
    description: Option<String>,
    placeholder: String,
    large: bool,
    style: Option<TextStyle>,
    height: Option<f32>,
    width: Option<f32>,
    leading: Option<Leading>,
    leading_size: Option<f32>,
    plain: bool,
    trailing: Option<El>,
    copy: bool,
    clear: bool,
    clear_label: Option<String>,
    invalid: bool,
    read_only: bool,
    auto_complete: Option<rune::AutoComplete>,
    active: Option<String>,
    state: State,
    edits: EditActs,
    copy_acts: Acts,
}

impl TextInput {
    pub fn secure(mut self) -> Self {
        self.secure = true;
        self
    }
    pub fn revealed(mut self, revealed: bool) -> Self {
        self.edits.visual(move |e| e.revealed(revealed));
        self
    }
    /// Mark misspelled words and offer their suggestions in the field's menu (`El::spellcheck`).
    pub fn spellcheck(mut self, on: bool) -> Self {
        self.edits.visual(move |e| e.spellcheck(on));
        self
    }
    /// Scroll enclosing scroll viewports to bring this field's caret into view when it gains
    /// focus ([`El::reveal_caret_on_focus`](rune::El::reveal_caret_on_focus)). Off by default
    /// (`false`).
    ///
    /// ```
    /// # use rune::TextEdit;
    /// # use rune_kit::{Kit, TextInput};
    /// # struct App { name: TextEdit }
    /// # let s = App { name: TextEdit::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// TextInput::new(&s.name)
    ///     .reveal_caret_on_focus(true)
    ///     .on_edit(|s: &mut App| &mut s.name)
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn reveal_caret_on_focus(mut self, on: bool) -> Self {
        self.edits.visual(move |e| e.reveal_caret_on_focus(on));
        self
    }
    pub fn animate_edit_layout(mut self) -> Self {
        self.edits.animate_edit_layout();
        self
    }
    /// The value's direction (`El::dir`): `Direction::Auto` takes it from the text's first strong
    /// character, as `dir="auto"` on an `input` does, so a name in Arabic starts at the right in
    /// a left-to-right window. Defaults to the window's.
    pub fn dir(mut self, dir: rune::Direction) -> Self {
        self.edits.visual(move |e| e.dir(dir));
        self
    }
    pub fn on_change<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.edits.change(f);
        self
    }
    pub fn on_key<S: 'static>(mut self, f: impl Fn(&mut S, &rune::KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        self.edits.key(f);
        self
    }
    pub fn new(edit: &TextEdit) -> TextInput {
        TextInput {
            edit: edit.clone(),
            secure: false,
            label: None,
            description: None,
            placeholder: String::new(),
            large: false,
            style: None,
            height: None,
            width: Some(280.0),
            leading: None,
            leading_size: None,
            plain: false,
            trailing: None,
            copy: false,
            clear: false,
            clear_label: None,
            invalid: false,
            read_only: false,
            auto_complete: None,
            active: None,
            state: State::Rest,
            edits: EditActs::default(),
            copy_acts: Acts::default(),
        }
    }
    pub fn placeholder(mut self, p: impl Into<String>) -> Self {
        self.placeholder = p.into();
        self
    }
    /// The accessible name ("Search", "Email"), when no visible label names the field. Without
    /// it the placeholder names it. Accessibility-only (not drawn); wrap in [`crate::Field`] for a
    /// visible label.
    pub fn label(mut self, l: impl Into<String>) -> Self {
        self.label = Some(l.into());
        self
    }
    /// `appearance="large"`: 32 points tall.
    pub fn large(mut self) -> Self {
        self.large = true;
        self
    }
    /// Help or a validation error for the inner editor, separate from its name.
    /// Accessibility-only (not drawn); use [`crate::Field::prefix`] / [`crate::Field::suffix`] for
    /// visible wrapped help text.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
    /// The text's type, in place of `ui_compact` (13 / 16): typed text, placeholder, caret and
    /// selection all follow it. Unless [`Self::height`] sets one, the box grows to fit, to the
    /// style's line height plus 12 points if that's taller than 28 (32 with [`Self::large`]),
    /// e.g. `.text_style(TextStyle::new(17.0, 400.0).lh(24.0)).height(56.0)` for a launcher field.
    pub fn text_style(mut self, style: TextStyle) -> Self {
        self.style = Some(style);
        self
    }
    /// The box's height in points, in place of 28 (32 with [`Self::large`]) or the fit to
    /// [`Self::text_style`]. Clamped to at least the text style's line height.
    pub fn height(mut self, points: f32) -> Self {
        self.height = Some(points.max(1.0));
        self
    }
    /// Width in points (default 280); `None` fills the parent.
    pub fn width(mut self, w: Option<f32>) -> Self {
        self.width = w;
        self
    }
    /// Leading static vector icon before the editor. Replaces any prior [`Self::leading`] element.
    pub fn leading_icon(mut self, i: &'static Icon) -> Self {
        self.leading = Some(Leading::Icon(i));
        self
    }
    /// The leading icon's side in points (default 16 at the kit's [`Kit::text_scale`](crate::Kit::text_scale)).
    /// The icon stays vertically centred in the box and the text's start moves with it. Applies to [`Self::leading_icon`].
    pub fn leading_icon_size(mut self, points: f32) -> Self {
        self.leading_size = Some(points.max(1.0));
        self
    }
    /// Leading accessory element before the editor (e.g. a text prefix such as `"1:"` or a
    /// custom icon), matching [`Self::trailing`]. Replaces any prior [`Self::leading_icon`].
    pub fn leading(mut self, e: El) -> Self {
        self.leading = Some(Leading::El(e));
        self
    }
    /// A borderless field for sitting inside something else, such as a header: no fill, sheen,
    /// shadow, border, hover tint or focus outline, so the surrounding view is the context.
    /// Focus shows only as the caret and selection, and an invalid field only as red text.
    /// Everything else works as in the boxed field, including press-anywhere focus, the
    /// leading icon, trailing slot, copy and clear buttons, and the same inner padding (8 points
    /// before the leading icon or 2 before the text, 8 after the trailing end; the clear button
    /// reaches the right edge). Width and height still apply; use `.width(None)` to fill the
    /// parent. A disabled plain field is dimmed.
    pub fn plain(mut self) -> Self {
        self.plain = true;
        self
    }
    /// Trailing accessory element (e.g. a badge, hint, or reveal/copy buttons).
    pub fn trailing(mut self, e: El) -> Self {
        self.trailing = Some(e);
        self
    }
    pub fn copy_button(mut self) -> Self {
        self.copy = true;
        self
    }
    pub fn clear_button(mut self) -> Self {
        self.clear = true;
        self
    }
    /// Custom accessible name and hover tooltip (`El::help`) for the built-in
    /// [`Self::clear_button`], replacing the localized default (`rune::Label::Clear`, `"Clear"`).
    /// When unset or blank, the clear button uses `rune::Label::Clear` with no tooltip. Has no
    /// effect unless [`Self::clear_button`] is also enabled.
    ///
    /// ```
    /// # use rune::TextEdit;
    /// # use rune_kit::{Kit, TextInput};
    /// # struct App { filter: TextEdit }
    /// # let s = App { filter: TextEdit::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// TextInput::new(&s.filter)
    ///     .placeholder("Filter layers")
    ///     .clear_button()
    ///     .clear_button_label("Clear layer filter")
    ///     .on_edit(|s: &mut App| &mut s.filter)
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn clear_button_label(mut self, label: impl Into<String>) -> Self {
        self.clear_label = Some(label.into());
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
    /// # use rune_kit::{Kit, TextInput};
    /// # struct App { endpoint: TextEdit }
    /// # let s = App { endpoint: TextEdit::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// TextInput::new(&s.endpoint).read_only(true).on_edit(|s: &mut App| &mut s.endpoint).build(&k)
    /// # ;
    /// ```
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }
    /// How typing in this field suggests or completes values
    /// ([`El::auto_complete`](rune::El::auto_complete), ARIA `aria-autocomplete`). Leave unset
    /// for ARIA's implicit `none` default.
    ///
    /// ```
    /// # use rune::{AutoComplete, TextEdit};
    /// # use rune_kit::{Kit, TextInput};
    /// # let edit = TextEdit::default();
    /// # let k = Kit::neutral(true);
    /// let _ = TextInput::new(&edit)
    ///     .placeholder("Filter…")
    ///     .auto_complete(AutoComplete::List)
    ///     .build(&k);
    /// ```
    pub fn auto_complete(mut self, mode: rune::AutoComplete) -> Self {
        self.auto_complete = Some(mode);
        self
    }
    /// The suggestion this field's arrow keys highlight, by its key (`aria-activedescendant`):
    /// focus stays in the field and a screen reader reads the highlighted row.
    pub fn active_descendant(mut self, key: Option<impl Into<String>>) -> Self {
        self.active = key.map(Into::into);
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
    /// The trailing copy or clear button's press.
    pub fn on_action<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.copy_acts.press_tx(f);
        self
    }
    pub(crate) fn on_edit_lens(mut self, lens: rune::EditLens) -> Self {
        self.edits.edit_lens(lens);
        self
    }
    pub(crate) fn on_change_handler(mut self, handler: rune::TxHandler) -> Self {
        self.edits.change_handler(handler);
        self
    }
    pub(crate) fn on_submit_handler(mut self, handler: rune::TxHandler) -> Self {
        self.edits.submit_handler(handler);
        self
    }
    pub(crate) fn on_key_handler(mut self, handler: rune::KeyHandler) -> Self {
        self.edits.key_handler(handler);
        self
    }
    pub(crate) fn on_input_paste_handler(mut self, handler: rune::InputPasteHandler) -> Self {
        self.edits.paste_handler(handler);
        self
    }
    pub(crate) fn on_blur_handler(mut self, handler: rune::TxHandler) -> Self {
        self.edits.blur_handler(handler);
        self
    }
    pub(crate) fn on_focus_change_handler(mut self, handler: rune::BoolHandler) -> Self {
        self.edits.focus_change_handler(handler);
        self
    }
    field_hook_forwarders!("TextInput::new(&s.edit)");
    rich_forwarders!();

    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let disabled = self.state == State::Disabled;
        let red = self.invalid && !disabled && (k.invalid_text || self.plain);
        let ink = if red { c.danger.fg } else { c.text_base };
        let hint = if red { c.danger.fg } else { k.field_placeholder_color() };
        let style = self.style.unwrap_or(k.ty.ui_compact);
        let m = k.field_metrics();
        let base: f32 = if self.large { m.large_height } else { m.height };
        let height = self.height.map_or_else(|| base.max(style.line_px() + 12.0), |h| h.max(style.line_px()));
        let raw = editor_input(k, &self.edit, style, ink, self.placeholder.clone(), hint)
            .grow(1.0)
            .shrink()
            .min_w(0.0);
        let field = headless::TextField::wrap(raw)
            .single_line()
            .label_opt(self.label)
            .placeholder_text(self.placeholder)
            .description_opt(self.description)
            .disabled(disabled)
            .invalid(self.invalid)
            .read_only(self.read_only)
            .secure(self.secure)
            .auto_complete_opt(self.auto_complete)
            .active_descendant(self.active)
            .with_edits(self.edits)
            .build();
        // The value stops at the box's padding: a placeholder or value longer than the box is cut
        // there, as an `input` cuts its own text, rather than running on to the border.
        let mut value = row().key("value").grow(1.0).shrink().min_w(0.0).gap(6.0).center_y().clip_rounded(0.0);
        match self.leading {
            Some(Leading::Icon(i)) => {
                value = value.child(
                    el().key("leading").pl(m.padding_x).center().child(icon(i, self.leading_size.unwrap_or_else(|| k.text_size(16.0))).color(c.icon_muted)).a11y_hidden(),
                );
            }
            Some(Leading::El(l)) => {
                value = value.child(row().key("leading").pl(m.padding_x).self_center().center_y().child(l));
            }
            None => {
                // With the 6 point gap after it, the text starts `padding_x` in (6 at least).
                value = value.child(el().w((m.padding_x - 6.0).max(0.0)));
            }
        }
        value = value.child(field);
        // The editor inside carries the name; the box only routes presses to it.
        let mut e = headless::TextField::textbox_container(row())
            .h(height)
            .pr(m.padding_x)
            .gap(8.0)
            .child(value);
        e = match self.width {
            Some(w) => e.w(w),
            None => e.w_full(),
        };
        if let Some(t) = self.trailing {
            e = e.child(trailing_slot(t));
        }
        if (self.copy && !(self.secure || self.edit.is_secure())) || self.clear {
            let (label, help, glyph, side, radius) = if self.clear {
                let (label, help) = match self.clear_label.filter(|l| !l.trim().is_empty()) {
                    Some(label) => (label.clone(), Some(label)),
                    None => (rune::labels::label(rune::Label::Clear), None),
                };
                (label, help, k.glyph.clear, 28.0, k.radius.md)
            } else {
                (rune::labels::label(rune::Label::Copy), None, k.glyph.copy, 20.0, k.radius.sm)
            };
            let mut b = action_button(
                k,
                ActionButton { key: "action", label, help, glyph, side, radius, icon_color: c.icon_muted },
                disabled,
                self.copy_acts,
            )
            .self_center()
            // Inside, clear of the field's edge it sits on (`text-input.css`, opencode#64909).
            .focus_ring(2.0, -2.0, c.border_focus);
            if self.clear {
                b = b.mr(-m.padding_x);
            }
            e = e.child(b);
        }
        field_shell(k, e, self.plain, self.state, self.invalid, self.edit.focused)
    }
}
