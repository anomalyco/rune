//! Headless text-field primitives ([`TextField`], [`FieldGroup`], [`EditActs`]) providing WAI-ARIA
//! label, placeholder fallback, description/error joining, `invalid`, `read_only`, `disabled`,
//! `secure`, `auto_complete`, `active_descendant`, and disabled-safe handler wiring over
//! [`rune::text_input`] with zero visual chrome.

use rune::{
    AutoComplete, BoolHandler, Color, EditLens, El, FieldMenuBuildHandler, FieldMenuPickHandler,
    InputCopyHandler, InputPasteHandler, InputPressHandler, KeyHandler, LiveRegion,
    PillPressHandler, PointerHandler, TextEdit, TextStyle, Tx, TxHandler, text_input,
};

type ElOp = Box<dyn FnOnce(El) -> El>;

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

    /// Queues [`El::on_edit`].
    pub fn edit<S: 'static>(&mut self, f: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static) {
        self.handlers.push(Box::new(move |e: El| e.on_edit(f)));
    }

    /// Queues [`El::on_edit_opt`].
    pub fn edit_opt<S: 'static>(
        &mut self,
        f: impl for<'a> Fn(&'a mut S) -> Option<&'a mut TextEdit> + 'static,
    ) {
        self.handlers.push(Box::new(move |e: El| e.on_edit_opt(f)));
    }

    /// Queues [`El::on_edit_handler`].
    pub fn edit_lens(&mut self, lens: EditLens) {
        self.handlers.push(Box::new(move |e: El| e.on_edit_handler(lens)));
    }

    /// Queues [`El::on_submit`].
    pub fn submit<S: 'static>(&mut self, f: impl Fn(&mut S, &mut Tx) + 'static) {
        self.handlers.push(Box::new(move |e: El| e.on_submit(f)));
    }

    /// Queues [`El::on_submit_handler`].
    pub fn submit_handler(&mut self, handler: TxHandler) {
        self.handlers.push(Box::new(move |e: El| e.on_submit_handler(handler)));
    }

    /// Queues [`El::on_input_key`].
    pub fn key<S: 'static>(&mut self, f: impl Fn(&mut S, &rune::KeyEvent, &mut Tx) -> bool + 'static) {
        self.handlers.push(Box::new(move |e: El| e.on_input_key(f)));
    }

    /// Queues [`El::on_input_key_handler`].
    pub fn key_handler(&mut self, handler: KeyHandler) {
        self.handlers.push(Box::new(move |e: El| e.on_input_key_handler(handler)));
    }

    /// Queues [`El::on_input_change`].
    pub fn change<S: 'static>(&mut self, f: impl Fn(&mut S, &mut Tx) + 'static) {
        self.handlers.push(Box::new(move |e: El| e.on_input_change(f)));
    }

    /// Queues [`El::on_input_change_handler`].
    pub fn change_handler(&mut self, handler: TxHandler) {
        self.handlers.push(Box::new(move |e: El| e.on_input_change_handler(handler)));
    }

    /// Queues [`El::on_input_selection`].
    pub fn selection<S: 'static>(&mut self, f: impl Fn(&mut S, &mut Tx) + 'static) {
        self.handlers.push(Box::new(move |e: El| e.on_input_selection(f)));
    }

    /// Queues [`El::on_input_selection_handler`].
    pub fn selection_handler(&mut self, handler: TxHandler) {
        self.handlers.push(Box::new(move |e: El| e.on_input_selection_handler(handler)));
    }

    /// Queues [`El::on_input_paste`].
    pub fn paste<S: 'static>(
        &mut self,
        f: impl Fn(&mut S, &rune::ClipboardContent, &mut Tx) -> bool + 'static,
    ) {
        self.handlers.push(Box::new(move |e: El| e.on_input_paste(f)));
    }

    /// Queues [`El::on_input_paste_handler`].
    pub fn paste_handler(&mut self, handler: InputPasteHandler) {
        self.handlers.push(Box::new(move |e: El| e.on_input_paste_handler(handler)));
    }

    /// Queues [`El::on_input_copy`].
    pub fn copy<S: 'static>(
        &mut self,
        f: impl Fn(&mut S, bool, &mut Tx) -> Option<rune::ClipboardContent> + 'static,
    ) {
        self.handlers.push(Box::new(move |e: El| e.on_input_copy(f)));
    }

    /// Queues [`El::on_input_copy_handler`].
    pub fn copy_handler(&mut self, handler: InputCopyHandler) {
        self.handlers.push(Box::new(move |e: El| e.on_input_copy_handler(handler)));
    }

    /// Queues [`El::on_input_press`].
    pub fn input_press<S: 'static>(
        &mut self,
        f: impl Fn(&mut S, &rune::InputPress, &mut Tx) -> bool + 'static,
    ) {
        self.handlers.push(Box::new(move |e: El| e.on_input_press(f)));
    }

    /// Queues [`El::on_input_press_handler`].
    pub fn input_press_handler(&mut self, handler: InputPressHandler) {
        self.handlers.push(Box::new(move |e: El| e.on_input_press_handler(handler)));
    }

    /// Queues [`El::on_pill_press`].
    pub fn pill_press<S: 'static>(
        &mut self,
        f: impl Fn(&mut S, &str, rune::PointerPress, &mut Tx) -> bool + 'static,
    ) {
        self.handlers.push(Box::new(move |e: El| e.on_pill_press(f)));
    }

    /// Queues [`El::on_pill_press_handler`].
    pub fn pill_press_handler(&mut self, handler: PillPressHandler) {
        self.handlers.push(Box::new(move |e: El| e.on_pill_press_handler(handler)));
    }

    /// Queues [`El::on_pill_secondary`].
    pub fn pill_secondary<S: 'static>(
        &mut self,
        f: impl Fn(&mut S, &str, rune::PointerPress, &mut Tx) -> bool + 'static,
    ) {
        self.handlers.push(Box::new(move |e: El| e.on_pill_secondary(f)));
    }

    /// Queues [`El::on_pill_secondary_handler`].
    pub fn pill_secondary_handler(&mut self, handler: PillPressHandler) {
        self.handlers.push(Box::new(move |e: El| e.on_pill_secondary_handler(handler)));
    }

    /// Queues [`El::field_menu`].
    pub fn field_menu<S: 'static>(
        &mut self,
        build: impl Fn(&mut S, &rune::FieldMenuContext, rune::PopupMenu) -> rune::PopupMenu + 'static,
        on_pick: impl Fn(&mut S, &str, &rune::FieldMenuContext, &mut Tx) + 'static,
    ) {
        self.handlers.push(Box::new(move |e: El| e.field_menu(build, on_pick)));
    }

    /// Queues [`El::field_menu_handler`].
    pub fn field_menu_handler(
        &mut self,
        build: FieldMenuBuildHandler,
        on_pick: FieldMenuPickHandler,
    ) {
        self.handlers.push(Box::new(move |e: El| e.field_menu_handler(build, on_pick)));
    }

    /// Queues [`El::without_field_menu`].
    pub fn without_field_menu(&mut self) {
        self.handlers.push(Box::new(El::without_field_menu));
    }

    /// Queues [`El::on_focus_lost`].
    pub fn blur<S: 'static>(&mut self, f: impl Fn(&mut S, &mut Tx) + 'static) {
        self.handlers.push(Box::new(move |e: El| e.on_focus_lost(f)));
    }

    /// Queues [`El::on_focus_lost_handler`].
    pub fn blur_handler(&mut self, handler: TxHandler) {
        self.handlers.push(Box::new(move |e: El| e.on_focus_lost_handler(handler)));
    }

    /// Queues [`El::on_focus_change`].
    pub fn focus_change<S: 'static>(&mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) {
        self.handlers.push(Box::new(move |e: El| e.on_focus_change(f)));
    }

    /// Queues [`El::on_focus_change_handler`].
    pub fn focus_change_handler(&mut self, handler: BoolHandler) {
        self.handlers.push(Box::new(move |e: El| e.on_focus_change_handler(handler)));
    }

    /// Queues [`El::on_secondary_press`].
    pub fn secondary_press<S: 'static>(
        &mut self,
        f: impl Fn(&mut S, rune::PointerPress, &mut Tx) + 'static,
    ) {
        self.handlers.push(Box::new(move |e: El| e.on_secondary_press(f)));
    }

    /// Queues [`El::on_secondary_press_local_handler`].
    pub fn secondary_press_handler(&mut self, handler: PointerHandler) {
        self.handlers.push(Box::new(move |e: El| e.on_secondary_press_local_handler(handler)));
    }

    /// Queues [`El::animate_edit_layout`] (skipped when disabled).
    pub fn animate_edit_layout(&mut self) {
        self.handlers.push(Box::new(El::animate_edit_layout));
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
    match (description.filter(|s| !s.is_empty()), error.filter(|s| !s.is_empty())) {
        (Some(d), Some(e)) if d.ends_with(['.', '!', '?']) => Some(format!("{d} {e}")),
        (Some(d), Some(e)) => Some(format!("{d}. {e}")),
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
    let e = match label.filter(|l| !l.is_empty()).or(Some(placeholder).filter(|p| !p.is_empty())) {
        Some(name) => e.label(name),
        None => e,
    };
    e.description(description.unwrap_or_default()).disabled(disabled)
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
        Self { content, label: None, descriptions: Vec::new() }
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
        let mut root = self.content.role("group").description(self.descriptions.join(". "));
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
    label: Option<String>,
    placeholder: String,
    description: Option<String>,
    error: Option<String>,
    invalid: Option<bool>,
    read_only: Option<bool>,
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
            label: None,
            placeholder: String::new(),
            description: None,
            error: None,
            invalid: None,
            read_only: None,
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
    pub fn area(edit: &TextEdit, style: TextStyle) -> Self {
        Self::wrap(text_input(edit, style).key("input"))
    }

    /// Overrides the inner editor's element key.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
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

    /// Inserts a newline on plain `Return` and submits on primary+`Return` (`⌘Return` on
    /// macOS/iOS, `Ctrl+Return` elsewhere) for multi-line fields
    /// ([`El::return_inserts_newline`]). Off by default (`false`).
    pub fn return_inserts_newline(mut self, on: bool) -> Self {
        self.return_inserts_newline = Some(on);
        self
    }

    /// Accessible name (`aria-label`). When empty or absent, the placeholder text names the field.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Sets or clears the optional accessible name.
    pub fn label_opt(mut self, label: Option<impl Into<String>>) -> Self {
        self.label = label.map(Into::into);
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

    /// Accessible help description (`aria-description`). Combined with [`Self::error`] via
    /// [`join_description`] when both are non-empty.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Sets or clears the optional accessible description.
    pub fn description_opt(mut self, description: Option<impl Into<String>>) -> Self {
        self.description = description.map(Into::into);
        self
    }

    /// Validation error message appended to the editor's accessible description via
    /// [`join_description`]. Does not implicitly toggle `aria-invalid`; call [`Self::invalid`]
    /// explicitly when `aria-invalid` should also be exposed.
    pub fn error(mut self, error: impl Into<String>) -> Self {
        self.error = Some(error.into());
        self
    }

    /// Sets or clears the optional validation error description.
    pub fn error_opt(mut self, error: Option<impl Into<String>>) -> Self {
        self.error = error.map(Into::into);
        self
    }

    /// Marks the editor's validation state (`aria-invalid`).
    pub fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = Some(invalid);
        self
    }

    /// Marks the editor read-only (`aria-readonly`): keeps focus, navigation, selection, and Copy
    /// while refusing edits.
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = Some(read_only);
        self
    }

    /// Disables the editor and drops all interactive handlers registered via [`EditActs`].
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Enables password / masked-input protection ([`El::secure`]).
    pub fn secure(mut self, secure: bool) -> Self {
        self.secure = secure;
        self
    }

    /// Sets `aria-autocomplete` hint ([`El::auto_complete`]).
    pub fn auto_complete(mut self, mode: AutoComplete) -> Self {
        self.auto_complete = Some(mode);
        self
    }

    /// Sets or clears the optional `aria-autocomplete` hint.
    pub fn auto_complete_opt(mut self, mode: Option<AutoComplete>) -> Self {
        self.auto_complete = mode;
        self
    }

    /// Sets `aria-activedescendant` to the currently highlighted suggestion key.
    pub fn active_descendant(mut self, key: Option<impl Into<String>>) -> Self {
        self.active_descendant = key.map(Into::into);
        self
    }

    /// Replaces the queued [`EditActs`] handlers and visual modifiers.
    pub fn with_edits(mut self, edits: EditActs) -> Self {
        self.edits = edits;
        self
    }

    /// Connects the mutable [`TextEdit`] lens (skipped when disabled).
    pub fn on_edit<S: 'static>(
        mut self,
        f: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static,
    ) -> Self {
        self.edits.edit(f);
        self
    }

    /// Connects a fallible [`TextEdit`] lens ([`El::on_edit_opt`], skipped when disabled).
    /// Returning `None` drops events and focus sync when the [`TextEdit`] is gone.
    pub fn on_edit_opt<S: 'static>(
        mut self,
        f: impl for<'a> Fn(&'a mut S) -> Option<&'a mut TextEdit> + 'static,
    ) -> Self {
        self.edits.edit_opt(f);
        self
    }

    /// Called when the user edits text (skipped when disabled).
    pub fn on_change<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.edits.change(f);
        self
    }

    /// Called on submit (skipped when disabled).
    pub fn on_submit<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.edits.submit(f);
        self
    }

    /// Intercepts key events on the inner editor (skipped when disabled).
    pub fn on_key<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &rune::KeyEvent, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.edits.key(f);
        self
    }

    /// Called when the editor loses focus, including window deactivation (skipped when disabled).
    pub fn on_blur<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.edits.blur(f);
        self
    }

    /// Called on in-window focus gain/loss (skipped when disabled).
    pub fn on_focus_change<S: 'static>(
        mut self,
        f: impl Fn(&mut S, bool, &mut Tx) + 'static,
    ) -> Self {
        self.edits.focus_change(f);
        self
    }

    /// Called after caret/selection changes (skipped when disabled).
    pub fn on_selection<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.edits.selection(f);
        self
    }

    /// Installs a pre-erased [`EditLens`] (skipped when disabled).
    pub fn on_edit_lens(mut self, lens: EditLens) -> Self { self.edits.edit_lens(lens); self }
    /// Installs a pre-erased change [`TxHandler`] (skipped when disabled).
    pub fn on_change_handler(mut self, handler: TxHandler) -> Self { self.edits.change_handler(handler); self }
    /// Installs a pre-erased submit [`TxHandler`] (skipped when disabled).
    pub fn on_submit_handler(mut self, handler: TxHandler) -> Self { self.edits.submit_handler(handler); self }
    /// Installs a pre-erased input [`KeyHandler`] (skipped when disabled).
    pub fn on_key_handler(mut self, handler: KeyHandler) -> Self { self.edits.key_handler(handler); self }
    /// Installs a pre-erased focus-lost [`TxHandler`] (skipped when disabled).
    pub fn on_blur_handler(mut self, handler: TxHandler) -> Self { self.edits.blur_handler(handler); self }
    /// Installs a pre-erased focus-change [`BoolHandler`] (skipped when disabled).
    pub fn on_focus_change_handler(mut self, handler: BoolHandler) -> Self { self.edits.focus_change_handler(handler); self }
    /// Installs a pre-erased selection-change [`TxHandler`] (skipped when disabled).
    pub fn on_selection_handler(mut self, handler: TxHandler) -> Self { self.edits.selection_handler(handler); self }
    /// Installs a pre-erased paste [`InputPasteHandler`] (skipped when disabled).
    pub fn on_paste_handler(mut self, handler: InputPasteHandler) -> Self { self.edits.paste_handler(handler); self }
    /// Installs a pre-erased copy/cut [`InputCopyHandler`] (skipped when disabled).
    pub fn on_copy_handler(mut self, handler: InputCopyHandler) -> Self { self.edits.copy_handler(handler); self }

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