//! Headless text-field primitives ([`TextField`], [`FieldGroup`], [`EditActs`]) providing WAI-ARIA
//! label, placeholder fallback, description/error joining, `invalid`, `read_only`, `required`,
//! `disabled`, `secure`, `auto_complete`, `active_descendant`, and disabled-safe handler wiring
//! over [`rune::text_input`] with zero visual chrome.

use rune::{
    AutoComplete, BoolHandler, Color, EditLens, El, FieldMenuBuildHandler, FieldMenuPickHandler,
    InputCopyHandler, InputPasteHandler, InputPressHandler, KeyHandler, LiveRegion,
    PhysicalInputHandler, PillPressHandler, PointerHandler, TextEdit, TextStyle, Tx, TxHandler,
    text_input,
};

type ElOp = Box<dyn FnOnce(El) -> El>;

macro_rules! edit_act_methods {
    () => {};
    ($(#[$m:meta])* [unit] $f:ident => $el_fn:ident; $($rest:tt)*) => {
        $(#[$m])*
        pub fn $f(&mut self) { self.handlers.push(Box::new(El::$el_fn)); }
        edit_act_methods!($($rest)*);
    };
    ([fn $S:ident] $f:ident => $el_fn:ident ($($p:ident: $T:ty),+); $($rest:tt)*) => {
        #[doc = concat!("Queues [`El::", stringify!($el_fn), "`].")]
        pub fn $f<$S: 'static>(&mut self, $($p: $T),+) {
            self.handlers.push(Box::new(move |e: El| e.$el_fn($($p),+)));
        }
        edit_act_methods!($($rest)*);
    };
    ([erased] $f:ident => $el_fn:ident ($($p:ident: $T:ty),+); $($rest:tt)*) => {
        #[doc = concat!("Queues [`El::", stringify!($el_fn), "`].")]
        pub fn $f(&mut self, $($p: $T),+) {
            self.handlers.push(Box::new(move |e: El| e.$el_fn($($p),+)));
        }
        edit_act_methods!($($rest)*);
    };
    ([pair $S:ident] $f:ident => $el_fn:ident ($($p:ident: $T:ty),+) / $hf:ident => $el_hfn:ident ($($hp:ident: $HT:ty),+); $($rest:tt)*) => {
        #[doc = concat!("Queues [`El::", stringify!($el_fn), "`].")]
        pub fn $f<$S: 'static>(&mut self, $($p: $T),+) {
            self.handlers.push(Box::new(move |e: El| e.$el_fn($($p),+)));
        }
        #[doc = concat!("Queues [`El::", stringify!($el_hfn), "`].")]
        pub fn $hf(&mut self, $($hp: $HT),+) {
            self.handlers.push(Box::new(move |e: El| e.$el_hfn($($hp),+)));
        }
        edit_act_methods!($($rest)*);
    };
}

