//! Non-generic [`ErasedCombobox`] builder; the generic [`Combobox<S>`] façade lives in `facade`.

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

use rune::{
    AutoComplete, BoolHandler, Direction, EditLens, El, HasPopup, Key, KeyHandler, LiveRegion,
    Mods, TextStyle, Transition, TxHandler, col, row, text, text_input,
};

use super::{
    ComboboxChipKeyOutcome, ComboboxChipRemove, ComboboxChipState, ComboboxFilter, ComboboxLabels,
    ComboboxOption, ComboboxOptionState, ComboboxSearchKeyConfig, ComboboxSearchKeyOutcome,
    ComboboxState, LINEAR_LOOKUP_LIMIT, OptionIndex, combobox_chip_key, combobox_dir_probe,
    combobox_option_key, combobox_search_label, explicit_label, handle_combobox_chip_key_with,
    handle_combobox_search_key_with, handle_combobox_search_preview_key,
    handle_combobox_trigger_chip_key_with, join_selected_labels, on_combobox_option_hover,
    on_combobox_search_change, resolve_combobox_trigger_label, resolve_selected_labels_with,
    toggle_combobox,
};
use crate::popover::{apply_opt, builder_setters, floating_builder_setters};
use crate::{
    FloatingPlacement, Lens, ListboxItem, Placement, Popover, StrHandler, anchor_trigger,
    content_key, nonblank, pin_lens, trigger_key,
};

mod facade;

pub use facade::Combobox;

