use rune::{Color, El, Icon, RichStyle, Span, TextEdit, TextStyle, Tx, el, icon, row};

use crate::{Acts, ControlSize, FocusRingMetrics, Kit, State, headless};

use super::{ActionButton, EditActs, action_button, editor_input_spec, field_shell, trailing_slot};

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
    pub(super) spec: Box<rune::el::InputSpec>,
    secure: bool,
    label: Option<String>,
    description: Option<String>,
    placeholder: String,
    large: bool,
    style: Option<TextStyle>,
    height: Option<f32>,
    width: Option<Option<f32>>,
    leading: Option<Leading>,
    leading_size: Option<f32>,
    plain: bool,
    trailing_prefix: Option<El>,
    trailing: Option<El>,
    copy: bool,
    clear: bool,
    clear_label: Option<String>,
    invalid: bool,
    read_only: bool,
    required: Option<bool>,
    auto_complete: Option<rune::AutoComplete>,
    active: Option<String>,
    state: State,
    edits: EditActs,
    copy_acts: Acts,
    key_preview: Option<Box<dyn FnOnce(El) -> El>>,
}

impl TextInput {
    pub fn new(edit: &TextEdit) -> TextInput {
        TextInput {
            spec: rune::el::InputSpec::acquire_snapshot_certified(edit),
            secure: false,
            label: None,
            description: None,
            placeholder: String::new(),
            large: false,
            style: None,
            height: None,
            width: None,
            leading: None,
            leading_size: None,
            plain: false,
            trailing_prefix: None,
            trailing: None,
            copy: false,
            clear: false,
            clear_label: None,
            invalid: false,
            read_only: false,
            required: None,
            auto_complete: None,
            active: None,
            state: State::Rest,
            edits: EditActs::default(),
            copy_acts: Acts::default(),
            key_preview: None,
        }
    }

