//! TextInput and Textarea (`@opencode/ui` forms/text-input, forms/textarea), and the older
//! TextField (`components/text-field`).

use rune::{Color, El, Icon, RichStyle, TextEdit, TextStyle, Tx, icon, row, text_input};

use crate::{Acts, Kit, State};

pub(crate) fn kit_rich_style(k: &Kit) -> RichStyle {
    RichStyle {
        link: k.c.text_accent,
        code_fg: None,
        code_bg: k.c.layer_03,
        code_block_bg: k.c.layer_02,
        quote_bar: k.c.border_strong,
        marker: Some(k.c.text_muted),
    }
}

/// Shared shell painting (text-input.css:5-75, textarea.css): the base fill, input elevation,
/// hover overlay, a 1 point focus or invalid ring just inside the box in place of the shadow
/// (or the kit's own radius and ring, `Kit::metrics.field`), disabled dimming.
pub(crate) fn shell(k: &Kit, e: El, state: State, invalid: bool, focused: bool) -> El {
    let c = &k.c;
    let m = k.field_metrics();
    let hover = state == State::Hover && !invalid && !focused;
    let e = k.hover_surface(
        e.radius(m.radius).token_motion(k.motion.control),
        c.bg_base,
        c.hover,
        hover,
        state == State::Rest && !invalid && !focused,
    );
    if state == State::Disabled {
        return k.disabled_dim(k.elevate(e, k.elevation.input()), true);
    }
    if let Some(highlight) = k.forced {
        let e = if invalid { e.border(2.0, c.text_base).border_dash(4.0, 3.0) } else { e.border(1.0, c.text_base) };
        return if focused || state == State::Focus { e.outline(2.0, 2.0, highlight) } else { e };
    }
    if invalid {
        e.outline(m.focus_width, m.focus_offset, c.danger.fg)
    } else if focused || state == State::Focus {
        e.outline(m.focus_width, m.focus_offset, c.border_focus)
    } else {
        k.elevate(e, k.elevation.input())
    }
}

/// Shared field chrome for `TextInput` and `TextArea`: a plain field draws only a forced-colors
/// focus outline (honouring both live focus and `State::Focus`) plus disabled dimming, while a
/// boxed field delegates to [`shell`].
pub(crate) fn field_shell(k: &Kit, e: El, plain: bool, state: State, invalid: bool, focused: bool) -> El {
    let disabled = state == State::Disabled;
    if plain {
        // A contrast theme shows the ring a plain field (a palette's search) otherwise leaves
        // off: its look is a fill the theme doesn't keep apart (`search-list.css`).
        let e = match k.forced {
            Some(highlight) if (focused || state == State::Focus) && !disabled => e.outline(2.0, 2.0, highlight),
            _ => e,
        };
        return k.disabled_dim(e, disabled);
    }
    shell(k, e, state, invalid && !disabled, focused && !disabled)
}

/// Shared inner `text_input` setup for `TextInput`, `TextArea` and `TextField`.
pub(crate) fn editor_input(
    k: &Kit,
    edit: &TextEdit,
    style: TextStyle,
    ink: Color,
    placeholder: String,
    hint: Color,
) -> El {
    text_input(edit, style)
        .key("input")
        .color(ink)
        .rich_style(kit_rich_style(k))
        .placeholder(placeholder, hint)
        .caret(ink, k.selection())
}

/// Shared trailing accessory wrapper inside a single-line field's box.
pub(crate) fn trailing_slot(t: El) -> El {
    row().key("trailing").self_center().center_y().child(t)
}

pub(crate) struct ActionButton {
    pub(crate) key: &'static str,
    pub(crate) label: String,
    pub(crate) help: Option<String>,
    pub(crate) glyph: &'static Icon,
    pub(crate) side: f32,
    pub(crate) radius: f32,
    pub(crate) icon_color: Color,
}

/// Shared inline action button (copy or clear) inside `TextInput` and `TextField`.
pub(crate) fn action_button(k: &Kit, spec: ActionButton, disabled: bool, acts: Acts) -> El {
    let mut b = row()
        .key(spec.key)
        .role("button")
        .label(spec.label)
        .size(spec.side, spec.side)
        .center()
        .radius(spec.radius)
        .child(icon(spec.glyph, 16.0).color(spec.icon_color))
        .disabled(disabled);
    if let Some(help) = spec.help {
        b = b.help(help);
    }
    if disabled { b } else { acts.apply(k.interactive(b.hit()), true) }
}