macro_rules! text_field_setters {
    () => {};
    ($(#[$m:meta])* [set] $f:ident($p:ident: $T:ty) => $field:ident; $($rest:tt)*) => {
        $(#[$m])*
        pub fn $f(mut self, $p: $T) -> Self { self.$field = $p; self }
        text_field_setters!($($rest)*);
    };
    ($(#[$m:meta])* [some] $f:ident($p:ident: $T:ty) => $field:ident; $($rest:tt)*) => {
        $(#[$m])*
        pub fn $f(mut self, $p: $T) -> Self { self.$field = Some($p); self }
        text_field_setters!($($rest)*);
    };
    ($(#[$m:meta])* [some_into] $f:ident($p:ident: impl Into<String>) => $field:ident; $($rest:tt)*) => {
        $(#[$m])*
        pub fn $f(mut self, $p: impl Into<String>) -> Self { self.$field = Some($p.into()); self }
        text_field_setters!($($rest)*);
    };
    ($(#[$m:meta])* [opt_into] $f:ident($p:ident: Option<impl Into<String>>) => $field:ident; $($rest:tt)*) => {
        $(#[$m])*
        pub fn $f(mut self, $p: Option<impl Into<String>>) -> Self { self.$field = $p.map(Into::into); self }
        text_field_setters!($($rest)*);
    };
    ($(#[$m:meta])* [edit $S:ident] $f:ident($p:ident: $T:ty) => $act:ident; $($rest:tt)*) => {
        $(#[$m])*
        pub fn $f<$S: 'static>(mut self, $p: $T) -> Self { self.edits.$act($p); self }
        text_field_setters!($($rest)*);
    };
    ($(#[$m:meta])* [handler] $f:ident($p:ident: $T:ty) => $act:ident; $($rest:tt)*) => {
        $(#[$m])*
        pub fn $f(mut self, $p: $T) -> Self { self.edits.$act($p); self }
        text_field_setters!($($rest)*);
    };
}

/// Edit handlers and visual modifiers collected for an inner [`rune::text_input`] element.
///
/// Visual/config modifiers always apply so disabled fields keep spans, placeholders, direction,
/// conceal ranges, and max-length rules; interactive handlers are dropped when `disabled` is true.
#[derive(Default)]
pub struct EditActs {
    handlers: Vec<ElOp>,
    visual: Vec<ElOp>,
}

impl EditActs {
    /// Creates an empty collection.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` when neither interactive handlers nor visual modifiers are queued.
    pub fn is_empty(&self) -> bool {
        self.handlers.is_empty() && self.visual.is_empty()
    }

    /// Queues an arbitrary interactive modifier that is skipped when disabled.
    pub fn handler(&mut self, f: impl FnOnce(El) -> El + 'static) {
        self.handlers.push(Box::new(f));
    }

    /// Queues an arbitrary visual/configuration modifier that runs even when disabled.
    pub fn visual(&mut self, f: impl FnOnce(El) -> El + 'static) {
        self.visual.push(Box::new(f));
    }

    /// Queues [`El::multi_caret_click`] as a visual/configuration modifier.
    pub fn multi_caret_click(&mut self, mode: impl Into<rune::MultiCaretClick>) {
        let mode = mode.into();
        self.visual(move |e| e.multi_caret_click(mode));
    }

    edit_act_methods! {
        [fn S] edit => on_edit (f: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static);
        [fn S] edit_opt => on_edit_opt (f: impl for<'a> Fn(&'a mut S) -> Option<&'a mut TextEdit> + 'static);
        [erased] edit_lens => on_edit_handler (lens: EditLens);
        [pair S] submit => on_submit (f: impl Fn(&mut S, &mut Tx) + 'static)
            / submit_handler => on_submit_handler (handler: TxHandler);
        [pair S] key => on_input_key (f: impl Fn(&mut S, &rune::KeyEvent, &mut Tx) -> bool + 'static)
            / key_handler => on_input_key_handler (handler: KeyHandler);
        [pair S] physical_input => on_physical_input (f: impl Fn(&mut S, &rune::PhysicalInput, &mut Tx) -> bool + 'static)
            / physical_input_handler => on_physical_input_handler (handler: PhysicalInputHandler);
        [pair S] change => on_input_change (f: impl Fn(&mut S, &mut Tx) + 'static)
            / change_handler => on_input_change_handler (handler: TxHandler);
        [pair S] selection => on_input_selection (f: impl Fn(&mut S, &mut Tx) + 'static)
            / selection_handler => on_input_selection_handler (handler: TxHandler);
        [pair S] paste => on_input_paste (f: impl Fn(&mut S, &rune::ClipboardContent, &mut Tx) -> bool + 'static)
            / paste_handler => on_input_paste_handler (handler: InputPasteHandler);
        [pair S] copy => on_input_copy (f: impl Fn(&mut S, bool, &mut Tx) -> Option<rune::ClipboardContent> + 'static)
            / copy_handler => on_input_copy_handler (handler: InputCopyHandler);
        [pair S] input_press => on_input_press (f: impl Fn(&mut S, &rune::InputPress, &mut Tx) -> bool + 'static)
            / input_press_handler => on_input_press_handler (handler: InputPressHandler);
        [pair S] pill_press => on_pill_press (f: impl Fn(&mut S, &str, rune::PointerPress, &mut Tx) -> bool + 'static)
            / pill_press_handler => on_pill_press_handler (handler: PillPressHandler);
        [pair S] pill_secondary => on_pill_secondary (f: impl Fn(&mut S, &str, rune::PointerPress, &mut Tx) -> bool + 'static)
            / pill_secondary_handler => on_pill_secondary_handler (handler: PillPressHandler);
        [pair S] field_menu => field_menu (
            build: impl Fn(&mut S, &rune::FieldMenuContext, rune::PopupMenu) -> rune::PopupMenu + 'static,
            on_pick: impl Fn(&mut S, &str, &rune::FieldMenuContext, &mut Tx) + 'static
        ) / field_menu_handler => field_menu_handler (
            build: FieldMenuBuildHandler,
            on_pick: FieldMenuPickHandler
        );
        /// Queues [`El::without_field_menu`].
        [unit] without_field_menu => without_field_menu;
        [pair S] blur => on_focus_lost (f: impl Fn(&mut S, &mut Tx) + 'static)
            / blur_handler => on_focus_lost_handler (handler: TxHandler);
        [pair S] focus_change => on_focus_change (f: impl Fn(&mut S, bool, &mut Tx) + 'static)
            / focus_change_handler => on_focus_change_handler (handler: BoolHandler);
        [pair S] secondary_press => on_secondary_press (f: impl Fn(&mut S, rune::PointerPress, &mut Tx) + 'static)
            / secondary_press_handler => on_secondary_press_local_handler (handler: PointerHandler);
        /// Queues [`El::animate_edit_layout`] (skipped when disabled).
        [unit] animate_edit_layout => animate_edit_layout;
    }

    /// Queues [`El::on_physical_input`] (alias for [`Self::physical_input`]; skipped when
    /// disabled).
    ///
    /// Match `PhysicalInput::Key { pressed: true, .. }` for key presses and check
    /// `tx.key_fallback().is_none()` before returning `true` so pending window and menu fallback
    /// actions still fall through.
    pub fn on_physical_input<S: 'static>(
        &mut self,
        f: impl Fn(&mut S, &rune::PhysicalInput, &mut Tx) -> bool + 'static,
    ) {
        self.physical_input(f);
    }

    /// Queues [`El::on_physical_input_handler`] (alias for [`Self::physical_input_handler`];
    /// skipped when disabled).
    pub fn on_physical_input_handler(&mut self, handler: PhysicalInputHandler) {
        self.physical_input_handler(handler);
    }

    /// Applies queued visual modifiers unconditionally, and interactive handlers only when
    /// `!disabled`.
    pub fn apply(self, mut e: El, disabled: bool) -> El {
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

/// Joins optional `description` and `error` strings into one accessible description, inserting
/// `". "` unless `description` already ends with sentence punctuation (`.`, `!`, `?`).
pub fn join_description(description: Option<&str>, error: Option<&str>) -> Option<String> {
    match (
        description.filter(|s| !s.is_empty()),
        error.filter(|s| !s.is_empty()),
    ) {
        (Some(d), Some(e)) if d.ends_with(['.', '!', '?']) => Some([d, " ", e].concat()),
        (Some(d), Some(e)) => Some([d, ". ", e].concat()),
        (Some(d), None) => Some(d.to_owned()),
        (None, Some(e)) => Some(e.to_owned()),
        (None, None) => None,
    }
}

/// Attaches what assistive technology reads for a field's editor: its name (`label`, falling back
/// to `placeholder` when empty/absent), its description (defaulting to `""`), and `disabled`.
pub fn name_field(
    e: El,
    label: Option<&str>,
    placeholder: &str,
    description: Option<&str>,
    disabled: bool,
) -> El {
    let e = match label
        .filter(|l| !l.is_empty())
        .or(Some(placeholder).filter(|p| !p.is_empty()))
    {
        Some(name) => e.label(name),
        None => e,
    };
    e.description(description.unwrap_or_default())
        .disabled(disabled)
}

/// Headless labelled form-field group (`role="group"`): attaches an accessible label and joins
/// surrounding help lines (prefix/suffix/error) with `". "` as the group's `description`.
pub struct FieldGroup {
    content: El,
    label: Option<String>,
    descriptions: Vec<String>,
}

impl FieldGroup {
    /// Wraps `content` as an accessible form-field group.
    pub fn new(content: El) -> Self {
        Self {
            content,
            label: None,
            descriptions: Vec::new(),
        }
    }

    /// Accessible name (`aria-label`) for the field group.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Sets or clears the group's accessible name.
    pub fn label_opt(mut self, label: Option<String>) -> Self {
        self.label = label;
        self
    }

    /// Appends a help or hint line to the group's accessible description.
    pub fn description(mut self, text: impl Into<String>) -> Self {
        self.descriptions.push(text.into());
        self
    }

    /// Appends an optional help line to the group's accessible description.
    pub fn description_opt(mut self, text: Option<&str>) -> Self {
        if let Some(t) = text {
            self.descriptions.push(t.to_owned());
        }
        self
    }

    /// Appends a validation `error` to a built control's accessible description via
    /// [`El::append_control_description`], routing through `role("textbox")` / `role("searchbox")`
    /// wrappers to their single inner editor and through plain unlabelled anchor wrappers to their
    /// single control child.
    pub fn attach_error(control: El, error: &str) -> El {
        control.append_control_description(error)
    }

    /// Returns `content` decorated with `role="group"`, its joined description, and optional label.
    pub fn build(self) -> El {
        let mut root = self
            .content
            .role("group")
            .description(self.descriptions.join(". "));
        if let Some(label) = self.label {
            root = root.label(label);
        }
        root
    }
}

/// Headless text field over [`rune::text_input`] unifying single-line (`TextInput`), multi-line
/// (`TextArea`), and labelled/error-bearing (`TextField`) WAI-ARIA and disabled-safe wiring.
///
/// Use [`Self::input`] for single-line fields, [`Self::area`] for multi-line fields, or
/// [`Self::wrap`] to decorate an already-styled `rune::text_input` element without imposing any
/// colors, typography, or box chrome.
pub struct TextField {
    input: El,
    key: Option<String>,
    single_line: bool,
    return_inserts_newline: Option<bool>,
    indent_with_tab: Option<bool>,
    label: Option<String>,
    placeholder: String,
    description: Option<String>,
    error: Option<String>,
    invalid: Option<bool>,
    read_only: Option<bool>,
    required: Option<bool>,
    disabled: bool,
    secure: bool,
    auto_complete: Option<AutoComplete>,
    active_descendant: Option<String>,
    edits: EditActs,
}

impl TextField {
    /// Creates a headless text field around a caller-created [`rune::text_input`] [`El`].
    pub fn wrap(input: El) -> Self {
        Self {
            input,
            key: None,
            single_line: false,
            return_inserts_newline: None,
            indent_with_tab: None,
            label: None,
            placeholder: String::new(),
            description: None,
            error: None,
            invalid: None,
            read_only: None,
            required: None,
            disabled: false,
            secure: false,
            auto_complete: None,
            active_descendant: None,
            edits: EditActs::default(),
        }
    }

    /// Creates a new headless single-line field (`key("input")`, `.single_line()`) over `edit`.
    pub fn input(edit: &TextEdit, style: TextStyle) -> Self {
        Self::wrap(text_input(edit, style).key("input")).single_line()
    }

    /// Creates a new headless multi-line field (`key("input")`) over `edit`.
    ///
    /// Multi-line layout does not imply newline insertion on `Return`; editors should call
    /// [`.return_inserts_newline(true)`](Self::return_inserts_newline).
    pub fn area(edit: &TextEdit, style: TextStyle) -> Self {
        Self::wrap(text_input(edit, style).key("input"))
    }

    /// Restricts the editor to a single line ([`El::single_line`]).
    pub fn single_line(mut self) -> Self {
        self.single_line = true;
        self
    }

    /// Selects multi-line (`true`) or single-line (`false`) input mode.
    pub fn multiline(mut self, multiline: bool) -> Self {
        self.single_line = !multiline;
        self
    }

    /// Records the placeholder text used as the fallback accessible name without painting a
    /// visual placeholder (for callers that already called [`El::placeholder`] on the wrapped
    /// `text_input`).
    pub fn placeholder_text(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// Sets both the visual placeholder (with caller-supplied `color`) and the fallback accessible
    /// name.
    pub fn placeholder(mut self, placeholder: impl Into<String>, color: Color) -> Self {
        let p = placeholder.into();
        self.input = self.input.placeholder(p.clone(), color);
        self.placeholder = p;
        self
    }

    /// Configures modifier+click additive multi-caret placement and dragging
    /// ([`El::multi_caret_click`]). Defaults to [`rune::MultiCaretClick::Off`].
    pub fn multi_caret_click(mut self, mode: impl Into<rune::MultiCaretClick>) -> Self {
        self.edits.multi_caret_click(mode);
        self
    }

    /// Whether dragging inside a non-empty selection starts a built-in text drag
    /// ([`El::drag_selection`]). On by default (`true`).
    pub fn drag_selection(mut self, on: bool) -> Self {
        self.edits.visual(move |e| e.drag_selection(on));
        self
    }

    /// Whether dropping plain text inserts it into this field
    /// ([`El::accepts_text_drop`]). On by default (`true`).
    pub fn accepts_text_drop(mut self, on: bool) -> Self {
        self.edits.visual(move |e| e.accepts_text_drop(on));
        self
    }

    text_field_setters! {
        /// Overrides the inner editor's element key.
        [some_into] key(key: impl Into<String>) => key;
        /// Inserts a newline on plain `Return` and submits on primary+`Return` (`⌘Return` on
        /// macOS/iOS, `Ctrl+Return` elsewhere) for multi-line fields
        /// ([`El::return_inserts_newline`]). Off by default (`false`).
        [some] return_inserts_newline(on: bool) => return_inserts_newline;
        /// Whether unmodified `Tab` / `Shift+Tab` indent or outdent rich list items and code blocks
        /// instead of moving focus ([`El::indent_with_tab`]). On by default (`true`); set to
        /// `false` so `Tab` and `Shift+Tab` always move focus.
        [some] indent_with_tab(on: bool) => indent_with_tab;
        /// Accessible name (`aria-label`). When empty or absent, the placeholder text names the field.
        [some_into] label(label: impl Into<String>) => label;
        /// Sets or clears the optional accessible name.
        [opt_into] label_opt(label: Option<impl Into<String>>) => label;
        /// Accessible help description (`aria-description`). Combined with [`Self::error`] via
        /// [`join_description`] when both are non-empty.
        [some_into] description(description: impl Into<String>) => description;
        /// Sets or clears the optional accessible description.
        [opt_into] description_opt(description: Option<impl Into<String>>) => description;
        /// Validation error message appended to the editor's accessible description via
        /// [`join_description`]. Does not implicitly toggle `aria-invalid`; call [`Self::invalid`]
        /// explicitly when `aria-invalid` should also be exposed.
        [some_into] error(error: impl Into<String>) => error;
        /// Sets or clears the optional validation error description.
        [opt_into] error_opt(error: Option<impl Into<String>>) => error;
        /// Marks the editor's validation state (`aria-invalid`).
        [some] invalid(invalid: bool) => invalid;
        /// Marks the editor read-only (`aria-readonly`): keeps focus, navigation, selection, and Copy
        /// while refusing edits.
        [some] read_only(read_only: bool) => read_only;
        /// Marks the editor as required before submitting (`aria-required`, [`El::required`]).
        [some] required(required: bool) => required;
        /// Sets or clears the optional `aria-required` state.
        [set] required_opt(required: Option<bool>) => required;
        /// Disables the editor and drops all interactive handlers registered via [`EditActs`].
        [set] disabled(disabled: bool) => disabled;
        /// Enables password / masked-input protection ([`El::secure`]).
        [set] secure(secure: bool) => secure;
        /// Sets `aria-autocomplete` hint ([`El::auto_complete`]).
        [some] auto_complete(mode: AutoComplete) => auto_complete;
        /// Sets or clears the optional `aria-autocomplete` hint.
        [set] auto_complete_opt(mode: Option<AutoComplete>) => auto_complete;
        /// Sets `aria-activedescendant` to the currently highlighted suggestion key.
        [opt_into] active_descendant(key: Option<impl Into<String>>) => active_descendant;
        /// Replaces the queued [`EditActs`] handlers and visual modifiers.
        [set] with_edits(edits: EditActs) => edits;

        /// Connects the mutable [`TextEdit`] lens (skipped when disabled).
        [edit S] on_edit(f: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static) => edit;
        /// Connects a fallible [`TextEdit`] lens ([`El::on_edit_opt`], skipped when disabled).
        /// Returning `None` drops events and focus sync when the [`TextEdit`] is gone.
        [edit S] on_edit_opt(f: impl for<'a> Fn(&'a mut S) -> Option<&'a mut TextEdit> + 'static) => edit_opt;
        /// Called when the user edits text (skipped when disabled).
        [edit S] on_change(f: impl Fn(&mut S, &mut Tx) + 'static) => change;
        /// Called on submit (skipped when disabled).
        [edit S] on_submit(f: impl Fn(&mut S, &mut Tx) + 'static) => submit;
        /// Intercepts key events on the inner editor (skipped when disabled).
        [edit S] on_key(f: impl Fn(&mut S, &rune::KeyEvent, &mut Tx) -> bool + 'static) => key;
        /// Receives raw physical keyboard events on the focused inner editor before logical
        /// editing, app shortcuts, and focus navigation ([`El::on_physical_input`], skipped when
        /// disabled).
        ///
        /// Match `PhysicalInput::Key { pressed: true, .. }` for key presses and check
        /// `tx.key_fallback().is_none()` before returning `true` so pending platform window and
        /// menu fallback actions still fall through.
        [edit S] on_physical_input(f: impl Fn(&mut S, &rune::PhysicalInput, &mut Tx) -> bool + 'static) => physical_input;
        /// Called when the editor loses focus, including window deactivation (skipped when disabled).
        [edit S] on_blur(f: impl Fn(&mut S, &mut Tx) + 'static) => blur;
        /// Called on in-window focus gain/loss (skipped when disabled).
        [edit S] on_focus_change(f: impl Fn(&mut S, bool, &mut Tx) + 'static) => focus_change;
        /// Called after caret/selection changes (skipped when disabled).
        [edit S] on_selection(f: impl Fn(&mut S, &mut Tx) + 'static) => selection;

        /// Installs a pre-erased [`EditLens`] (skipped when disabled).
        [handler] on_edit_lens(lens: EditLens) => edit_lens;
        /// Installs a pre-erased change [`TxHandler`] (skipped when disabled).
        [handler] on_change_handler(handler: TxHandler) => change_handler;
        /// Installs a pre-erased submit [`TxHandler`] (skipped when disabled).
        [handler] on_submit_handler(handler: TxHandler) => submit_handler;
        /// Installs a pre-erased input [`KeyHandler`] (skipped when disabled).
        [handler] on_key_handler(handler: KeyHandler) => key_handler;
        /// Installs a pre-erased [`PhysicalInputHandler`] on the inner editor
        /// ([`El::on_physical_input_handler`], skipped when disabled).
        ///
        /// Match `PhysicalInput::Key { pressed: true, .. }` for key presses and check
        /// `tx.key_fallback().is_none()` before returning `true` so pending platform window and
        /// menu fallback actions still fall through.
        [handler] on_physical_input_handler(handler: PhysicalInputHandler) => physical_input_handler;
        /// Installs a pre-erased focus-lost [`TxHandler`] (skipped when disabled).
        [handler] on_blur_handler(handler: TxHandler) => blur_handler;
        /// Installs a pre-erased focus-change [`BoolHandler`] (skipped when disabled).
        [handler] on_focus_change_handler(handler: BoolHandler) => focus_change_handler;
        /// Installs a pre-erased selection-change [`TxHandler`] (skipped when disabled).
        [handler] on_selection_handler(handler: TxHandler) => selection_handler;
        /// Installs a pre-erased paste [`InputPasteHandler`] (skipped when disabled).
        [handler] on_paste_handler(handler: InputPasteHandler) => paste_handler;
        /// Installs a pre-erased copy/cut [`InputCopyHandler`] (skipped when disabled).
        [handler] on_copy_handler(handler: InputCopyHandler) => copy_handler;
    }

    /// Marks an outer visual field box with `role="textbox"` so pointer presses route to the inner
    /// editor.
    pub fn textbox_container(container: El) -> El {
        container.role("textbox")
    }

    /// Marks a validation error message element as an assertive live region so screen readers
    /// announce it as it appears.
    pub fn error_live_region(error_el: El) -> El {
        error_el.live_region(LiveRegion::Assertive)
    }

    /// Returns the inner editor [`El`] decorated with WAI-ARIA attributes and disabled-safe
    /// handlers.
    pub fn build(self) -> El {
        let mut field = self.input;
        if let Some(key) = self.key {
            field = field.key(key);
        }
        if self.single_line {
            field = field.single_line();
        }
        if let Some(on) = self.return_inserts_newline {
            field = field.return_inserts_newline(on);
        }
        if let Some(on) = self.indent_with_tab {
            field = field.indent_with_tab(on);
        }
        let desc = join_description(self.description.as_deref(), self.error.as_deref());
        field = name_field(
            field,
            self.label.as_deref(),
            &self.placeholder,
            desc.as_deref(),
            self.disabled,
        );
        if let Some(invalid) = self.invalid {
            field = field.invalid(invalid);
        }
        if let Some(read_only) = self.read_only {
            field = field.read_only(read_only);
        }
        if let Some(required) = self.required {
            field = field.required(required);
        }
        if self.secure {
            field = field.secure();
        }
        if let Some(mode) = self.auto_complete {
            field = field.auto_complete(mode);
        }
        if let Some(key) = self.active_descendant {
            field = field.active_descendant(key);
        }
        self.edits.apply(field, self.disabled)
    }
}

#[cfg(test)]
#[path = "text_field_tests.rs"]
mod tests;