    /// The trailing copy or clear button's press.
    pub fn on_action<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.copy_acts.press_tx(f);
        self
    }

    /// Intercept key-down events on the outer field container before [`Self::on_key`], focus
    /// navigation, and editor text handling ([`El::on_key_preview`](rune::El::on_key_preview)).
    /// Runs outermost-first while the inner editor (or a [`Self::trailing`] accessory) holds
    /// focus. Return `true` to consume the key before the editor sees it (for example, to commit
    /// or cancel an inline grid cell edit on `Tab` / `Enter` / `Escape`). Never runs on key-up,
    /// stops at an active modal or inert boundary, and does not make the outer container
    /// focusable. Skipped when disabled.
    ///
    /// ```
    /// # use rune::{Key, KeyEvent, TextEdit, Tx};
    /// # use rune_kit_core::{Kit, TextInput};
    /// # struct App { draft: TextEdit, cancelled: bool }
    /// # let s = App { draft: TextEdit::default(), cancelled: false };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// TextInput::new(&s.draft)
    ///     .on_edit(|s: &mut App| &mut s.draft)
    ///     .on_key_preview(|s: &mut App, ev: &KeyEvent, _| {
    ///         if ev.key == Key::Escape {
    ///             s.cancelled = true;
    ///             return true;
    ///         }
    ///         false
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

    /// Internal prefix placed before [`Self::trailing`] directly inside the `"trailing"` row so
    /// caller-supplied trailing accessories keep stable key paths as the prefix appears or hides.
    #[cfg(feature = "extra-widgets")]
    pub(crate) fn trailing_prefix(mut self, e: El) -> Self {
        self.trailing_prefix = Some(e);
        self
    }

    field_setters! {
        [flag] secure => secure;
        /// The value's direction (`El::dir`): `Direction::Auto` takes it from the text's first strong
        /// character, as `dir="auto"` on an `input` does, so a name in Arabic starts at the right in
        /// a left-to-right window. Defaults to the window's.
        [vis] dir(dir: rune::Direction);
        /// The accessible name ("Search", "Email"), when no visible label names the field. Without
        /// it the placeholder names it. Accessibility-only (not drawn); wrap in [`crate::Field`] for a
        /// visible label.
        [some_into] label(l: impl Into<String>) => label;
        /// `appearance="large"`: 32 points tall.
        [flag] large => large;
        /// Help or a validation error for the inner editor, separate from its name.
        /// Accessibility-only (not drawn); use [`crate::Field::prefix`] / [`crate::Field::suffix`] for
        /// visible wrapped help text.
        [some_into] description(description: impl Into<String>) => description;
        /// The text's type, in place of `ui_compact` (13 / 16): typed text, placeholder, caret and
        /// selection all follow it. Unless [`Self::height`] sets one, the box grows to fit, to the
        /// style's line height plus 12 points if that's taller than 28 (32 with [`Self::large`]),
        /// e.g. `.text_style(TextStyle::new(17.0, 400.0).lh(24.0)).height(56.0)` for a launcher field.
        [some] text_style(style: TextStyle) => style;
        /// The box's height in points, in place of 28 (32 with [`Self::large`]) or the fit to
        /// [`Self::text_style`]. Clamped to at least the text style's line height.
        [val] height(points: f32) => height = crate::controls::finite_pos(points);
        /// Width in points (default 280, or full parent width when [`Kit::fill_fields`] is `true`);
        /// `None` always fills the parent.
        [some] width(w: Option<f32>) => width;
        /// Leading static vector icon before the editor. Replaces any prior [`Self::leading`] element.
        [val] leading_icon(i: &'static Icon) => leading = Some(Leading::Icon(i));
        /// The leading icon's side in points (default 16 at the kit's [`Kit::text_scale`](crate::Kit::text_scale)).
        /// The icon stays vertically centred in the box and the text's start moves with it. Applies to [`Self::leading_icon`].
        [val] leading_icon_size(points: f32) => leading_size = crate::controls::finite_pos(points);
        /// Leading accessory element before the editor (e.g. a text prefix such as `"1:"` or a
        /// custom icon), matching [`Self::trailing`]. Replaces any prior [`Self::leading_icon`].
        [val] leading(e: El) => leading = Some(Leading::El(e));
        /// A borderless field for sitting inside something else, such as a header: no fill, sheen,
        /// shadow, border, hover tint or focus outline, so the surrounding view is the context.
        /// Focus shows only as the caret and selection, and an invalid field only as red text.
        /// Everything else works as in the boxed field, including press-anywhere focus, the
        /// leading icon, trailing slot, copy and clear buttons, and the same inner padding (8 points
        /// before the leading icon or 2 before the text, 8 after the trailing end; the clear button
        /// reaches the right edge). Width and height still apply; use `.width(None)` to fill the
        /// parent. A disabled plain field is dimmed.
        [flag] plain => plain;
        /// Trailing accessory element (e.g. a badge, hint, or reveal/copy buttons).
        [some] trailing(e: El) => trailing;
        [flag] copy_button => copy;
        [flag] clear_button => clear;
        /// Custom accessible name and hover tooltip (`El::help`) for the built-in
        /// [`Self::clear_button`], replacing the localized default (`rune::Label::Clear`, `"Clear"`).
        /// When unset or blank, the clear button uses `rune::Label::Clear` with no tooltip. Has no
        /// effect unless [`Self::clear_button`] is also enabled.
        ///
        /// ```
        /// # use rune::TextEdit;
        /// # use rune_kit_core::{Kit, TextInput};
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
        [some_into] clear_button_label(label: impl Into<String>) => clear_label;
        [crate_edit] on_edit_lens(lens: rune::EditLens) => edit_lens;
        [crate_edit] on_change_handler(handler: rune::TxHandler) => change_handler;
        #[cfg(feature = "extra-widgets")]
        [crate_edit] on_submit_handler(handler: rune::TxHandler) => submit_handler;
        [crate_edit] on_key_handler(handler: rune::KeyHandler) => key_handler;
        #[cfg(feature = "extra-widgets")]
        [crate_edit] on_input_paste_handler(handler: rune::InputPasteHandler) => paste_handler;
        #[cfg(feature = "extra-widgets")]
        [crate_edit] on_blur_handler(handler: rune::TxHandler) => blur_handler;
        #[cfg(feature = "extra-widgets")]
        [crate_edit] on_focus_change_handler(handler: rune::BoolHandler) => focus_change_handler;
    }

    edit_core_forwarders!();
    common_field_setters!("TextInput::new(&s.edit)");
    field_hook_forwarders!("TextInput::new(&s.edit)");
    rich_forwarders!();

    /// Applies editable combobox popup ARIA attributes (`role="combobox"`, `aria-expanded`, and
    /// `aria-controls`) directly onto the inner editable node.
    pub(crate) fn combobox_popup(mut self, expanded: bool, controls_key: String) -> Self {
        self.edits.visual(move |e| e.role("combobox").expanded(expanded).controls(controls_key));
        self
    }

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
        let (edit_secure, edit_focused) = (self.spec.edit.is_secure(), self.spec.edit.focused);
        let has_text = !self.spec.edit.text.is_empty()
            || self.spec.edit.preedit().is_some_and(|(pre, _)| !pre.is_empty());
        let show_clear = self.clear && has_text;
        let raw = editor_input_spec(k, self.spec, style, ink, self.placeholder.clone(), hint).grow(1.0).shrink().min_w(0.0);
        let field = headless::TextField::wrap(raw)
            .single_line()
            .label_opt(self.label)
            .placeholder_text(self.placeholder)
            .description_opt(self.description)
            .disabled(disabled)
            .invalid(self.invalid)
            .read_only(self.read_only)
            .required_opt(self.required)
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
                    el().key("leading")
                        .pl(m.padding_x)
                        .center()
                        .child(icon(i, self.leading_size.unwrap_or_else(|| k.text_size(16.0))).color(c.icon_muted))
                        .a11y_hidden(),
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
        let mut e = headless::TextField::textbox_container(row()).h(height).pr(m.padding_x).gap(8.0).child(value);
        let default_w = (!k.fill_fields()).then_some(280.0);
        let width = self.width.map_or(default_w, |w| crate::controls::sanitize_opt_width(w, default_w));
        e = match width {
            Some(w) => e.w(w),
            None => e.w_full(),
        };
        match (self.trailing_prefix, self.trailing) {
            (Some(p), Some(t)) => {
                e = e.child(row().key("trailing").self_center().center_y().gap(2.0).child(p).child(t));
            }
            (Some(p), None) => e = e.child(trailing_slot(p)),
            (None, Some(t)) => e = e.child(trailing_slot(t)),
            (None, None) => {}
        }
        if (self.copy && !(self.secure || edit_secure)) || show_clear {
            let (label, help, glyph, side, radius) = if show_clear {
                let (label, help) = match self.clear_label.filter(|l| !l.trim().is_empty()) {
                    Some(label) => (label.clone(), Some(label)),
                    None => (rune::labels::label(rune::Label::Clear), None),
                };
                let glyph_delta = k.text_size(16.0) - 16.0;
                let custom_ib = k.metrics.icon_button.is_some_and(|ib| {
                    let scale = k.text_scale();
                    let def = crate::IconButtonMetrics::kit(k).regular;
                    let expected_icon = (def.icon as f64 * scale as f64) as f32;
                    let expected_size = (def.size as f64 + (expected_icon as f64 - def.icon as f64)) as f32;
                    (ib.regular.size - expected_size).abs() > 1e-3
                        || (ib.regular.icon - expected_icon).abs() > 1e-3
                        || (ib.regular.radius - def.radius).abs() > 1e-3
                });
                let (raw_side, radius) = if custom_ib {
                    let ib = k.raw_icon_button_metrics(ControlSize::Regular);
                    (ib.size, ib.radius)
                } else {
                    (28.0 + glyph_delta, k.radius.md)
                };
                let side = raw_side.min(height.max(0.0)) - glyph_delta;
                (label, help, k.glyph.clear, side, radius)
            } else {
                (rune::labels::label(rune::Label::Copy), None, k.glyph.copy, 20.0, k.radius.sm)
            };
            let fr = k.focus_ring_metrics_or(FocusRingMetrics::inset(2.0));
            let mut b = action_button(
                k,
                ActionButton { key: "action", label, help, glyph, side, radius, icon_color: c.icon_muted },
                disabled,
                self.copy_acts,
            )
            .self_center()
            // Inside by default, clear of the field's edge (`text-input.css`, opencode#64909).
            .focus_ring(fr.width, fr.offset, c.border_focus);
            if show_clear {
                b = b.mr(-m.padding_x);
            }
            e = e.child(b);
        }
        let mut e = field_shell(k, e, self.plain, self.state, self.invalid, edit_focused);
        if !disabled && let Some(preview) = self.key_preview {
            e = preview(e);
        }
        e
    }
}
