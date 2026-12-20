use rune::{Color, El, Icon, RichStyle, Span, TextEdit, TextStyle, Tx, col, row, text};

use crate::{Acts, Kit, State, headless};

use super::{ActionButton, EditActs, action_button, editor_input_spec, trailing_slot};

/// The older labelled field (`components/text-field`): label over a bordered 32 point input.
///
/// Draws a visible label and a wrapped, assertive [`Self::error`] line, but has no `secure`,
/// `on_change` or visible help text. Prefer [`crate::Field`] with [`crate::TextInput`] or
/// [`crate::TextArea`] for new forms.
pub struct TextField {
    label: String,
    description: Option<String>,
    pub(super) spec: Box<rune::el::InputSpec>,
    placeholder: String,
    hide_label: bool,
    ghost: bool,
    multiline: bool,
    copyable: bool,
    trailing: Option<El>,
    error: Option<String>,
    state: State,
    edits: EditActs,
    copy_acts: Acts,
}

impl TextField {
    #[inline]
    pub fn new(label: impl Into<String>, edit: &TextEdit) -> TextField {
        Self::new_owned(label.into(), edit)
    }

    fn new_owned(label: String, edit: &TextEdit) -> TextField {
        TextField {
            label,
            description: None,
            spec: rune::el::InputSpec::acquire_snapshot_certified(edit),
            placeholder: String::new(),
            hide_label: false,
            ghost: false,
            multiline: false,
            copyable: false,
            trailing: None,
            error: None,
            state: State::Rest,
            edits: EditActs::default(),
            copy_acts: Acts::default(),
        }
    }

    /// The trailing copy button's press.
    pub fn on_action<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.copy_acts.press_tx(f);
        self
    }

    pub fn disabled(mut self, d: bool) -> Self {
        if d {
            self.state = State::Disabled;
        }
        self
    }

    field_setters! {
        [flag] hide_label => hide_label;
        [flag] ghost => ghost;
        [flag] multiline => multiline;
        [flag] copyable => copyable;
        /// Trailing accessory element inside the field's box.
        [some] trailing(e: El) => trailing;
        /// Help text for the inner editor, separate from its label and [`Self::error`].
        /// Accessibility-only (not drawn); when [`Self::error`] is also set, both describe the
        /// editor, with the description before the error.
        ///
        /// ```
        /// # use rune::TextEdit;
        /// # use rune_kit_core::{Kit, TextField};
        /// # struct App { name: TextEdit }
        /// # let s = App { name: TextEdit::default() };
        /// # let k = Kit::neutral(true);
        /// # let _ =
        /// TextField::new("Name", &s.name).description("Letters and digits only").build(&k)
        /// # ;
        /// ```
        [some_into] description(description: impl Into<String>) => description;
        [some_into] error(e: impl Into<String>) => error;
    }

    edit_core_forwarders! {
        /// Called when the user submits the focused field with Return (`El::on_submit`). Skipped when disabled.
        /// ```
        /// # use rune::{TextEdit, Tx};
        /// # use rune_kit_core::{Kit, TextField};
        /// # struct App { name: TextEdit }
        /// # impl App { fn save(&mut self, _: &mut Tx) {} }
        /// # let s = App { name: TextEdit::default() };
        /// # let k = Kit::neutral(true);
        /// # let _ =
        /// TextField::new("Name", &s.name).on_edit(|s: &mut App| &mut s.name).on_submit(|s: &mut App, tx: &mut Tx| s.save(tx)).build(&k)
        /// # ;
        /// ```
    }
    field_hook_forwarders!("TextField::new(\"Name\", &s.edit)");
    rich_forwarders!();

    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let disabled = self.state == State::Disabled;
        let body = k.text(TextStyle::new(14.0, 400.0).lh(21.0));
        let raw =
            editor_input_spec(k, self.spec, body, c.text_strong, self.placeholder.clone(), c.text_weak).grow(1.0).shrink();
        // Description and error describe the editor; the label above names it.
        let field = headless::TextField::wrap(raw)
            .multiline(self.multiline)
            .label(self.label.clone())
            .placeholder_text(self.placeholder)
            .description_opt(self.description)
            .error_opt(self.error.clone())
            .disabled(disabled)
            .with_edits(self.edits)
            .build();
        let mut wrapper = row()
            .key("wrapper")
            .w_full()
            .min_h(k.touch_floor(k.text_size(32.0)))
            .px(12.0)
            .py(if self.multiline { 6.0 } else { 0.0 })
            .center_y()
            .child(field);
        if !self.ghost {
            let (fill, border) =
                if self.error.is_some() { (c.danger.bg, c.danger.border) } else { (Color::TRANSPARENT, c.border_weak) };
            wrapper = wrapper.radius(k.radius.md).fill(fill).border(1.0, border);
        }
        if let Some(t) = self.trailing {
            wrapper = wrapper.child(trailing_slot(t));
        }
        if self.copyable {
            let b = action_button(
                k,
                ActionButton {
                    key: "copy",
                    label: rune::labels::label(rune::Label::Copy),
                    help: None,
                    glyph: k.glyph.copy,
                    side: 24.0,
                    radius: k.radius.md,
                    icon_color: c.std_icon,
                },
                disabled,
                self.copy_acts,
            );
            wrapper = wrapper.pr(4.0).child(b);
        }
        let mut root = headless::TextField::textbox_container(col()).gap(8.0).w_full();
        if !self.hide_label {
            root = root.child(
                text(self.label.clone()).key("label").font(k.ty.text_xsmall_medium).color(c.text_weak).a11y_hidden(),
            );
        }
        root = root.child(wrapper);
        if let Some(e) = &self.error {
            // Announced as it appears, and read again as the field's description.
            root = root.child(headless::TextField::error_live_region(
                text(e.clone()).key("error").font(k.ty.text_xsmall_medium).color(c.danger.fg).wrap().w_full(),
            ));
        }
        k.disabled_dim(root, disabled)
    }
}
