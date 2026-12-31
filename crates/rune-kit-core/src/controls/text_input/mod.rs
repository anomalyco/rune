//! TextInput and Textarea (`@opencode/ui` forms/text-input, forms/textarea), and the older
//! TextField (`components/text-field`).

use rune::{Color, El, Icon, RichStyle, TextStyle, icon, row};

use crate::{Acts, Kit, State};

pub(crate) fn kit_rich_style(k: &Kit) -> RichStyle {
    RichStyle {
        link: k.role_color(crate::TextRole::Link),
        code_fg: k.roles.code,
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

/// Shared inner `text_input` setup for `TextInput`, `TextArea`, `TextField`, and `CodeEditor`:
/// wraps a pooled [`rune::el::InputSpec`] snapshot into `El` without discarding or re-cloning it.
pub(crate) fn editor_input_spec(
    k: &Kit,
    spec: Box<rune::el::InputSpec>,
    style: TextStyle,
    ink: Color,
    placeholder: String,
    hint: Color,
) -> El {
    spec.into_text_input(style)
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
    let glyph = k.text_size(16.0);
    let side = k.touch_floor(spec.side + glyph - 16.0);
    let mut b = row()
        .key(spec.key)
        .role("button")
        .label(spec.label)
        .size(side, side)
        .center()
        .radius(spec.radius)
        .child(icon(spec.glyph, glyph).color(spec.icon_color))
        .disabled(disabled);
    if let Some(help) = spec.help {
        b = b.help(help);
    }
    if disabled { b } else { acts.apply(k.interactive(b.hit()), true) }
}

#[inline(never)]
pub(super) fn push_spans(edits: &mut EditActs, spans: Vec<rune::Span>) {
    edits.visual(move |e| e.spans(spans));
}
#[inline(never)]
pub(super) fn push_spans_with_preedit(edits: &mut EditActs, spans: Vec<rune::Span>) {
    edits.visual(move |e| e.spans_with_preedit(spans));
}
#[inline(never)]
pub(super) fn push_replace_range(edits: &mut EditActs, range: std::ops::Range<usize>, replacement: String) {
    edits.visual(move |e| e.replace_range(range, replacement));
}
#[inline(never)]
pub(super) fn push_replace_ranges(edits: &mut EditActs, list: Vec<(std::ops::Range<usize>, String)>) {
    edits.visual(move |e| e.replace_ranges(list));
}
#[inline(never)]
pub(super) fn push_conceal(edits: &mut EditActs, ranges: Vec<std::ops::Range<usize>>) {
    edits.visual(move |e| e.conceal(ranges));
}
#[inline(never)]
pub(super) fn push_line_fills(edits: &mut EditActs, fills: Vec<rune::LineFill>) {
    edits.visual(move |e| e.line_fills(fills));
}
#[inline(never)]
pub(super) fn push_no_wrap_ranges(edits: &mut EditActs, ranges: Vec<std::ops::Range<usize>>) {
    edits.visual(move |e| e.no_wrap_ranges(ranges));
}
#[inline(never)]
pub(super) fn push_span_boxes(edits: &mut EditActs, boxes: Vec<(std::ops::Range<usize>, rune::SpanBox)>) {
    edits.visual(move |e| e.span_boxes(boxes));
}

/// Shared declarative setters and `self.edits.*` forwarders for `TextInput`, `TextArea`, and `TextField`.
macro_rules! field_setters {
    () => {};
    ($(#[$m:meta])* [set] $f:ident($p:ident: $T:ty) => $field:ident; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$field = $p; self }
        field_setters!($($rest)*);
    };
    ($(#[$m:meta])* [flag] $f:ident => $field:ident; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self) -> Self { self.$field = true; self }
        field_setters!($($rest)*);
    };
    ($(#[$m:meta])* [some] $f:ident($p:ident: $T:ty) => $field:ident; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$field = Some($p); self }
        field_setters!($($rest)*);
    };
    ($(#[$m:meta])* [into] $f:ident($p:ident: impl Into<String>) => $field:ident; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $p: impl Into<String>) -> Self { self.$field = $p.into(); self }
        field_setters!($($rest)*);
    };
    ($(#[$m:meta])* [some_into] $f:ident($p:ident: impl Into<String>) => $field:ident; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $p: impl Into<String>) -> Self { self.$field = Some($p.into()); self }
        field_setters!($($rest)*);
    };
    ($(#[$m:meta])* [val] $f:ident($($p:ident: $T:ty),*) => $field:ident = $e:expr; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $($p: $T),*) -> Self { self.$field = $e; self }
        field_setters!($($rest)*);
    };
    ($(#[$m:meta])* [vis] $f:ident($($p:ident: $T:ty),+); $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $($p: $T),+) -> Self { self.edits.visual(move |e| e.$f($($p),+)); self }
        field_setters!($($rest)*);
    };
    ($(#[$m:meta])* [vis_unit] $f:ident; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self) -> Self { self.edits.visual(El::$f); self }
        field_setters!($($rest)*);
    };
    ($(#[$m:meta])* [vis_iter] $f:ident($p:ident: $T:ty) => $helper:ident; $($rest:tt)*) => {
        $(#[$m])*
        #[inline]
        pub fn $f(mut self, $p: $T) -> Self {
            super::$helper(&mut self.edits, $p.into_iter().collect());
            self
        }
        field_setters!($($rest)*);
    };
    ($(#[$m:meta])* [edit $S:ident] $f:ident($($p:ident: $T:ty),+) => $act:ident($($arg:expr),+); $($rest:tt)*) => {
        $(#[$m])* #[inline] pub fn $f<$S: 'static>(mut self, $($p: $T),+) -> Self { self.edits.$act($($arg),+); self }
        field_setters!($($rest)*);
    };
    ($(#[$m:meta])* [edit_unit] $f:ident => $act:ident; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self) -> Self { self.edits.$act(); self }
        field_setters!($($rest)*);
    };
    ($(#[$m:meta])* [crate_edit] $f:ident($p:ident: $T:ty) => $act:ident; $($rest:tt)*) => {
        $(#[$m])* pub(crate) fn $f(mut self, $p: $T) -> Self { self.edits.$act($p); self }
        field_setters!($($rest)*);
    };
}

macro_rules! hook_doctest_method {
    ($ctor:literal; $desc:literal; $head:literal; $tail:literal; $f:ident<$S:ident>($($p:ident: $T:ty),+) => $act:ident($($arg:expr),+)) => {
        #[doc = concat!(
            $desc,
            "\n```\n# use rune::TextEdit;\n# use rune_kit_core::{Kit, TextArea, TextField, TextInput};\n",
            $head,
            "\n# let k = Kit::neutral(true);\n# let _ =\n",
            $ctor,
            $tail,
            "\n# ;\n```"
        )]
        #[inline]
        pub fn $f<$S: 'static>(mut self, $($p: $T),+) -> Self {
            self.edits.$act($($arg),+);
            self
        }
    };
}

/// Core edit/placeholder builders shared across `TextInput`, `TextArea`, and `TextField`.
macro_rules! edit_core_forwarders {
    ($(#[$submit_doc:meta])*) => {
        field_setters! {
            [into] placeholder(p: impl Into<String>) => placeholder;
            [edit S] on_edit(f: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static) => edit_lens(rune::EditLens::new(f));
            /// Fallible [`Self::on_edit`] ([`El::on_edit_opt`](rune::El::on_edit_opt)): returning `None`
            /// drops events and focus sync for this field when its [`TextEdit`] is gone.
            [edit S] on_edit_opt(f: impl for<'a> Fn(&'a mut S) -> Option<&'a mut TextEdit> + 'static) => edit_lens(rune::EditLens::new_opt(f));
            $(#[$submit_doc])*
            [edit S] on_submit(f: impl Fn(&mut S, &mut Tx) + 'static) => submit_handler(rune::TxHandler::new(f));
        }
    };
}

/// Shared visual/edit/state builders common to `TextInput` and `TextArea`.
macro_rules! common_field_setters {
    ($ctor:literal) => {
        field_setters! {
            /// Show the text without enabling undo, copy, cut, IME or accessibility text.
            /// Toggling preserves the model selection until a hidden edit or navigation occurs.
            [vis] revealed(revealed: bool);
            /// Mark misspelled words and offer their suggestions in the field's menu (`El::spellcheck`).
            [vis] spellcheck(on: bool);
            /// Configure automatic text substitutions (Smart Quotes, Smart Dashes, and system
            /// Text Replacement) for this field ([`El::text_substitutions`](rune::El::text_substitutions)).
            /// Off by default; automatically suppressed on secure, URL, email, and numeric fields.
            [vis] text_substitutions(subs: rune::TextSubstitutions);
            /// Enable or disable Smart Quotes (`“`/`”`, `‘`/`’`) on this field
            /// ([`El::smart_quotes`](rune::El::smart_quotes)).
            [vis] smart_quotes(on: bool);
            /// Enable or disable Smart Dashes (`--` -> `–`, `---` -> `—`) on this field
            /// ([`El::smart_dashes`](rune::El::smart_dashes)).
            [vis] smart_dashes(on: bool);
            /// Enable or disable automatic double-space period substitution (`"  "` -> `". "`) on
            /// this field ([`El::smart_period`](rune::El::smart_period)).
            [vis] smart_period(on: bool);
            /// Enable or disable system Text Replacement on this field
            /// ([`El::text_replacement`](rune::El::text_replacement)).
            [vis] text_replacement(on: bool);
            [edit_unit] animate_edit_layout => animate_edit_layout;
            /// Virtual keyboard Enter/Return key action hint
            /// ([`El::enter_key_hint`](rune::El::enter_key_hint), HTML `enterkeyhint`).
            [vis] enter_key_hint(hint: rune::EnterKeyHint);
            [edit S] on_change(f: impl Fn(&mut S, &mut Tx) + 'static) => change_handler(rune::TxHandler::new(f));
            [edit S] on_key(f: impl Fn(&mut S, &rune::KeyEvent, &mut Tx) -> bool + 'static) => key_handler(rune::KeyHandler::new(f));
            [set] invalid(i: bool) => invalid;
            /// Marks the inner editable node as required before submitting (ARIA
            /// `aria-required`, [`El::required`](rune::El::required)). Unset by default.
            [some] required(required: bool) => required;
            /// How typing in this field suggests or completes values
            /// ([`El::auto_complete`](rune::El::auto_complete), ARIA `aria-autocomplete`).
            /// Leave unset for ARIA's implicit `none` default.
            [some] auto_complete(mode: rune::AutoComplete) => auto_complete;
            /// The suggestion this field's arrow keys highlight, by its key
            /// ([`El::active_descendant`](rune::El::active_descendant), ARIA
            /// `aria-activedescendant`): focus stays in the field while a screen reader reads
            /// the highlighted row. Passing `None` or `Some("")` clears the reference.
            [val] active_descendant(key: Option<impl Into<String>>) => active = key.map(Into::into);
        }
        #[doc = concat!(
            "Scroll enclosing scroll viewports to bring this field's caret into view when it gains\n",
            "focus ([`El::reveal_caret_on_focus`](rune::El::reveal_caret_on_focus)). Off by default (`false`).\n\n",
            "```\n# use rune::TextEdit;\n# use rune_kit_core::{Kit, TextArea, TextInput};\n",
            "# struct App { edit: TextEdit }\n# let s = App { edit: TextEdit::default() };\n",
            "# let k = Kit::neutral(true);\n# let _ =\n",
            $ctor, ".reveal_caret_on_focus(true).on_edit(|s: &mut App| &mut s.edit).build(&k)\n# ;\n```"
        )]
        pub fn reveal_caret_on_focus(mut self, on: bool) -> Self {
            self.edits.visual(move |e| e.reveal_caret_on_focus(on));
            self
        }
        /// Configures modifier+click additive multi-caret placement and dragging
        /// ([`El::multi_caret_click`](rune::El::multi_caret_click)). Off by default
        /// ([`MultiCaretClick::Off`](rune::MultiCaretClick::Off)).
        #[inline]
        pub fn multi_caret_click(mut self, mode: impl Into<rune::MultiCaretClick>) -> Self {
            let mode: rune::MultiCaretClick = mode.into();
            self.edits.multi_caret_click(mode);
            self
        }
        #[doc = concat!(
            "Make the field read-only ([`El::read_only`](rune::El::read_only)): keeps focus, caret,\n",
            "keyboard and pointer navigation/selection, and Copy while refusing typing, Cut, Paste,\n",
            "Undo/Redo, IME, and spellcheck edits. Pair with [`Self::on_edit`] so the runtime can\n",
            "move the caret and selection in your [`TextEdit`].\n\n",
            "```\n# use rune::TextEdit;\n# use rune_kit_core::{Kit, TextArea, TextInput};\n",
            "# struct App { edit: TextEdit }\n# let s = App { edit: TextEdit::default() };\n",
            "# let k = Kit::neutral(true);\n# let _ =\n",
            $ctor, ".read_only(true).on_edit(|s: &mut App| &mut s.edit).build(&k)\n# ;\n```"
        )]
        pub fn read_only(mut self, read_only: bool) -> Self {
            self.read_only = read_only;
            self
        }
        /// Opt into coalescing consecutive same-frame plain text edits when this field's binding
        /// and edit policy stay stable without callbacks ([`El::coalesce_edits`](rune::El::coalesce_edits)).
        /// May borrow `on_edit` once across a contiguous plain-text burst (so `on_edit` must stay a
        /// side-effect-free accessor). Off by default (`false`).
        pub fn coalesce_edits(mut self, on: bool) -> Self {
            self.edits.visual(move |e| e.coalesce_edits(on));
            self
        }
        crate::controls::state_setters!();
    };
}

/// The rich-text builders every field forwards to its inner text element.
macro_rules! rich_forwarders {
    () => {
        #[inline]
        pub fn spans(mut self, spans: impl Into<Vec<Span>>) -> Self {
            super::push_spans(&mut self.edits, spans.into());
            self
        }
        /// Like [`Self::spans`], taking byte offsets into `TextEdit::text_with_preedit` so an
        /// active IME composition can be styled ([`El::spans_with_preedit`](rune::El::spans_with_preedit)).
        #[inline]
        pub fn spans_with_preedit(mut self, spans: impl Into<Vec<Span>>) -> Self {
            super::push_spans_with_preedit(&mut self.edits, spans.into());
            self
        }
        #[inline]
        pub fn decorations(self, spans: impl Into<Vec<Span>>) -> Self {
            self.spans(spans)
        }
        #[inline]
        pub fn replace_range(mut self, range: std::ops::Range<usize>, replacement: impl Into<String>) -> Self {
            super::push_replace_range(&mut self.edits, range, replacement.into());
            self
        }
        #[inline]
        pub fn replace_ranges<S: Into<String>>(
            mut self,
            replacements: impl IntoIterator<Item = (std::ops::Range<usize>, S)>,
        ) -> Self {
            super::push_replace_ranges(
                &mut self.edits,
                replacements.into_iter().map(|(r, s)| (r, s.into())).collect(),
            );
            self
        }
        field_setters! {
            [vis_iter] conceal(ranges: impl IntoIterator<Item = std::ops::Range<usize>>) => push_conceal;
            [vis] text_byte_order(enabled: bool);
            [vis] rich_style(style: RichStyle);
            [vis] code_block_style(style: rune::CodeBlockStyle);
            [vis] code_line_numbers(on: bool);
            [vis] code_padding(pad_x: f32, pad_y: f32);
            [vis] code_spacing(margin_y: f32);
            [vis] code_line_number_color(color: Color);
            [vis] code_gutter_divider(color: Color);
            /// See [`El::inline_code_box`](rune::El::inline_code_box).
            [vis] inline_code_box(style: rune::SpanBox);
            /// See [`El::span_box`](rune::El::span_box).
            [vis] span_box(range: std::ops::Range<usize>, style: rune::SpanBox);
            /// See [`El::span_boxes`](rune::El::span_boxes).
            [vis_iter] span_boxes(boxes: impl IntoIterator<Item = (std::ops::Range<usize>, rune::SpanBox)>) => push_span_boxes;
            /// See [`El::line_fill`](rune::El::line_fill).
            [vis] line_fill(fill: rune::LineFill);
            /// See [`El::line_fills`](rune::El::line_fills).
            [vis_iter] line_fills(fills: impl IntoIterator<Item = rune::LineFill>) => push_line_fills;
            /// See [`El::line_layouts`](rune::El::line_layouts).
            [vis] line_layouts(layouts: Vec<rune::LineLayout>);
            /// See [`El::no_wrap_range`](rune::El::no_wrap_range).
            [vis] no_wrap_range(range: std::ops::Range<usize>);
            /// See [`El::no_wrap_ranges`](rune::El::no_wrap_ranges).
            [vis_iter] no_wrap_ranges(ranges: impl IntoIterator<Item = std::ops::Range<usize>>) => push_no_wrap_ranges;
            /// See [`El::pill_icon`](rune::El::pill_icon).
            [vis] pill_icon(icon: impl Fn(&str) -> Option<&'static Icon> + 'static);
            /// See [`El::pill_image`](rune::El::pill_image).
            [vis] pill_image(image: impl Fn(&str) -> Option<rune::Pixels> + 'static);
            /// See [`El::pill_inline_image`](rune::El::pill_inline_image).
            [vis] pill_inline_image(image: impl Fn(&str) -> Option<rune::InlineImage> + 'static);
            /// See [`El::pill_style`](rune::El::pill_style).
            [vis] pill_style(style: impl Fn(&str) -> rune::PillStyle + 'static);
            /// See [`El::pill_colors`](rune::El::pill_colors).
            [vis] pill_colors(bg: Color, fg: Option<Color>);
            /// See [`El::pill_copy_text`](rune::El::pill_copy_text).
            [vis] pill_copy_text(f: impl Fn(&str) -> Option<String> + 'static);
            /// The insertion caret colour, keeping the kit's selection highlight
            /// ([`El::caret_color`](rune::El::caret_color)). Defaults to the field's text colour.
            [vis] caret_color(color: Color);
            /// Whether the insertion caret blinks while focused ([`El::caret_blink`](rune::El::caret_blink)).
            /// On by default; pass `false` for a steady caret.
            [vis] caret_blink(on: bool);
            /// Configures the insertion caret's geometry and optional smooth pulse animation
            /// ([`El::caret_style`](rune::El::caret_style)).
            [vis] caret_style(style: rune::CaretStyle);
            /// The text selection highlight colour, keeping the caret colour
            /// ([`El::selection_color`](rune::El::selection_color)). Defaults to [`Kit::selection`].
            [vis] selection_color(color: Color);
            /// Active and inactive selection highlight and glyph ink
            /// ([`El::selection_style`](rune::El::selection_style)). Takes precedence over
            /// [`Self::selection_color`].
            [vis] selection_style(style: rune::SelectionStyle);
            /// Whether double-clicking a word on Windows widens the selection over immediately
            /// following spaces and tabs
            /// ([`El::trailing_space_on_double_click`](rune::El::trailing_space_on_double_click)).
            /// Inherits the enclosing subtree's setting (or Windows' default `true`) when unset; pass
            /// `false` for code fields.
            [vis] trailing_space_on_double_click(on: bool);
            /// Virtual keyboard layout and input mode hint ([`El::input_mode`](rune::El::input_mode)).
            [vis] input_mode(mode: rune::InputMode);
            /// Browser and OS autofill hint ([`El::autofill`](rune::El::autofill), HTML `autocomplete`).
            [vis] autofill(hint: rune::Autofill);
            /// Override virtual keyboard auto-capitalization
            /// ([`El::autocapitalize`](rune::El::autocapitalize), HTML `autocapitalize`).
            [vis] autocapitalize(mode: rune::Autocapitalize);
            /// Override virtual keyboard autocorrection, suggestions, and smart punctuation
            /// ([`El::autocorrect`](rune::El::autocorrect), HTML `autocorrect`).
            [vis] autocorrect(on: bool);
            /// Ask the platform input method not to learn from text typed into this field without
            /// masking it ([`El::private_input`](rune::El::private_input)).
            [vis] private_input(on: bool);
            /// The most characters this field takes ([`El::max_len`](rune::El::max_len), Unicode
            /// scalar values): typing past it does nothing, and a paste or IME commit is cut to fit
            /// at a grapheme's edge.
            [vis] max_len(n: usize);
            /// Length budget with explicit counting unit and enforcement scope
            /// ([`El::input_budget`](rune::El::input_budget), e.g.
            /// [`InputBudget::utf16_user`](rune::InputBudget::utf16_user) for browser `maxlength` parity).
            [vis] input_budget(budget: rune::InputBudget);
            /// Mark the inner editor as the control an enclosing [`El::modal`](rune::El::modal) (or
            /// popover under [`Cx::focus_into_popovers`](rune::Cx::focus_into_popovers)) focuses when
            /// it opens ([`El::autofocus`](rune::El::autofocus)).
            [vis_unit] autofocus;
            /// Select all text when focused via keyboard (`Tab`), `autofocus`, or programmatic focus,
            /// leaving pointer clicks to place the caret where clicked
            /// ([`El::select_all_on_focus`](rune::El::select_all_on_focus)). Off by default (`false`).
            [vis] select_all_on_focus(on: bool);
            /// Whether dragging inside a non-empty selection starts a built-in text drag
            /// ([`El::drag_selection`](rune::El::drag_selection)). On by default (`true`).
            [vis] drag_selection(on: bool);
            /// Whether dropping plain text inserts it into this field
            /// ([`El::accepts_text_drop`](rune::El::accepts_text_drop)). On by default (`true`).
            [vis] accepts_text_drop(on: bool);
        }
    };
}

/// Physical-input, secondary-press, and paste hooks every field forwards to its inner editor
/// (skipped when disabled).
macro_rules! field_hook_forwarders {
    ($ctor:literal) => {
        hook_doctest_method!(
            $ctor;
            "Receives raw physical keyboard events on the focused inner editor before logical\nediting, app shortcuts, and focus navigation ([`El::on_physical_input`](rune::El::on_physical_input)).\nMatch `PhysicalInput::Key { pressed: true, .. }` for key presses and check\n`tx.key_fallback().is_none()` before returning `true` so pending window and menu\nfallback actions still fall through. Skipped when disabled.";
            "# use rune::{PhysicalInput, PhysicalKeyCode};\n# struct App { edit: TextEdit, presses: usize }\n# let s = App { edit: TextEdit::default(), presses: 0 };";
            ".on_edit(|s: &mut App| &mut s.edit).on_physical_input(|s: &mut App, ev, tx| { if tx.key_fallback().is_some() { return false; } if let PhysicalInput::Key { key: PhysicalKeyCode::KeyA, pressed: true, .. } = ev { s.presses += 1; return true; } false }).build(&k)";
            on_physical_input<S>(f: impl Fn(&mut S, &rune::PhysicalInput, &mut Tx) -> bool + 'static) => physical_input_handler(rune::PhysicalInputHandler::new(f))
        );
        /// Installs a pre-erased [`PhysicalInputHandler`](rune::PhysicalInputHandler) on the
        /// focused inner editor ([`El::on_physical_input_handler`](rune::El::on_physical_input_handler)).
        /// Match `PhysicalInput::Key { pressed: true, .. }` for key presses and check
        /// `tx.key_fallback().is_none()` before returning `true` so pending window and menu
        /// fallback actions still fall through. Skipped when disabled.
        pub fn on_physical_input_handler(mut self, handler: rune::PhysicalInputHandler) -> Self {
            self.edits.physical_input_handler(handler);
            self
        }
        hook_doctest_method!(
            $ctor;
            "Secondary press (right-click, control-click, Menu, Shift+F10) on the inner editor in\nplace of the default field menu (`El::on_secondary_press`). Skipped when disabled.";
            "# use rune::PointerPress;\n# struct App { edit: TextEdit, menu: Option<PointerPress> }\n# let s = App { edit: TextEdit::default(), menu: None };";
            ".on_edit(|s: &mut App| &mut s.edit).on_secondary_press(|s: &mut App, p, _| s.menu = Some(p)).build(&k)";
            on_secondary_press<S>(f: impl Fn(&mut S, rune::PointerPress, &mut Tx) + 'static) => secondary_press_handler(rune::PointerHandler::new(move |s: &mut S, p: rune::PointerEvent, tx: &mut Tx| f(s, p.window(), tx)))
        );
        hook_doctest_method!(
            $ctor;
            "Intercept pastes into the focused inner editor (`El::on_input_paste`): return `true` to\nconsume or `false` for default plain-text insertion. Skipped when disabled.";
            "# struct App { edit: TextEdit }\n# let s = App { edit: TextEdit::default() };";
            ".on_edit(|s: &mut App| &mut s.edit).on_input_paste(|s: &mut App, c, _| !c.files().is_empty()).build(&k)";
            on_input_paste<S>(f: impl Fn(&mut S, &rune::ClipboardContent, &mut Tx) -> bool + 'static) => paste_handler(rune::InputPasteHandler::new(f))
        );
        hook_doctest_method!(
            $ctor;
            "Intercept Copy and Cut on the focused inner editor (`El::on_input_copy`) across both\nkeyboard shortcuts and the context menu. Skipped when disabled.";
            "# struct App { edit: TextEdit }\n# let s = App { edit: TextEdit::default() };";
            ".on_edit(|s: &mut App| &mut s.edit).on_input_copy(|s: &mut App, _cut, _| Some(rune::ClipboardContent::new(s.edit.selected()))).build(&k)";
            on_input_copy<S>(f: impl Fn(&mut S, bool, &mut Tx) -> Option<rune::ClipboardContent> + 'static) => copy_handler(rune::InputCopyHandler::new(f))
        );
        hook_doctest_method!(
            $ctor;
            "Called after the inner editor's caret or selection moves from keys, clicks, drags, or\nedits ([`El::on_input_selection`](rune::El::on_input_selection)), in the same turn\nbefore the view rebuilds. Skipped when disabled.";
            "# struct App { edit: TextEdit, sel: (usize, usize) }\n# let s = App { edit: TextEdit::default(), sel: (0, 0) };";
            ".on_edit(|s: &mut App| &mut s.edit).on_input_selection(|s: &mut App, _| s.sel = (s.edit.anchor, s.edit.focus)).build(&k)";
            on_input_selection<S>(f: impl Fn(&mut S, &mut Tx) + 'static) => selection_handler(rune::TxHandler::new(f))
        );
        hook_doctest_method!(
            $ctor;
            "Primary press (left-click or touch tap) interceptor on the inner editor\n([`El::on_input_press`](rune::El::on_input_press)): runs before focus, caret\nplacement, or selection drag. Return `true` to claim the press without disturbing\nfocus, caret, existing selection, or scroll offset, or `false` to fall through.\nSkipped when disabled.";
            "# struct App { edit: TextEdit, hit: Option<usize> }\n# let s = App { edit: TextEdit::default(), hit: None };";
            ".on_edit(|s: &mut App| &mut s.edit).on_input_press(|s: &mut App, p, _| { s.hit = p.glyph_offset(); false }).build(&k)";
            on_input_press<S>(f: impl Fn(&mut S, &rune::InputPress, &mut Tx) -> bool + 'static) => input_press_handler(rune::InputPressHandler::new(f))
        );
        hook_doctest_method!(
            $ctor;
            "Primary press (left-click or tap) on a [`Mark::Pill`](rune::Mark::Pill) chip inside\nthe inner editor ([`El::on_pill_press`](rune::El::on_pill_press)): return `true` to\nconsume before caret placement, or `false` to fall through. Skipped when disabled.";
            "# struct App { edit: TextEdit, picked: Option<String> }\n# let s = App { edit: TextEdit::default(), picked: None };";
            ".on_edit(|s: &mut App| &mut s.edit).on_pill_press(|s: &mut App, id, _, _| { s.picked = Some(id.to_owned()); true }).build(&k)";
            on_pill_press<S>(f: impl Fn(&mut S, &str, rune::PointerPress, &mut Tx) -> bool + 'static) => pill_press_handler(rune::PillPressHandler::new(f))
        );
        hook_doctest_method!(
            $ctor;
            "Secondary press (right-click or macOS control-click) on a\n[`Mark::Pill`](rune::Mark::Pill) chip inside the inner editor\n([`El::on_pill_secondary`](rune::El::on_pill_secondary)): return `true` to consume or\n`false` to fall through to the field menu. Skipped when disabled.";
            "# use rune::PointerPress;\n# struct App { edit: TextEdit, menu: Option<(String, PointerPress)> }\n# let s = App { edit: TextEdit::default(), menu: None };";
            ".on_edit(|s: &mut App| &mut s.edit).on_pill_secondary(|s: &mut App, id, p, _| { s.menu = Some((id.to_owned(), p)); true }).build(&k)";
            on_pill_secondary<S>(f: impl Fn(&mut S, &str, rune::PointerPress, &mut Tx) -> bool + 'static) => pill_secondary_handler(rune::PillPressHandler::new(f))
        );
        field_setters! {
            /// Extend or customize the inner editor's built-in context menu across every platform
            /// ([`El::field_menu`](rune::El::field_menu)). Skipped when disabled.
            [edit S] field_menu(
                build: impl Fn(&mut S, &rune::FieldMenuContext, rune::PopupMenu) -> rune::PopupMenu + 'static,
                on_pick: impl Fn(&mut S, &str, &rune::FieldMenuContext, &mut Tx) + 'static
            ) => field_menu_handler(rune::FieldMenuBuildHandler::new(build), rune::FieldMenuPickHandler::new(on_pick));
            /// Suppress the inner editor's built-in context menu while keeping secondary-button focus,
            /// caret placement, and spellcheck word selection
            /// ([`El::without_field_menu`](rune::El::without_field_menu)). Skipped when disabled.
            [edit_unit] without_field_menu => without_field_menu;
        }
        hook_doctest_method!(
            $ctor;
            "Called when the focused inner editor loses focus: the window losing focus (another\napp, a hidden window), Tab, a click elsewhere or `Tx::focus` moving it off, so a form\ncan commit a half-typed value. Use [`Self::on_focus_change`] for in-window focus gain\nand loss that stays silent on window deactivation and return. Return stays\n[`Self::on_submit`]. An open IME composition is finished first. Not called for a field\nremoved from the view while focused. Skipped when disabled. Keys are untouched: held\nmodifiers still release ([`El::on_focus_lost`](rune::El::on_focus_lost)).";
            "# struct App { edit: TextEdit, saved: String }\n# impl App { fn commit(&mut self) { self.saved = self.edit.text.clone(); } }\n# let s = App { edit: TextEdit::default(), saved: String::new() };";
            ".on_edit(|s: &mut App| &mut s.edit).on_submit(|s: &mut App, _| s.commit()).on_blur(|s: &mut App, _| s.commit()).build(&k)";
            on_blur<S>(f: impl Fn(&mut S, &mut Tx) + 'static) => blur_handler(rune::TxHandler::try_new(f))
        );
        hook_doctest_method!(
            $ctor;
            "Called with `true` when the inner editor gains focus and `false` when focus leaves it\ninside the window: Tab, pointer clicks, assistive technology, programmatic\n[`Tx::focus`](rune::Tx::focus)/[`Tx::blur`](rune::Tx::blur), modal autofocus/return,\nand disabling or removing the field while focused\n([`El::on_focus_change`](rune::El::on_focus_change)). Stays silent on window\ndeactivation and return (use [`Self::on_blur`] when window deactivation should also\nnotify). Read [`Tx::focus_visible`](rune::Tx::focus_visible) inside the callback to\ndistinguish keyboard focus from pointer focus. Skipped when disabled.";
            "# struct App { edit: TextEdit, active: bool }\n# let s = App { edit: TextEdit::default(), active: false };";
            ".on_edit(|s: &mut App| &mut s.edit).on_focus_change(|s: &mut App, focused, _| s.active = focused).build(&k)";
            on_focus_change<S>(f: impl Fn(&mut S, bool, &mut Tx) + 'static) => focus_change_handler(rune::BoolHandler::new(f))
        );
    };
}

mod area;
mod field;
mod input;

pub use area::TextArea;
pub use field::TextField;
pub use input::TextInput;

use rune_headless::EditActs;
#[cfg(feature = "code-editor")]
pub(crate) use rune_headless::name_field;

#[cfg(test)]
mod a11y_state_tests;
#[cfg(test)]
mod builder_tests;
#[cfg(test)]
mod fill_and_wrap_tests;
#[cfg(test)]
mod no_wrap_tests;
#[cfg(test)]
mod pool_reuse_tests;
#[cfg(test)]
mod select_all_tests;
#[cfg(test)]
mod tests;