type RenderOptionFn = Box<dyn Fn(ComboboxOptionState<'_>) -> El>;
type RenderChipFn = Box<dyn Fn(ComboboxChipState<'_>) -> El>;
type RenderChipWithFn = Box<dyn Fn(ComboboxChipState<'_>, ComboboxChipRemove) -> El>;
type WrapElFn = Box<dyn FnOnce(El) -> El>;

/// Non-generic, type-erased companion to [`Combobox<S>`] driven by [`Lens<ComboboxState>`] and
/// [`StrHandler`], allowing component libraries to assemble searchable comboboxes without
/// threading `<S: 'static>` through public signatures.
pub struct ErasedCombobox {
    key: String,
    state: ComboboxState,
    options: Rc<[ComboboxOption]>,
    filter: ComboboxFilter,
    current: Option<String>,
    current_label: Option<String>,
    multiple: bool,
    close_on_choose: Option<bool>,
    backspace_focuses_chip: bool,
    labels: ComboboxLabels,
    selected: Vec<String>,
    selected_labels: Option<Vec<String>>,
    render_chip: Option<RenderChipFn>,
    render_chip_with: Option<RenderChipWithFn>,
    label: Option<String>,
    placeholder: String,
    search_label: Option<String>,
    page_size: usize,
    floating: FloatingPlacement,
    disabled: bool,
    invalid: bool,
    read_only: bool,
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
    transition: Option<Transition>,
    wrap_anchored: Option<WrapElFn>,
    access: Lens<ComboboxState>,
    choose: Option<StrHandler>,
    remove: Option<StrHandler>,
    search_change: Option<StrHandler>,
}

impl ErasedCombobox {
    /// Creates a type-erased headless combobox keyed `key` reading from `state` and routing
    /// mutations through `lens`. Defaults `has_popup` to `Some(HasPopup::Dialog)` to match the
    /// controlled `role("dialog")` popup (override or clear with [`Self::has_popup`]).
    #[inline]
    pub fn new(
        key: impl Into<String>,
        state: &ComboboxState,
        options: &[ComboboxOption],
        lens: Lens<ComboboxState>,
    ) -> Self {
        Self::new_inner(key.into(), state, options, lens)
    }

    fn new_inner(
        key: String,
        state: &ComboboxState,
        options: &[ComboboxOption],
        lens: Lens<ComboboxState>,
    ) -> Self {
        Self {
            key,
            state: state.clone(),
            options: Rc::from(options),
            filter: ComboboxFilter::BuiltIn,
            current: None,
            current_label: None,
            multiple: false,
            close_on_choose: None,
            backspace_focuses_chip: false,
            labels: ComboboxLabels::default(),
            selected: Vec::new(),
            selected_labels: None,
            render_chip: None,
            render_chip_with: None,
            label: None,
            placeholder: String::new(),
            search_label: None,
            page_size: 6,
            floating: FloatingPlacement::new(Placement::BottomStart),
            disabled: false,
            invalid: false,
            read_only: false,
            modal_wheel_outside: false,
            // Matches the controlled `Popover` popup's `role("dialog")` (WAI-ARIA 1.2);
            // override or clear with `has_popup(...)`.
            has_popup: Some(HasPopup::Dialog),
            controls: true,
            wire_trigger_role: true,
            trigger: None,
            search_input: None,
            surface: None,
            list_container: None,
            render_option: None,
            empty_content: None,
            footer: None,
            transition: None,
            wrap_anchored: None,
            access: lens,
            choose: None,
            remove: None,
            search_change: None,
        }
    }

    floating_builder_setters!(trigger_floating:);
    builder_setters!(
        (some_into(String): label, search_label)
        (into(String): placeholder)
        (opt_str: current, current_label)
        (set: filter_mode => filter: ComboboxFilter, has_popup => has_popup: Option<HasPopup>, labels => labels: ComboboxLabels)
        (set(bool): disabled, invalid, read_only, modal_wheel_outside, controls, wire_trigger_role, multiple, backspace_focuses_chip)
        (some(El): search_input, surface, list_container, empty_content, footer)
        (some(Transition): transition)
        (boxed:
            render_option: impl Fn(ComboboxOptionState<'_>) -> El + 'static,
            wrap_anchored: impl FnOnce(El) -> El + 'static
        )
        (some:
            close_on_choose => close_on_choose: bool,
            on_choose_handler => choose: StrHandler,
            on_remove_handler => remove: StrHandler,
            on_search_change_handler => search_change: StrHandler
        )
    );

    /// Skips the built-in subsequence filter when `true` and preserves caller slice order.
    pub fn external_filter(mut self, enabled: bool) -> Self {
        self.filter = if enabled {
            ComboboxFilter::External
        } else {
            ComboboxFilter::BuiltIn
        };
        self
    }

    /// Filters `options` with a caller predicate preserving slice order.
    pub fn filter(mut self, predicate: impl Fn(&ComboboxOption, &str) -> bool + 'static) -> Self {
        self.filter = ComboboxFilter::predicate(predicate);
        self
    }

    /// Filters and ranks `options` with a caller function returning indices in display order.
    pub fn filter_with(
        mut self,
        rank: impl Fn(&[ComboboxOption], &str) -> Vec<usize> + 'static,
    ) -> Self {
        self.filter = ComboboxFilter::custom(rank);
        self
    }

    /// Number of rows stepped by `PageUp` / `PageDown` (default `6`, clamped to `>= 1`).
    pub fn page_size(mut self, page: usize) -> Self {
        self.page_size = page.max(1);
        self
    }

    /// Sets the ordered list of currently selected option IDs for multi-select mode (deduplicating
    /// repeated IDs while preserving first-seen order).
    #[inline]
    pub fn selected<T: AsRef<str>>(mut self, ids: impl IntoIterator<Item = T>) -> Self {
        self.set_selected_inner(ids.into_iter().map(|id| id.as_ref().to_owned()).collect());
        self
    }

    fn set_selected_inner(&mut self, mut ids: Vec<String>) {
        if ids.len() > LINEAR_LOOKUP_LIMIT {
            let keep: Vec<bool> = {
                let mut seen = HashSet::with_capacity(ids.len());
                ids.iter().map(|id| seen.insert(id.as_str())).collect()
            };
            let mut keep = keep.into_iter();
            ids.retain(|_| keep.next().unwrap_or(false));
            self.selected = ids;
            return;
        }
        self.selected.clear();
        for id in ids {
            if !self.selected.contains(&id) {
                self.selected.push(id);
            }
        }
    }

    /// Sets optional display labels matching [`Self::selected`] by index (for
    /// [`Self::external_filter`] or split [`Self::build_trigger`]).
    #[inline]
    pub fn selected_labels<T: AsRef<str>>(mut self, labels: impl IntoIterator<Item = T>) -> Self {
        self.selected_labels =
            Some(labels.into_iter().map(|l| l.as_ref().to_owned()).collect());
        self
    }

    /// Custom inner content for each selected chip while keeping the default chip container and
    /// remove button. Overrides any prior [`Self::render_chip_with`].
    pub fn render_chip(mut self, render: impl Fn(ComboboxChipState<'_>) -> El + 'static) -> Self {
        self.render_chip = Some(Box::new(render));
        self.render_chip_with = None;
        self
    }

    /// Full per-chip override receiving [`ComboboxChipState`] and a pre-wired
    /// [`ComboboxChipRemove`] handle. Overrides any prior [`Self::render_chip`].
    pub fn render_chip_with(
        mut self,
        render: impl Fn(ComboboxChipState<'_>, ComboboxChipRemove) -> El + 'static,
    ) -> Self {
        self.render_chip_with = Some(Box::new(render));
        self.render_chip = None;
        self
    }

    fn should_close_on_choose(&self) -> bool {
        self.close_on_choose.unwrap_or(!self.multiple)
    }

    fn name(&self) -> String {
        self.label.as_ref().unwrap_or(&self.placeholder).clone()
    }

    fn make_trigger_el(&mut self) -> El {
        let show_invalid = self.invalid && !self.disabled;
        let read_only = self.read_only && !self.disabled;
        let open = self.state.is_open() && !self.disabled && !self.read_only;
        let name = self.name();
        let mut option_index = OptionIndex::new(&self.options, self.selected.len());
        let resolved_selected = if self.multiple
            && !self.selected.is_empty()
            && (self.current_label.is_none() || self.trigger.is_none())
        {
            resolve_selected_labels_with(
                &self.selected,
                self.selected_labels.as_deref(),
                &mut option_index,
            )
        } else {
            Vec::new()
        };
        let trigger_label = if self.multiple {
            self.current_label.clone().or_else(|| {
                (!resolved_selected.is_empty()).then(|| join_selected_labels(&resolved_selected))
            })
        } else {
            resolve_combobox_trigger_label(
                &self.options,
                self.current.as_deref(),
                self.current_label.as_deref(),
            )
            .map(str::to_owned)
        };
        let mut trigger = match self.trigger.take() {
            Some(custom) => custom,
            None if self.multiple => {
                let mut t = row()
                    .key([self.key.as_str(), "-value-trigger"].concat())
                    .flex_wrap();
                if self.selected.is_empty() {
                    t = t.child(text(&self.placeholder).a11y_hidden());
                } else {
                    // Use effective `read_only` (not raw `self.read_only`): `disabled` overrides
                    // `read_only` and keeps the disabled remove `button` mounted inside the chip.
                    let copy_button_role = read_only && self.render_chip_with.is_none();
                    let mut chips = row().key("chips").flex_wrap().shrink().min_w(0.0);
                    if !copy_button_role {
                        chips = chips.role("list");
                    }
                    let remove_handler = self.remove.clone().or_else(|| self.choose.clone());
                    let selected_rc: Rc<[String]> = Rc::from(self.selected.as_slice());
                    for (index, (id, label)) in resolved_selected.into_iter().enumerate() {
                        let option = option_index.get(id);
                        let focused = !self.disabled && self.state.focused_chip() == Some(id);
                        let chip_state = ComboboxChipState {
                            index,
                            id,
                            label,
                            option,
                            focused,
                            disabled: self.disabled,
                            read_only,
                        };
                        let remove_tx = remove_handler.as_ref().map(|h| {
                            let handler = Rc::clone(h);
                            let remove_id = id.to_owned();
                            TxHandler::from_erased(move |s, tx| handler(s, &remove_id, tx))
                        });
                        let remove_handle = ComboboxChipRemove::new(
                            &self.key,
                            id,
                            self.labels.remove_label(label),
                            self.labels.removed_announcement(label),
                            self.disabled || self.read_only,
                            remove_tx,
                        );
                        let mut chip = if let Some(render_with) = &self.render_chip_with {
                            render_with(chip_state, remove_handle)
                        } else {
                            let inner = match &self.render_chip {
                                Some(render) => render(chip_state).a11y_hidden(),
                                None => text(label).a11y_hidden(),
                            };
                            if read_only {
                                row().child(inner)
                            } else {
                                let remove_btn =
                                    remove_handle.bind(row().child(text("×").a11y_hidden()));
                                row().child(inner).child(remove_btn)
                            }
                        };
                        chip = chip
                            .key(combobox_chip_key(&self.key, id))
                            .role(if copy_button_role { "button" } else { "listitem" })
                            .label(label)
                            .disabled(self.disabled)
                            .focusable(!self.disabled)
                            .tab_index(-1)
                            .keyboard_focus_only();
                        if !self.disabled {
                            if copy_button_role {
                                let copy_label = label.to_owned();
                                chip = chip.press_on_return().chain_on_press(TxHandler::any(
                                    move |tx| {
                                        if !copy_label.is_empty() {
                                            tx.copy(copy_label.as_str());
                                        }
                                    },
                                ));
                            } else if !self.read_only {
                                let toggle_access = Rc::clone(&self.access);
                                let toggle_search_change = self.search_change.clone();
                                let toggle_current = self.selected.first().cloned();
                                let toggle_key = self.key.clone();
                                chip = chip.chain_on_press(TxHandler::from_erased(
                                    move |mut s, tx| {
                                        let cleared = toggle_combobox(
                                            toggle_access(s.reborrow()),
                                            toggle_current.as_deref(),
                                            &toggle_key,
                                            tx,
                                        );
                                        if cleared && let Some(cb) = &toggle_search_change {
                                            cb(s, "", tx);
                                        }
                                    },
                                ));
                            }
                            let focus_access = Rc::clone(&self.access);
                            let focus_id = id.to_owned();
                            let key_access = Rc::clone(&self.access);
                            let key_name = self.key.clone();
                            let key_selected = Rc::clone(&selected_rc);
                            let key_label = label.to_owned();
                            let key_labels = self.labels.clone();
                            let key_remove = remove_handler.clone();
                            chip = chip
                                .chain_on_focus_change_handler(BoolHandler::from_erased(
                                    move |s, is_focused, _tx| {
                                        focus_access(s).sync_focused_chip(&focus_id, is_focused);
                                    },
                                ))
                                .chain_on_key_handler(KeyHandler::from_erased(
                                    move |mut s, ev, tx| {
                                        if (read_only || key_remove.is_none())
                                            && ev.mods == Mods::default()
                                            && matches!(ev.key, Key::Backspace | Key::Delete)
                                        {
                                            return true;
                                        }
                                        let state = key_access(s.reborrow());
                                        let effective_open = !read_only && state.is_open();
                                        match handle_combobox_chip_key_with(
                                            state,
                                            &key_name,
                                            &key_selected,
                                            index,
                                            &key_label,
                                            &key_labels,
                                            ev,
                                            tx,
                                            effective_open,
                                        ) {
                                            ComboboxChipKeyOutcome::Ignored => false,
                                            ComboboxChipKeyOutcome::Handled => true,
                                            ComboboxChipKeyOutcome::Remove(remove_id) => {
                                                if let Some(cb) = &key_remove {
                                                    cb(s, &remove_id, tx);
                                                }
                                                true
                                            }
                                        }
                                    },
                                ));
                        }
                        chips = chips.child(chip);
                    }
                    t = t.child(chips);
                    if !self.disabled {
                        let trig_access = Rc::clone(&self.access);
                        let trig_key = self.key.clone();
                        t = t.chain_on_key_handler(KeyHandler::from_erased(move |s, ev, tx| {
                            let state = trig_access(s);
                            let effective_open = !read_only && state.is_open();
                            handle_combobox_trigger_chip_key_with(
                                state,
                                &trig_key,
                                &selected_rc,
                                ev,
                                tx,
                                effective_open,
                            )
                        }));
                    }
                }
                t
            }
            None => {
                let shown = trigger_label.as_deref().unwrap_or(&self.placeholder);
                row()
                    .key([self.key.as_str(), "-value-trigger"].concat())
                    .child(text(shown).a11y_hidden())
            }
        };
        if self.wire_trigger_role {
            trigger = trigger
                .role("combobox")
                .label(name)
                .disabled(self.disabled)
                .focusable(!self.disabled);
            if show_invalid {
                trigger = trigger.invalid(true);
            }
            if read_only {
                trigger = trigger.read_only(true);
            }
            if self.multiple && !self.disabled {
                trigger = trigger.tab_always(true);
            }
            apply_opt!(trigger; trigger_label => a11y_value);
        }
        trigger = trigger.expanded(open);
        apply_opt!(trigger; self.has_popup => has_popup);
        if open && self.controls {
            trigger = trigger.controls(content_key(&self.key));
        }
        if !self.disabled && !self.read_only {
            let access = Rc::clone(&self.access);
            let search_change = self.search_change.clone();
            let current = if self.multiple {
                self.selected.first().cloned()
            } else {
                self.current.clone()
            };
            let key = self.key.clone();
            trigger = trigger.chain_on_press(TxHandler::from_erased(move |mut s, tx| {
                let cleared = toggle_combobox(access(s.reborrow()), current.as_deref(), &key, tx);
                if cleared && let Some(cb) = &search_change {
                    cb(s, "", tx);
                }
            }));
        }
        trigger
    }

    fn build_open_popover(self, trigger: Option<El>, has_custom_trigger: bool) -> Popover {
        let name = self.name();
        let multiple = self.multiple;
        let has_chips = multiple && !has_custom_trigger && !self.selected.is_empty();
        let close_on_choose = self.should_close_on_choose();
        let backspace_focuses_chip = self.backspace_focuses_chip && !has_custom_trigger;
        let backspace_remove =
            (multiple && !backspace_focuses_chip).then(|| self.selected.last().cloned()).flatten();
        let last_remove_announcement = backspace_remove.as_deref().and_then(|last_id| {
            let explicit = explicit_label(self.selected_labels.as_deref(), self.selected.len() - 1);
            let label = resolve_combobox_trigger_label(&self.options, Some(last_id), explicit)
                .unwrap_or(last_id);
            self.labels.removed_announcement(label)
        });
        let current = self.current;
        let selected = self.selected;
        let dir_probe =
            (multiple && !has_custom_trigger).then(|| Rc::new(Cell::new(Direction::Ltr)));
        let listbox_key = [self.key.as_str(), "-listbox"].concat();
        let choices: Rc<[usize]> = self
            .filter
            .apply(&self.options, &self.state.search.text)
            .into();
        let active = self.state.active_index(&self.options, &choices);
        let search_label = combobox_search_label(&name, self.search_label.as_deref());

        let mut field = self.search_input.unwrap_or_else(|| {
            text_input(self.state.search(), TextStyle::new(14.0, 400.0))
                .single_line()
                .key("search")
        });
        field = field
            .label(search_label)
            .auto_complete(AutoComplete::List)
            .controls(listbox_key.clone());
        apply_opt!(field; active.map(|i| combobox_option_key(&self.key, &self.options[i].id)) => active_descendant);

        let edit_access = Rc::clone(&self.access);
        let (change_access, key_access) = (Rc::clone(&self.access), Rc::clone(&self.access));
        let (change_options, key_options) = (Rc::clone(&self.options), Rc::clone(&self.options));
        let (change_filter, key_filter) = (self.filter.clone(), self.filter);
        let (change_key, key_name) = (self.key.clone(), self.key.clone());
        let key_remove = self.remove.or_else(|| self.choose.clone());
        let (search_change, key_choose, page) =
            (self.search_change, self.choose.clone(), self.page_size);

        field = field
            .on_edit_handler(EditLens::from_erased(pin_lens(move |s| {
                edit_access(s).search_mut()
            })))
            .chain_on_input_change_handler(TxHandler::from_erased(move |mut s, tx| {
                let query = {
                    let state = change_access(s.reborrow());
                    on_combobox_search_change(
                        state,
                        &change_options,
                        &change_filter,
                        &change_key,
                        tx,
                    );
                    search_change.as_ref().map(|_| state.search.text.clone())
                };
                if let (Some(cb), Some(query)) = (&search_change, query) {
                    cb(s, &query, tx);
                }
            }))
            .chain_on_input_key_handler(KeyHandler::from_erased(move |mut s, ev, tx| {
                let cfg = ComboboxSearchKeyConfig {
                    close_on_choose,
                    backspace_remove: backspace_remove.as_deref(),
                };
                match handle_combobox_search_key_with(
                    key_access(s.reborrow()),
                    &key_options,
                    &key_filter,
                    &key_name,
                    page,
                    ev,
                    tx,
                    cfg,
                ) {
                    ComboboxSearchKeyOutcome::Ignored => false,
                    ComboboxSearchKeyOutcome::Handled => true,
                    ComboboxSearchKeyOutcome::Choose(chosen) => {
                        if let Some(choose) = &key_choose {
                            choose(s, &chosen, tx);
                        }
                        true
                    }
                    ComboboxSearchKeyOutcome::RemoveLast(id) => {
                        if let Some(remove) = &key_remove {
                            if let Some(msg) = &last_remove_announcement {
                                tx.announce(msg.clone(), LiveRegion::Polite);
                            }
                            remove(s, &id, tx);
                        }
                        true
                    }
                }
            }));
        if has_chips {
            let preview_access = Rc::clone(&self.access);
            let preview_key = self.key.clone();
            let preview_selected: Rc<[String]> = Rc::from(selected.as_slice());
            let preview_dir = Rc::clone(dir_probe.as_ref().expect("multiple dir probe"));
            field = field.chain_on_key_preview_handler(KeyHandler::from_erased(
                move |s, ev, tx| {
                    handle_combobox_search_preview_key(
                        preview_access(s),
                        &preview_key,
                        &preview_selected,
                        backspace_focuses_chip,
                        preview_dir.get(),
                        ev,
                        tx,
                    )
                },
            ));
        }

        let mut list = self
            .list_container
            .unwrap_or_else(col)
            .key(listbox_key)
            .role("listbox")
            .preserve_focus_on_press(true);
        if multiple {
            list = list.multiselectable(true);
        }
        apply_opt!(list; nonblank(&name) => label);
        if choices.is_empty() {
            apply_opt!(list; self.empty_content => child);
        } else {
            let count = choices.len();
            let selected_set: Option<HashSet<&str>> = (multiple
                && count > LINEAR_LOOKUP_LIMIT
                && selected.len() > LINEAR_LOOKUP_LIMIT)
                .then(|| selected.iter().map(String::as_str).collect());
            for (visible_idx, &orig_idx) in choices.iter().enumerate() {
                let opt = &self.options[orig_idx];
                let is_active = active == Some(orig_idx);
                let is_selected = if multiple {
                    match &selected_set {
                        Some(set) => set.contains(opt.id.as_str()),
                        None => selected.iter().any(|s| s == &opt.id),
                    }
                } else {
                    current.as_deref() == Some(opt.id.as_str())
                };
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
                let item = ListboxItem::new(&opt.id, &opt.label)
                    .description(&opt.detail)
                    .disabled(opt.disabled)
                    .selected(is_selected)
                    .visual(visual);
                let mut row_el = if multiple {
                    item.build_virtual_option_selected(visible_idx, count, is_active)
                } else {
                    item.build_virtual_option(visible_idx, count, is_active)
                }
                .key(combobox_option_key(&self.key, &opt.id));
                if !opt.disabled {
                    let hover_access = Rc::clone(&self.access);
                    let (hover_options, hover_choices) =
                        (Rc::clone(&self.options), Rc::clone(&choices));
                    let (choose_access, choose, id) =
                        (Rc::clone(&self.access), self.choose.clone(), opt.id.clone());
                    row_el = row_el
                        .chain_on_hover_handler(TxHandler::from_erased(move |s, _tx| {
                            on_combobox_option_hover(
                                hover_access(s),
                                &hover_options,
                                &hover_choices,
                                visible_idx,
                            );
                        }))
                        .chain_on_press(TxHandler::from_erased(move |mut s, tx| {
                            if close_on_choose {
                                choose_access(s.reborrow()).close();
                            }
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
        if let Some(dir) = dir_probe {
            surface = surface.child(combobox_dir_probe(dir));
        }
        apply_opt!(surface; self.footer => child);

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
            .on_close_handler(TxHandler::from_erased(move |s, _tx| {
                close_access(s).close()
            }))
            .content(surface);
        apply_opt!(pop;
            nonblank(name) => label,
            trigger => trigger,
            self.transition => transition,
            self.wrap_anchored => wrap_anchored_boxed,
        );
        pop
    }

    /// Builds only the keyed trigger anchor (`{key}-trigger`) without mounting any overlay, for
    /// pairing with [`Self::build_overlay`] using the same `key`.
    pub fn build_trigger(mut self) -> El {
        let trigger = self.make_trigger_el();
        anchor_trigger(trigger_key(&self.key), Some(trigger))
    }

    /// Pushes only the open popover's dismiss scrim and anchored dialog (`{key}-content`,
    /// anchored to `{key}-trigger` with focus return) into `layer`. Does nothing while closed,
    /// disabled, or read-only.
    pub fn build_overlay(self, layer: &mut Vec<El>) {
        if !self.state.is_open() || self.disabled || self.read_only {
            return;
        }
        let has_custom_trigger = self.trigger.is_some();
        let _anchor = self.build_open_popover(None, has_custom_trigger).build(layer);
    }

    /// Builds the keyed trigger anchor in place and, while open, enabled, and editable, mounts the
    /// floating search-and-listbox dialog into `layer`.
    pub fn build(mut self, layer: &mut Vec<El>) -> El {
        let has_custom_trigger = self.trigger.is_some();
        let trigger = self.make_trigger_el();
        if !self.state.is_open() || self.disabled || self.read_only {
            anchor_trigger(trigger_key(&self.key), Some(trigger))
        } else {
            self.build_open_popover(Some(trigger), has_custom_trigger).build(layer)
        }
    }
}