/// The rich-text builders every field forwards to its inner text element.
macro_rules! rich_forwarders {
    () => {
        pub fn spans(mut self, spans: impl Into<Vec<Span>>) -> Self {
            let spans = spans.into();
            self.edits.visual(move |e| e.spans(spans));
            self
        }
        pub fn decorations(self, spans: impl Into<Vec<Span>>) -> Self {
            self.spans(spans)
        }
        pub fn conceal(mut self, ranges: impl IntoIterator<Item = std::ops::Range<usize>>) -> Self {
            let ranges: Vec<std::ops::Range<usize>> = ranges.into_iter().collect();
            self.edits.visual(move |e| e.conceal(ranges));
            self
        }
        pub fn replace_range(
            mut self,
            range: std::ops::Range<usize>,
            replacement: impl Into<String>,
        ) -> Self {
            let replacement = replacement.into();
            self.edits.visual(move |e| e.replace_range(range, replacement));
            self
        }
        pub fn replace_ranges<S: Into<String>>(
            mut self,
            replacements: impl IntoIterator<Item = (std::ops::Range<usize>, S)>,
        ) -> Self {
            let list: Vec<(std::ops::Range<usize>, String)> =
                replacements.into_iter().map(|(r, s)| (r, s.into())).collect();
            self.edits.visual(move |e| e.replace_ranges(list));
            self
        }
        pub fn text_byte_order(mut self, enabled: bool) -> Self {
            self.edits.visual(move |e| e.text_byte_order(enabled));
            self
        }
        pub fn rich_style(mut self, style: RichStyle) -> Self {
            self.edits.visual(move |e| e.rich_style(style));
            self
        }
        pub fn code_block_style(mut self, style: rune::CodeBlockStyle) -> Self { self.edits.visual(move |e| e.code_block_style(style)); self }
        pub fn code_line_numbers(mut self, on: bool) -> Self { self.edits.visual(move |e| e.code_line_numbers(on)); self }
        pub fn code_padding(mut self, pad_x: f32, pad_y: f32) -> Self { self.edits.visual(move |e| e.code_padding(pad_x, pad_y)); self }
        pub fn code_spacing(mut self, margin_y: f32) -> Self { self.edits.visual(move |e| e.code_spacing(margin_y)); self }
        pub fn code_line_number_color(mut self, color: Color) -> Self { self.edits.visual(move |e| e.code_line_number_color(color)); self }
        pub fn code_gutter_divider(mut self, color: Color) -> Self { self.edits.visual(move |e| e.code_gutter_divider(color)); self }
        /// See [`El::line_fill`](rune::El::line_fill).
        pub fn line_fill(mut self, fill: rune::LineFill) -> Self {
            self.edits.visual(move |e| e.line_fill(fill));
            self
        }
        /// See [`El::line_fills`](rune::El::line_fills).
        pub fn line_fills(mut self, fills: impl IntoIterator<Item = rune::LineFill>) -> Self {
            let fills: Vec<rune::LineFill> = fills.into_iter().collect();
            self.edits.visual(move |e| e.line_fills(fills));
            self
        }
        /// See [`El::pill_icon`](rune::El::pill_icon).
        pub fn pill_icon(mut self, icon: impl Fn(&str) -> Option<&'static Icon> + 'static) -> Self {
            self.edits.visual(move |e| e.pill_icon(icon));
            self
        }
        /// See [`El::pill_image`](rune::El::pill_image).
        pub fn pill_image(mut self, image: impl Fn(&str) -> Option<rune::Pixels> + 'static) -> Self {
            self.edits.visual(move |e| e.pill_image(image));
            self
        }
        /// See [`El::pill_inline_image`](rune::El::pill_inline_image).
        pub fn pill_inline_image(mut self, image: impl Fn(&str) -> Option<rune::InlineImage> + 'static) -> Self {
            self.edits.visual(move |e| e.pill_inline_image(image));
            self
        }
        /// See [`El::pill_style`](rune::El::pill_style).
        pub fn pill_style(mut self, style: impl Fn(&str) -> rune::PillStyle + 'static) -> Self {
            self.edits.visual(move |e| e.pill_style(style));
            self
        }
        /// See [`El::pill_colors`](rune::El::pill_colors).
        pub fn pill_colors(mut self, bg: Color, fg: Option<Color>) -> Self {
            self.edits.visual(move |e| e.pill_colors(bg, fg));
            self
        }
        /// See [`El::pill_copy_text`](rune::El::pill_copy_text).
        pub fn pill_copy_text(mut self, f: impl Fn(&str) -> Option<String> + 'static) -> Self {
            self.edits.visual(move |e| e.pill_copy_text(f));
            self
        }
        /// The insertion caret colour, keeping the kit's selection highlight
        /// ([`El::caret_color`](rune::El::caret_color)). Defaults to the field's text colour.
        pub fn caret_color(mut self, color: Color) -> Self {
            self.edits.visual(move |e| e.caret_color(color));
            self
        }
        /// Whether the insertion caret blinks while focused ([`El::caret_blink`](rune::El::caret_blink)).
        /// On by default; pass `false` for a steady caret.
        pub fn caret_blink(mut self, on: bool) -> Self {
            self.edits.visual(move |e| e.caret_blink(on));
            self
        }
        /// The text selection highlight colour, keeping the caret colour
        /// ([`El::selection_color`](rune::El::selection_color)). Defaults to [`Kit::selection`].
        pub fn selection_color(mut self, color: Color) -> Self {
            self.edits.visual(move |e| e.selection_color(color));
            self
        }
        /// Active and inactive selection highlight and glyph ink
        /// ([`El::selection_style`](rune::El::selection_style)). Takes precedence over
        /// [`Self::selection_color`].
        pub fn selection_style(mut self, style: rune::SelectionStyle) -> Self {
            self.edits.visual(move |e| e.selection_style(style));
            self
        }
        /// Whether double-clicking a word on Windows widens the selection over immediately
        /// following spaces and tabs
        /// ([`El::trailing_space_on_double_click`](rune::El::trailing_space_on_double_click)).
        /// Inherits the enclosing subtree's setting (or Windows' default `true`) when unset; pass
        /// `false` for code fields.
        pub fn trailing_space_on_double_click(mut self, on: bool) -> Self {
            self.edits.visual(move |e| e.trailing_space_on_double_click(on));
            self
        }
        /// Virtual keyboard layout and input mode hint ([`El::input_mode`](rune::El::input_mode)).
        pub fn input_mode(mut self, mode: rune::InputMode) -> Self {
            self.edits.visual(move |e| e.input_mode(mode));
            self
        }
        /// Browser and OS autofill hint ([`El::autofill`](rune::El::autofill), HTML `autocomplete`).
        pub fn autofill(mut self, hint: rune::Autofill) -> Self {
            self.edits.visual(move |e| e.autofill(hint));
            self
        }
        /// The most characters this field takes ([`El::max_len`](rune::El::max_len), Unicode
        /// scalar values): typing past it does nothing, and a paste or IME commit is cut to fit
        /// at a grapheme's edge.
        pub fn max_len(mut self, n: usize) -> Self {
            self.edits.visual(move |e| e.max_len(n));
            self
        }
        /// Length budget with explicit counting unit and enforcement scope
        /// ([`El::input_budget`](rune::El::input_budget), e.g.
        /// [`InputBudget::utf16_user`](rune::InputBudget::utf16_user) for browser `maxlength` parity).
        pub fn input_budget(mut self, budget: rune::InputBudget) -> Self {
            self.edits.visual(move |e| e.input_budget(budget));
            self
        }
        /// Mark the inner editor as the control an enclosing [`El::modal`](rune::El::modal) (or
        /// popover under [`Cx::focus_into_popovers`](rune::Cx::focus_into_popovers)) focuses when
        /// it opens ([`El::autofocus`](rune::El::autofocus)).
        pub fn autofocus(mut self) -> Self {
            self.edits.visual(El::autofocus);
            self
        }
    };
}

