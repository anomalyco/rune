//! Non-generic [`ErasedCombobox`] builder and generic [`Combobox<S>`] façade.

use std::marker::PhantomData;
use std::rc::Rc;

use rune::{
    AutoComplete, EditLens, El, HasPopup, KeyHandler, TextStyle, Tx, TxHandler, col, row, text,
    text_input,
};

use super::{
    ComboboxFilter, ComboboxKeyOutcome, ComboboxOption, ComboboxOptionState, ComboboxState,
    combobox_option_key, combobox_search_label, handle_combobox_search_key,
    on_combobox_option_hover, on_combobox_search_change, resolve_combobox_trigger_label,
    toggle_combobox,
};
use crate::{
    FloatingPlacement, Lens, ListboxItem, Placement, Popover, StrHandler, anchor_trigger,
    content_key, nonblank, pin_lens, trigger_key,
};

type RenderOptionFn = Box<dyn Fn(ComboboxOptionState<'_>) -> El>;

/// Non-generic, type-erased companion to [`Combobox<S>`] driven by [`Lens<ComboboxState>`] and
/// [`StrHandler`], allowing component libraries to assemble searchable comboboxes without
/// threading `<S: 'static>` through public signatures.
pub struct ErasedCombobox {
    key: String,
    state: ComboboxState,
    options: Rc<Vec<ComboboxOption>>,
    filter: ComboboxFilter,
    current: Option<String>,
    current_label: Option<String>,
    label: Option<String>,
    placeholder: String,
    search_label: Option<String>,
    page_size: usize,
    floating: FloatingPlacement,
    disabled: bool,
    modal_wheel_outside: bool,
    has_popup: Option<HasPopup>,
    controls: bool,
    wire_trigger_role: bool,
    trigger: Option<El>,
    search_input: Option<El>,
    surface: Option<El>,
    list_container: Option<El>,
    render_option: Option<RenderOptionFn>,
    empty_content: Option<El>,
    footer: Option<El>,
    access: Lens<ComboboxState>,
    choose: Option<StrHandler>,
    search_change: Option<StrHandler>,
}

impl ErasedCombobox {
    /// Creates a type-erased headless combobox keyed `key` reading from `state` and routing
    /// mutations through `lens`.
    pub fn new(
        key: impl Into<String>,
        state: &ComboboxState,
        options: &[ComboboxOption],
        lens: Lens<ComboboxState>,
    ) -> Self {
        Self {
            key: key.into(),
            state: state.clone(),
            options: Rc::new(options.to_vec()),
            filter: ComboboxFilter::BuiltIn,
            current: None,
            current_label: None,
            label: None,
            placeholder: String::new(),
            search_label: None,
            page_size: 6,
            floating: FloatingPlacement::new(Placement::BottomStart),
            disabled: false,
            modal_wheel_outside: false,
            has_popup: Some(HasPopup::Listbox),
            controls: true,
            wire_trigger_role: true,
            trigger: None,
            search_input: None,
            surface: None,
            list_container: None,
            render_option: None,
            empty_content: None,
            footer: None,
            access: lens,
            choose: None,
            search_change: None,
        }
    }

    /// Accessible name shared by the trigger, dialog surface, and listbox.
    pub fn label(mut self, text: impl Into<String>) -> Self { self.label = Some(text.into()); self }
    /// Fallback accessible name when [`Self::label`] is unset.
    pub fn placeholder(mut self, text: impl Into<String>) -> Self { self.placeholder = text.into(); self }
    /// Sets the currently selected option ID.
    pub fn current(mut self, id: Option<&str>) -> Self { self.current = id.map(str::to_owned); self }
    /// Explicit label exposed as the trigger's accessibility value instead of looking up [`Self::current`].
    pub fn current_label(mut self, label: Option<&str>) -> Self { self.current_label = label.map(str::to_owned); self }
    /// Explicit accessible name for the search input (`aria-label`). Blank falls back to default.
    pub fn search_label(mut self, text: impl Into<String>) -> Self { self.search_label = Some(text.into()); self }
    /// Skips the built-in subsequence filter when `true` and preserves caller slice order.
    pub fn external_filter(mut self, enabled: bool) -> Self {
        self.filter = if enabled { ComboboxFilter::External } else { ComboboxFilter::BuiltIn };
        self
    }
    /// Filters `options` with a caller predicate preserving slice order.
    pub fn filter(mut self, predicate: impl Fn(&ComboboxOption, &str) -> bool + 'static) -> Self { self.filter = ComboboxFilter::predicate(predicate); self }
    /// Filters and ranks `options` with a caller function returning indices in display order.
    pub fn filter_with(mut self, rank: impl Fn(&[ComboboxOption], &str) -> Vec<usize> + 'static) -> Self { self.filter = ComboboxFilter::custom(rank); self }
    /// Sets the [`ComboboxFilter`] strategy directly.
    pub fn filter_mode(mut self, filter: ComboboxFilter) -> Self { self.filter = filter; self }
    /// Number of rows stepped by `PageUp` / `PageDown` (default `6`, clamped to `>= 1`).
    pub fn page_size(mut self, page: usize) -> Self { self.page_size = page.max(1); self }
    /// Preferred placement relative to the trigger (preserves the current gap).
    pub fn placement(mut self, placement: Placement) -> Self {
        let gap = self.floating.gap_points();
        self.floating = FloatingPlacement::new(placement).gap(gap);
        self
    }
    /// Distance in points between trigger and floating popover (default `4.0`).
    pub fn gap(mut self, gap: f32) -> Self { self.floating = self.floating.gap(gap); self }
    /// Full [`FloatingPlacement`] configuration.
    pub fn floating(mut self, floating: FloatingPlacement) -> Self { self.floating = floating; self }
    /// Disables the combobox: suppresses trigger press handling and omits the overlay.
    pub fn disabled(mut self, disabled: bool) -> Self { self.disabled = disabled; self }
    /// Dismisses the open popover on outside non-momentum wheel events and forwards them beneath.
    pub fn modal_wheel_outside(mut self, enabled: bool) -> Self { self.modal_wheel_outside = enabled; self }
    /// Value for `aria-haspopup` on the trigger (default `Some(HasPopup::Listbox)`).
    pub fn has_popup(mut self, popup: Option<HasPopup>) -> Self { self.has_popup = popup; self }
    /// Whether the open trigger emits `aria-controls="{key}-content"` (default `true`).
    pub fn controls(mut self, enabled: bool) -> Self { self.controls = enabled; self }
    /// Whether to apply `role="combobox"`, `label`, `focusable`, `disabled`, and `a11y_value` onto
    /// the trigger element (default `true`).
    pub fn wire_trigger_role(mut self, enabled: bool) -> Self { self.wire_trigger_role = enabled; self }
    /// Supplies a custom trigger [`El`].
    pub fn trigger(mut self, trigger: El) -> Self { self.trigger = Some(trigger); self }
    /// Supplies a custom [`rune::text_input`] element for the search field.
    pub fn search_input(mut self, input: El) -> Self { self.search_input = Some(input); self }
    /// Supplies a custom overlay surface container [`El`].
    pub fn surface(mut self, surface: El) -> Self { self.surface = Some(surface); self }
    /// Supplies a custom listbox container [`El`].
    pub fn list_container(mut self, container: El) -> Self { self.list_container = Some(container); self }
    /// Render-prop slot invoked for every filtered option.
    pub fn render_option(mut self, render: impl Fn(ComboboxOptionState<'_>) -> El + 'static) -> Self { self.render_option = Some(Box::new(render)); self }
    /// Element rendered inside the listbox when no options match the query.
    pub fn empty_content(mut self, empty: El) -> Self { self.empty_content = Some(empty); self }
    /// Optional footer element rendered after the listbox inside the open dialog.
    pub fn footer(mut self, footer: El) -> Self { self.footer = Some(footer); self }
    /// Installs a pre-erased [`StrHandler`] invoked when an enabled option is chosen.
    pub fn on_choose_handler(mut self, handler: StrHandler) -> Self { self.choose = Some(handler); self }
    /// Installs a pre-erased [`StrHandler`] invoked when the search query changes (and with `""`
    /// when toggling open clears a prior non-empty query).
    pub fn on_search_change_handler(mut self, handler: StrHandler) -> Self { self.search_change = Some(handler); self }

    fn name(&self) -> String {
        self.label.clone().unwrap_or_else(|| self.placeholder.clone())
    }

    fn make_trigger_el(&mut self) -> El {
        let open = self.state.is_open() && !self.disabled;
        let name = self.name();
        let trigger_label = resolve_combobox_trigger_label(
            &self.options,
            self.current.as_deref(),
            self.current_label.as_deref(),
        )
        .map(str::to_owned);
        let mut trigger = match self.trigger.take() {
            Some(custom) => custom,
            None => {
                let shown = trigger_label.as_deref().unwrap_or(self.placeholder.as_str());
                row().key(format!("{}-value-trigger", self.key)).child(text(shown).a11y_hidden())
            }
        };
        if self.wire_trigger_role {
            trigger = trigger
                .role("combobox")
                .label(name)
                .disabled(self.disabled)
                .focusable(!self.disabled);
            if let Some(value) = trigger_label {
                trigger = trigger.a11y_value(value);
            }
        }
        trigger = trigger.expanded(open);
        if let Some(popup) = self.has_popup {
            trigger = trigger.has_popup(popup);
        }
        if open && self.controls {
            trigger = trigger.controls(content_key(&self.key));
        }
        if !self.disabled {
            let access = Rc::clone(&self.access);
            let search_change = self.search_change.clone();
            let current = self.current.clone();
            let key = self.key.clone();
            trigger = trigger.on_press_handler(TxHandler::from_erased(move |mut s, tx| {
                let cleared = toggle_combobox(access(s.reborrow()), current.as_deref(), &key, tx);
                if cleared && let Some(cb) = &search_change {
                    cb(s, "", tx);
                }
            }));
        }
        trigger
    }

    fn build_open_popover(self, trigger: Option<El>) -> Popover {
        let name = self.name();
        let listbox_key = format!("{}-listbox", self.key);
        let choices: Rc<[usize]> = self.filter.apply(&self.options, &self.state.search.text).into();
        let active = self.state.active_index(&self.options, &choices);
        let search_label = combobox_search_label(&name, self.search_label.as_deref());

        let mut field = self.search_input.unwrap_or_else(|| {
            text_input(self.state.search(), TextStyle::new(14.0, 400.0)).single_line().key("search")
        });
        field = field.label(search_label).auto_complete(AutoComplete::List).controls(listbox_key.clone());
        if let Some(i) = active {
            field = field.active_descendant(combobox_option_key(&self.key, &self.options[i].id));
        }

        let (edit_access, change_access, key_access) =
            (Rc::clone(&self.access), Rc::clone(&self.access), Rc::clone(&self.access));
        let (change_options, key_options) = (Rc::clone(&self.options), Rc::clone(&self.options));
        let (change_filter, key_filter) = (self.filter.clone(), self.filter);
        let (change_key, key_name) = (self.key.clone(), self.key.clone());
        let (search_change, key_choose, page) = (self.search_change, self.choose.clone(), self.page_size);

        field = field
            .on_edit_handler(EditLens::from_erased(pin_lens(move |s| edit_access(s).search_mut())))
            .on_input_change_handler(TxHandler::from_erased(move |mut s, tx| {
                let query = {
                    let state = change_access(s.reborrow());
                    on_combobox_search_change(state, &change_options, &change_filter, &change_key, tx);
                    search_change.as_ref().map(|_| state.search.text.clone())
                };
                if let (Some(cb), Some(query)) = (&search_change, query) {
                    cb(s, &query, tx);
                }
            }))
            .on_input_key_handler(KeyHandler::from_erased(move |mut s, ev, tx| {
                match handle_combobox_search_key(key_access(s.reborrow()), &key_options, &key_filter, &key_name, page, ev, tx) {
                    ComboboxKeyOutcome::Ignored => false,
                    ComboboxKeyOutcome::Handled => true,
                    ComboboxKeyOutcome::Choose(selected) => {
                        if let Some(choose) = &key_choose {
                            choose(s, &selected, tx);
                        }
                        true
                    }
                }
            }));

        let mut list = self.list_container.unwrap_or_else(col).key(listbox_key).role("listbox");
        if let Some(n) = nonblank(&name) {
            list = list.label(n);
        }
        if choices.is_empty() {
            if let Some(empty) = self.empty_content {
                list = list.child(empty);
            }
        } else {
            let count = choices.len();
            for (visible_idx, &orig_idx) in choices.iter().enumerate() {
                let opt = &self.options[orig_idx];
                let is_active = active == Some(orig_idx);
                let is_selected = self.current.as_deref() == Some(opt.id.as_str());
                let visual = match &self.render_option {
                    Some(render) => render(ComboboxOptionState {
                        index: visible_idx,
                        option_index: orig_idx,
                        option: opt,
                        active: is_active,
                        selected: is_selected,
                    }),
                    None => row().child(text(&opt.label).a11y_hidden()),
                };
                let mut row_el = ListboxItem::new(&opt.id, &opt.label)
                    .description(&opt.detail)
                    .disabled(opt.disabled)
                    .visual(visual)
                    .build_virtual_option(visible_idx, count, is_active)
                    .key(combobox_option_key(&self.key, &opt.id));
                if !opt.disabled {
                    let (hover_access, hover_options, hover_choices) =
                        (Rc::clone(&self.access), Rc::clone(&self.options), Rc::clone(&choices));
                    let (choose_access, choose, id) =
                        (Rc::clone(&self.access), self.choose.clone(), opt.id.clone());
                    row_el = row_el
                        .on_hover_handler(TxHandler::from_erased(move |s, _tx| {
                            on_combobox_option_hover(hover_access(s), &hover_options, &hover_choices, visible_idx);
                        }))
                        .on_press_handler(TxHandler::from_erased(move |mut s, tx| {
                            choose_access(s.reborrow()).close();
                            if let Some(cb) = &choose {
                                cb(s, &id, tx);
                            }
                        }));
                }
                list = list.child(row_el);
            }
        }

        // Keep presses on disabled options, empty content, static footers, and surface gaps from
        // falling through the non-modal surface to the dismiss scrim or blurring the search field.
        let mut surface = self
            .surface
            .unwrap_or_else(col)
            .child(crate::dialog_focus_shield())
            .child(field)
            .child(list);
        if let Some(footer) = self.footer {
            surface = surface.child(footer);
        }

        let close_access = Rc::clone(&self.access);
        let mut pop = Popover::new(&self.key)
            .open(true)
            .floating(self.floating)
            .role("dialog")
            .has_popup(self.has_popup)
            .controls(self.controls)
            .modal(false)
            .modal_wheel_outside(self.modal_wheel_outside)
            .focus_return(true)
            .on_close_handler(TxHandler::from_erased(move |s, _tx| close_access(s).close()))
            .content(surface);
        if let Some(n) = nonblank(name) {
            pop = pop.label(n);
        }
        if let Some(trigger) = trigger {
            pop = pop.trigger(trigger);
        }
        pop
    }

    /// Builds only the keyed trigger anchor (`{key}-trigger`) without mounting any overlay, for
    /// pairing with [`Self::build_overlay`] using the same `key`.
    pub fn build_trigger(mut self) -> El {
        let trigger = self.make_trigger_el();
        anchor_trigger(trigger_key(&self.key), Some(trigger))
    }

    /// Pushes only the open popover's dismiss scrim and anchored dialog (`{key}-content`,
    /// anchored to `{key}-trigger` with focus return) into `layer`. Does nothing while closed or
    /// disabled.
    pub fn build_overlay(self, layer: &mut Vec<El>) {
        if !self.state.is_open() || self.disabled {
            return;
        }
        let _anchor = self.build_open_popover(None).build(layer);
    }

    /// Builds the keyed trigger anchor in place and, while open and enabled, mounts the floating
    /// search-and-listbox dialog into `layer`.
    pub fn build(mut self, layer: &mut Vec<El>) -> El {
        let trigger = self.make_trigger_el();
        if !self.state.is_open() || self.disabled {
            anchor_trigger(trigger_key(&self.key), Some(trigger))
        } else {
            self.build_open_popover(Some(trigger)).build(layer)
        }
    }
}

/// Composable headless searchable combobox builder built on [`Popover`], [`ListboxItem`],
/// [`FloatingPlacement`], and [`crate::list_nav`].
///
/// Thin state-typed wrapper over [`ErasedCombobox`].
pub struct Combobox<S>(ErasedCombobox, PhantomData<fn(&mut S)>);

impl<S: 'static> Combobox<S> {
    /// Creates a headless combobox keyed `key` reading from `state` and routing mutations through
    /// `access`.
    pub fn new(
        key: impl Into<String>,
        state: &ComboboxState,
        options: &[ComboboxOption],
        access: impl for<'a> Fn(&'a mut S) -> &'a mut ComboboxState + 'static,
    ) -> Self {
        let lens = Rc::new(pin_lens(move |s| access(s.downcast::<S>())));
        Self(ErasedCombobox::new(key, state, options, lens), PhantomData)
    }

    /// Unwraps the underlying type-erased [`ErasedCombobox`].
    pub fn into_erased(self) -> ErasedCombobox { self.0 }
    /// Accessible name shared by the trigger, dialog surface, and listbox.
    pub fn label(mut self, text: impl Into<String>) -> Self { self.0 = self.0.label(text); self }
    /// Fallback accessible name when [`Self::label`] is unset.
    pub fn placeholder(mut self, text: impl Into<String>) -> Self { self.0 = self.0.placeholder(text); self }
    /// Sets the currently selected option ID.
    pub fn current(mut self, id: Option<&str>) -> Self { self.0 = self.0.current(id); self }
    /// Explicit label exposed as the trigger's accessibility value instead of looking up [`Self::current`].
    pub fn current_label(mut self, label: Option<&str>) -> Self { self.0 = self.0.current_label(label); self }
    /// Explicit accessible name for the search input (`aria-label`). Blank falls back to default.
    pub fn search_label(mut self, text: impl Into<String>) -> Self { self.0 = self.0.search_label(text); self }
    /// Skips the built-in subsequence filter when `true` and preserves caller slice order.
    pub fn external_filter(mut self, enabled: bool) -> Self { self.0 = self.0.external_filter(enabled); self }
    /// Filters `options` with a caller predicate preserving slice order.
    pub fn filter(mut self, predicate: impl Fn(&ComboboxOption, &str) -> bool + 'static) -> Self { self.0 = self.0.filter(predicate); self }
    /// Filters and ranks `options` with a caller function returning indices in display order.
    pub fn filter_with(mut self, rank: impl Fn(&[ComboboxOption], &str) -> Vec<usize> + 'static) -> Self { self.0 = self.0.filter_with(rank); self }
    /// Sets the [`ComboboxFilter`] strategy directly.
    pub fn filter_mode(mut self, filter: ComboboxFilter) -> Self { self.0 = self.0.filter_mode(filter); self }
    /// Number of rows stepped by `PageUp` / `PageDown` (default `6`, clamped to `>= 1`).
    pub fn page_size(mut self, page: usize) -> Self { self.0 = self.0.page_size(page); self }
    /// Preferred placement relative to the trigger (preserves the current gap).
    pub fn placement(mut self, placement: Placement) -> Self { self.0 = self.0.placement(placement); self }
    /// Distance in points between trigger and floating popover (default `4.0`).
    pub fn gap(mut self, gap: f32) -> Self { self.0 = self.0.gap(gap); self }
    /// Full [`FloatingPlacement`] configuration.
    pub fn floating(mut self, floating: FloatingPlacement) -> Self { self.0 = self.0.floating(floating); self }
    /// Disables the combobox: suppresses trigger press handling and omits the overlay.
    pub fn disabled(mut self, disabled: bool) -> Self { self.0 = self.0.disabled(disabled); self }
    /// Dismisses the open popover on outside non-momentum wheel events and forwards them beneath.
    pub fn modal_wheel_outside(mut self, enabled: bool) -> Self { self.0 = self.0.modal_wheel_outside(enabled); self }
    /// Value for `aria-haspopup` on the trigger (default `Some(HasPopup::Listbox)`).
    pub fn has_popup(mut self, popup: Option<HasPopup>) -> Self { self.0 = self.0.has_popup(popup); self }
    /// Whether the open trigger emits `aria-controls="{key}-content"` (default `true`).
    pub fn controls(mut self, enabled: bool) -> Self { self.0 = self.0.controls(enabled); self }
    /// Whether to apply `role="combobox"`, `label`, `focusable`, `disabled`, and `a11y_value` onto
    /// the trigger element (default `true`).
    pub fn wire_trigger_role(mut self, enabled: bool) -> Self { self.0 = self.0.wire_trigger_role(enabled); self }
    /// Supplies a custom trigger [`El`].
    pub fn trigger(mut self, trigger: El) -> Self { self.0 = self.0.trigger(trigger); self }
    /// Supplies a custom [`rune::text_input`] element for the search field.
    pub fn search_input(mut self, input: El) -> Self { self.0 = self.0.search_input(input); self }
    /// Supplies a custom overlay surface container [`El`].
    pub fn surface(mut self, surface: El) -> Self { self.0 = self.0.surface(surface); self }
    /// Supplies a custom listbox container [`El`].
    pub fn list_container(mut self, container: El) -> Self { self.0 = self.0.list_container(container); self }
    /// Render-prop slot invoked for every filtered option.
    pub fn render_option(mut self, render: impl Fn(ComboboxOptionState<'_>) -> El + 'static) -> Self { self.0 = self.0.render_option(render); self }
    /// Element rendered inside the listbox when no options match the query.
    pub fn empty_content(mut self, empty: El) -> Self { self.0 = self.0.empty_content(empty); self }
    /// Optional footer element rendered after the listbox inside the open dialog.
    pub fn footer(mut self, footer: El) -> Self { self.0 = self.0.footer(footer); self }
    /// Called when an enabled option is chosen via click or `Enter`.
    pub fn on_choose(mut self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        self.0 = self.0.on_choose_handler(Rc::new(move |s, id, tx| f(s.downcast::<S>(), id, tx)));
        self
    }
    /// Called with the updated query when the search field changes, and with `""` when toggling
    /// open clears a prior non-empty query.
    pub fn on_search_change(mut self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        self.0 = self.0.on_search_change_handler(Rc::new(move |s, q, tx| f(s.downcast::<S>(), q, tx)));
        self
    }
    /// Builds only the keyed trigger anchor (`{key}-trigger`) without mounting any overlay.
    pub fn build_trigger(self) -> El { self.0.build_trigger() }
    /// Pushes only the open popover's dismiss scrim and anchored dialog into `layer`.
    pub fn build_overlay(self, layer: &mut Vec<El>) { self.0.build_overlay(layer) }
    /// Builds the keyed trigger anchor in place and mounts the floating dialog into `layer`.
    pub fn build(self, layer: &mut Vec<El>) -> El { self.0.build(layer) }
}