/// Secondary-press and paste hooks every field forwards to its inner editor (skipped when disabled).
macro_rules! field_hook_forwarders {
    ($ctor:literal) => {
        /// Secondary press (right-click, control-click, Menu, Shift+F10) on the inner editor in
        /// place of the default field menu (`El::on_secondary_press`). Skipped when disabled.
        /// ```
        /// # use rune::{PointerPress, TextEdit};
        /// # use rune_kit::{Kit, TextArea, TextField, TextInput};
        /// # struct App { edit: TextEdit, menu: Option<PointerPress> }
        /// # let s = App { edit: TextEdit::default(), menu: None };
        /// # let k = Kit::neutral(true);
        /// # let _ =
        #[doc = concat!($ctor, ".on_edit(|s: &mut App| &mut s.edit).on_secondary_press(|s: &mut App, p, _| s.menu = Some(p)).build(&k)")]
        /// # ;
        /// ```
        pub fn on_secondary_press<S: 'static>(mut self, f: impl Fn(&mut S, rune::PointerPress, &mut Tx) + 'static) -> Self {
            self.edits.secondary_press(f);
            self
        }
        /// Intercept pastes into the focused inner editor (`El::on_input_paste`): return `true` to
        /// consume or `false` for default plain-text insertion. Skipped when disabled.
        /// ```
        /// # use rune::TextEdit;
        /// # use rune_kit::{Kit, TextArea, TextField, TextInput};
        /// # struct App { edit: TextEdit }
        /// # let s = App { edit: TextEdit::default() };
        /// # let k = Kit::neutral(true);
        /// # let _ =
        #[doc = concat!($ctor, ".on_edit(|s: &mut App| &mut s.edit).on_input_paste(|s: &mut App, c, _| !c.files().is_empty()).build(&k)")]
        /// # ;
        /// ```
        pub fn on_input_paste<S: 'static>(mut self, f: impl Fn(&mut S, &rune::ClipboardContent, &mut Tx) -> bool + 'static) -> Self {
            self.edits.paste(f);
            self
        }
        /// Intercept Copy and Cut on the focused inner editor (`El::on_input_copy`) across both
        /// keyboard shortcuts and the context menu. Skipped when disabled.
        /// ```
        /// # use rune::TextEdit;
        /// # use rune_kit::{Kit, TextArea, TextField, TextInput};
        /// # struct App { edit: TextEdit }
        /// # let s = App { edit: TextEdit::default() };
        /// # let k = Kit::neutral(true);
        /// # let _ =
        #[doc = concat!($ctor, ".on_edit(|s: &mut App| &mut s.edit).on_input_copy(|s: &mut App, _cut, _| Some(rune::ClipboardContent::new(s.edit.selected()))).build(&k)")]
        /// # ;
        /// ```
        pub fn on_input_copy<S: 'static>(
            mut self,
            f: impl Fn(&mut S, bool, &mut Tx) -> Option<rune::ClipboardContent> + 'static,
        ) -> Self {
            self.edits.copy(f);
            self
        }
        /// Called after the inner editor's caret or selection moves from keys, clicks, drags, or
        /// edits ([`El::on_input_selection`](rune::El::on_input_selection)), in the same turn
        /// before the view rebuilds. Skipped when disabled.
        /// ```
        /// # use rune::TextEdit;
        /// # use rune_kit::{Kit, TextArea, TextField, TextInput};
        /// # struct App { edit: TextEdit, sel: (usize, usize) }
        /// # let s = App { edit: TextEdit::default(), sel: (0, 0) };
        /// # let k = Kit::neutral(true);
        /// # let _ =
        #[doc = concat!($ctor, ".on_edit(|s: &mut App| &mut s.edit).on_input_selection(|s: &mut App, _| s.sel = (s.edit.anchor, s.edit.focus)).build(&k)")]
        /// # ;
        /// ```
        pub fn on_input_selection<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
            self.edits.selection(f);
            self
        }
        /// Primary press (left-click or tap) on a [`Mark::Pill`](rune::Mark::Pill) chip inside
        /// the inner editor ([`El::on_pill_press`](rune::El::on_pill_press)): return `true` to
        /// consume before caret placement, or `false` to fall through. Skipped when disabled.
        /// ```
        /// # use rune::TextEdit;
        /// # use rune_kit::{Kit, TextArea, TextField, TextInput};
        /// # struct App { edit: TextEdit, picked: Option<String> }
        /// # let s = App { edit: TextEdit::default(), picked: None };
        /// # let k = Kit::neutral(true);
        /// # let _ =
        #[doc = concat!($ctor, ".on_edit(|s: &mut App| &mut s.edit).on_pill_press(|s: &mut App, id, _, _| { s.picked = Some(id.to_owned()); true }).build(&k)")]
        /// # ;
        /// ```
        pub fn on_pill_press<S: 'static>(
            mut self,
            f: impl Fn(&mut S, &str, rune::PointerPress, &mut Tx) -> bool + 'static,
        ) -> Self {
            self.edits.pill_press(f);
            self
        }
        /// Secondary press (right-click or macOS control-click) on a
        /// [`Mark::Pill`](rune::Mark::Pill) chip inside the inner editor
        /// ([`El::on_pill_secondary`](rune::El::on_pill_secondary)): return `true` to consume or
        /// `false` to fall through to the field menu. Skipped when disabled.
        /// ```
        /// # use rune::{PointerPress, TextEdit};
        /// # use rune_kit::{Kit, TextArea, TextField, TextInput};
        /// # struct App { edit: TextEdit, menu: Option<(String, PointerPress)> }
        /// # let s = App { edit: TextEdit::default(), menu: None };
        /// # let k = Kit::neutral(true);
        /// # let _ =
        #[doc = concat!($ctor, ".on_edit(|s: &mut App| &mut s.edit).on_pill_secondary(|s: &mut App, id, p, _| { s.menu = Some((id.to_owned(), p)); true }).build(&k)")]
        /// # ;
        /// ```
        pub fn on_pill_secondary<S: 'static>(
            mut self,
            f: impl Fn(&mut S, &str, rune::PointerPress, &mut Tx) -> bool + 'static,
        ) -> Self {
            self.edits.pill_secondary(f);
            self
        }
        /// Extend or customize the inner editor's built-in context menu across every platform
        /// ([`El::field_menu`](rune::El::field_menu)). Skipped when disabled.
        pub fn field_menu<S: 'static>(
            mut self,
            build: impl Fn(&mut S, &rune::FieldMenuContext, rune::PopupMenu) -> rune::PopupMenu + 'static,
            on_pick: impl Fn(&mut S, &str, &rune::FieldMenuContext, &mut Tx) + 'static,
        ) -> Self {
            self.edits.field_menu(build, on_pick);
            self
        }
        /// Suppress the inner editor's built-in context menu while keeping secondary-button focus,
        /// caret placement, and spellcheck word selection
        /// ([`El::without_field_menu`](rune::El::without_field_menu)). Skipped when disabled.
        pub fn without_field_menu(mut self) -> Self {
            self.edits.without_field_menu();
            self
        }
        /// Called when the focused inner editor loses focus: the window losing focus (another
        /// app, a hidden window), Tab, a click elsewhere or `Tx::focus` moving it off, so a form
        /// can commit a half-typed value. Use [`Self::on_focus_change`] for in-window focus gain
        /// and loss that stays silent on window deactivation and return. Return stays
        /// [`Self::on_submit`]. An open IME composition is finished first. Not called for a field
        /// removed from the view while focused. Skipped when disabled. Keys are untouched: held
        /// modifiers still release ([`El::on_focus_lost`](rune::El::on_focus_lost)).
        /// ```
        /// # use rune::TextEdit;
        /// # use rune_kit::{Kit, TextArea, TextField, TextInput};
        /// # struct App { edit: TextEdit, saved: String }
        /// # impl App { fn commit(&mut self) { self.saved = self.edit.text.clone(); } }
        /// # let s = App { edit: TextEdit::default(), saved: String::new() };
        /// # let k = Kit::neutral(true);
        /// # let _ =
        #[doc = concat!($ctor, ".on_edit(|s: &mut App| &mut s.edit).on_submit(|s: &mut App, _| s.commit()).on_blur(|s: &mut App, _| s.commit()).build(&k)")]
        /// # ;
        /// ```
        pub fn on_blur<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
            self.edits.blur(f);
            self
        }
        /// Called with `true` when the inner editor gains focus and `false` when focus leaves it
        /// inside the window: Tab, pointer clicks, assistive technology, programmatic
        /// [`Tx::focus`](rune::Tx::focus)/[`Tx::blur`](rune::Tx::blur), modal autofocus/return,
        /// and disabling or removing the field while focused
        /// ([`El::on_focus_change`](rune::El::on_focus_change)). Stays silent on window
        /// deactivation and return (use [`Self::on_blur`] when window deactivation should also
        /// notify). Read [`Tx::focus_visible`](rune::Tx::focus_visible) inside the callback to
        /// distinguish keyboard focus from pointer focus. Skipped when disabled.
        /// ```
        /// # use rune::TextEdit;
        /// # use rune_kit::{Kit, TextArea, TextField, TextInput};
        /// # struct App { edit: TextEdit, active: bool }
        /// # let s = App { edit: TextEdit::default(), active: false };
        /// # let k = Kit::neutral(true);
        /// # let _ =
        #[doc = concat!($ctor, ".on_edit(|s: &mut App| &mut s.edit).on_focus_change(|s: &mut App, focused, _| s.active = focused).build(&k)")]
        /// # ;
        /// ```
        pub fn on_focus_change<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
            self.edits.focus_change(f);
            self
        }
    };
}

mod area;
mod field;
mod input;

pub use area::TextArea;
pub use field::TextField;
pub use input::TextInput;

/// Edit bindings collected for the inner text field.
#[derive(Default)]
struct EditActs {
    pub(super) handlers: Vec<Box<dyn FnOnce(El) -> El>>,
    visual: Vec<Box<dyn FnOnce(El) -> El>>,
}

impl EditActs {
    fn edit<S: 'static>(&mut self, f: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static) {
        self.handlers.push(Box::new(move |e: El| e.on_edit(f)));
    }
    fn submit<S: 'static>(&mut self, f: impl Fn(&mut S, &mut Tx) + 'static) {
        self.handlers.push(Box::new(move |e: El| e.on_submit(f)));
    }
    fn key<S: 'static>(&mut self, f: impl Fn(&mut S, &rune::KeyEvent, &mut Tx) -> bool + 'static) {
        self.handlers.push(Box::new(move |e: El| e.on_input_key(f)));
    }
    fn change<S: 'static>(&mut self, f: impl Fn(&mut S, &mut Tx) + 'static) {
        self.handlers.push(Box::new(move |e: El| e.on_input_change(f)));
    }
    fn selection<S: 'static>(&mut self, f: impl Fn(&mut S, &mut Tx) + 'static) {
        self.handlers.push(Box::new(move |e: El| e.on_input_selection(f)));
    }
    fn paste<S: 'static>(&mut self, f: impl Fn(&mut S, &rune::ClipboardContent, &mut Tx) -> bool + 'static) {
        self.handlers.push(Box::new(move |e: El| e.on_input_paste(f)));
    }
    fn copy<S: 'static>(&mut self, f: impl Fn(&mut S, bool, &mut Tx) -> Option<rune::ClipboardContent> + 'static) {
        self.handlers.push(Box::new(move |e: El| e.on_input_copy(f)));
    }
    fn pill_press<S: 'static>(&mut self, f: impl Fn(&mut S, &str, rune::PointerPress, &mut Tx) -> bool + 'static) {
        self.handlers.push(Box::new(move |e: El| e.on_pill_press(f)));
    }
    fn pill_secondary<S: 'static>(&mut self, f: impl Fn(&mut S, &str, rune::PointerPress, &mut Tx) -> bool + 'static) {
        self.handlers.push(Box::new(move |e: El| e.on_pill_secondary(f)));
    }
    fn field_menu<S: 'static>(
        &mut self,
        build: impl Fn(&mut S, &rune::FieldMenuContext, rune::PopupMenu) -> rune::PopupMenu + 'static,
        on_pick: impl Fn(&mut S, &str, &rune::FieldMenuContext, &mut Tx) + 'static,
    ) {
        self.handlers.push(Box::new(move |e: El| e.field_menu(build, on_pick)));
    }
    fn without_field_menu(&mut self) {
        self.handlers.push(Box::new(|e: El| e.without_field_menu()));
    }
    fn blur<S: 'static>(&mut self, f: impl Fn(&mut S, &mut Tx) + 'static) {
        self.handlers.push(Box::new(move |e: El| e.on_focus_lost(f)));
    }
    fn focus_change<S: 'static>(&mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) {
        self.handlers.push(Box::new(move |e: El| e.on_focus_change(f)));
    }
    fn secondary_press<S: 'static>(&mut self, f: impl Fn(&mut S, rune::PointerPress, &mut Tx) + 'static) {
        self.handlers.push(Box::new(move |e: El| e.on_secondary_press(f)));
    }
    fn visual(&mut self, f: impl FnOnce(El) -> El + 'static) {
        self.visual.push(Box::new(f));
    }
    fn apply(self, mut e: El, disabled: bool) -> El {
        for f in self.visual {
            e = f(e);
        }
        if !disabled {
            for f in self.handlers {
                e = f(e);
            }
        }
        e
    }
}

/// What assistive technology reads for a field's editor: its name (the label, else the
/// placeholder), a description, and whether it can be used.
pub(crate) fn name_field(e: El, label: Option<&str>, placeholder: &str, description: Option<&str>, disabled: bool) -> El {
    let e = match label.filter(|l| !l.is_empty()).or(Some(placeholder).filter(|p| !p.is_empty())) {
        Some(name) => e.label(name),
        None => e,
    };
    e.description(description.unwrap_or_default()).disabled(disabled)
}

#[cfg(test)]
mod builder_tests;
#[cfg(test)]
mod tests;
