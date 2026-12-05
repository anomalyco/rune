//! Composable headless [`Combobox`] primitive, explicit [`ComboboxState`] machine, fuzzy/custom
//! [`ComboboxFilter`], and shared search-field keyboard helpers (`Up`/`Down` wrapping, `Ctrl+N`/`P`,
//! `PageUp`/`PageDown`, empty-query `Home`/`End`, composition-safe `Enter`/`Escape`, and
//! disabled-option skipping) without any default visual chrome.

use std::cmp::Reverse;
use std::rc::Rc;

use rune::machine::Effects;
use rune::{AutoComplete, El, HasPopup, KeyEvent, TextEdit, TextStyle, Tx, col, row, text, text_input};

use crate::list_nav::{NavAction, NavPolicy};
use crate::{
    FloatingPlacement, ListboxItem, Placement, Popover, anchor_trigger, content_key, nonblank,
    trigger_key,
};

/// One selectable option inside a [`Combobox`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComboboxOption {
    /// Stable identifier reported to `on_choose` and matched against `current`.
    pub id: String,
    /// Display and accessible label (searched by the built-in filter).
    pub label: String,
    /// Secondary muted text shown after [`Self::label`] (and searched by the built-in filter).
    pub detail: String,
    /// Whether this option is disabled (skipped by keyboard navigation and cannot be chosen).
    pub disabled: bool,
}

impl ComboboxOption {
    /// Creates an enabled option with a stable `id` and display `label`.
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self { id: id.into(), label: label.into(), detail: String::new(), disabled: false }
    }
    /// Secondary muted text shown after [`Self::label`] (and searched by the built-in filter).
    pub fn detail(mut self, detail: impl Into<String>) -> Self { self.detail = detail.into(); self }
    /// Marks this option as disabled (skipped by keyboard navigation and cannot be chosen).
    pub fn disabled(mut self, disabled: bool) -> Self { self.disabled = disabled; self }
}

/// A combobox's popover and highlight, owned by the app (`ComboboxState::default()`), as one
/// explicit machine: closed, or open with its search field focused and a highlighted row. The
/// highlight is the row the keys or the pointer chose, or none, which is the first enabled row
/// the query lists: an edit to the query lets go of a chosen row, as Desktop's list does
/// (`ui/src/hooks/list-machine.ts`), so deleting back to an earlier query never brings back a
/// row chosen for it.
#[derive(Clone, Debug, Default)]
pub struct ComboboxState {
    search: TextEdit,
    phase: ComboboxPhase,
}

/// Phase of a [`ComboboxState`] machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ComboboxPhase {
    #[default]
    Closed,
    /// `highlight`: the row the keys or the pointer chose; none is the query's first enabled row.
    Open { highlight: Option<String> },
}

/// Events accepted by [`ComboboxState::step`].
pub enum ComboboxEvent<'a> {
    /// The trigger: opens on `current` (the chosen option), or closes.
    Toggle { current: Option<&'a str> },
    /// Escape, a press outside, a choice.
    Close,
    /// The query changed.
    Edited,
    /// The keys (`reveal`, which scrolls it into view) or the pointer moved the highlight to row `id`.
    Highlight { id: String, reveal: bool },
}

/// Side effects emitted by [`ComboboxState::step`].
#[derive(Debug, PartialEq, Eq)]
pub enum ComboboxEffect {
    /// Scroll row `id` into view.
    Reveal(String),
}

impl ComboboxState {
    /// Returns whether the combobox popover is currently open.
    pub fn is_open(&self) -> bool { matches!(self.phase, ComboboxPhase::Open { .. }) }
    /// Returns the current [`ComboboxPhase`].
    pub fn phase(&self) -> &ComboboxPhase { &self.phase }
    /// Returns an immutable reference to the search input [`TextEdit`] state.
    pub fn search(&self) -> &TextEdit { &self.search }
    /// Returns a mutable reference to the search input [`TextEdit`] state (for [`El::on_edit`]).
    pub fn search_mut(&mut self) -> &mut TextEdit { &mut self.search }
    /// The row the keys or the pointer chose, while open.
    pub fn active(&self) -> Option<&str> {
        match &self.phase {
            ComboboxPhase::Open { highlight } => highlight.as_deref(),
            ComboboxPhase::Closed => None,
        }
    }
    /// Transitions to [`ComboboxPhase::Closed`], blurring the search field and cancelling IME.
    pub fn close(&mut self) { self.step(ComboboxEvent::Close); }

    /// Advances the combobox state machine and returns any scroll-reveal side effects.
    pub fn step(&mut self, event: ComboboxEvent<'_>) -> Effects<ComboboxEffect> {
        match (&mut self.phase, event) {
            (ComboboxPhase::Closed, ComboboxEvent::Toggle { current }) => {
                self.search.clear();
                self.search.focused = true;
                self.phase = ComboboxPhase::Open { highlight: current.map(str::to_owned) };
                current.map_or(Effects::none(), |id| Effects::one(ComboboxEffect::Reveal(id.to_owned())))
            }
            (ComboboxPhase::Open { .. }, ComboboxEvent::Toggle { .. } | ComboboxEvent::Close) => {
                self.phase = ComboboxPhase::Closed;
                self.search.focused = false;
                self.search.cancel_composition();
                self.search.break_history_group();
                Effects::none()
            }
            (ComboboxPhase::Open { highlight }, ComboboxEvent::Edited) => {
                *highlight = None;
                Effects::none()
            }
            (ComboboxPhase::Open { highlight }, ComboboxEvent::Highlight { id, reveal }) => {
                *highlight = Some(id.clone());
                if reveal { Effects::one(ComboboxEffect::Reveal(id)) } else { Effects::none() }
            }
            (ComboboxPhase::Closed, _) => Effects::none(),
        }
    }

    /// Resolves the active option's index into `options` from `filtered` indices: the explicit
    /// [`Self::active`] highlight when present and enabled, else the first enabled filtered row.
    pub fn active_index(&self, options: &[ComboboxOption], filtered: &[usize]) -> Option<usize> {
        if let Some(index) = filtered
            .iter()
            .copied()
            .find(|&i| !options[i].disabled && Some(options[i].id.as_str()) == self.active())
        {
            return Some(index);
        }
        filtered.iter().copied().find(|&i| !options[i].disabled)
    }
}

/// Custom option filter/ranking callback returning indices into `options` in display order.
pub type ComboboxFilterFn = Rc<dyn Fn(&[ComboboxOption], &str) -> Vec<usize>>;

/// Strategy for filtering and ranking [`ComboboxOption`]s against the search query.
#[derive(Clone, Default)]
pub enum ComboboxFilter {
    /// Built-in case-insensitive subsequence filter over `label` and `detail`.
    #[default]
    BuiltIn,
    /// Skips filtering and displays `options` in slice order (for caller-managed results).
    External,
    /// Caller-supplied filter/rank callback; duplicate and out-of-bounds indices are ignored.
    Custom(ComboboxFilterFn),
}

impl ComboboxFilter {
    /// Creates a [`Self::Custom`] filter from a per-option predicate preserving original order.
    pub fn predicate(predicate: impl Fn(&ComboboxOption, &str) -> bool + 'static) -> Self {
        Self::Custom(Rc::new(move |options, query| {
            options
                .iter()
                .enumerate()
                .filter_map(|(i, option)| predicate(option, query).then_some(i))
                .collect()
        }))
    }

    /// Creates a [`Self::Custom`] filter from a full-slice ranking function.
    pub fn custom(rank: impl Fn(&[ComboboxOption], &str) -> Vec<usize> + 'static) -> Self {
        Self::Custom(Rc::new(rank))
    }

    /// Returns whether this filter passes `options` through externally without client filtering.
    pub fn is_external(&self) -> bool { matches!(self, Self::External) }

    /// Returns valid, deduplicated indices into `options` in display order for `query`.
    pub fn apply(&self, options: &[ComboboxOption], query: &str) -> Vec<usize> {
        match self {
            Self::BuiltIn => filter_combobox_options(options, query),
            Self::External => (0..options.len()).collect(),
            Self::Custom(f) => {
                let mut seen = vec![false; options.len()];
                f(options, query)
                    .into_iter()
                    .filter(|&i| match seen.get_mut(i) {
                        Some(slot) if !*slot => {
                            *slot = true;
                            true
                        }
                        _ => false,
                    })
                    .collect()
            }
        }
    }
}

/// Standard option element key inside a [`Combobox`]: `{key}-option-{option_id}`.
pub fn combobox_option_key(key: &str, option_id: &str) -> String {
    format!("{key}-option-{option_id}")
}

/// Case-insensitive subsequence match score; contiguous runs and word-boundary matches rank first.
///
/// Expects `query` to already be lowercased (see [`filter_combobox_options`]).
pub fn score_combobox_match(query: &str, value: &str) -> Option<i32> {
    let needle: Vec<_> = query.chars().collect();
    let mut n = 0;
    let mut score = 0;
    let mut previous = false;
    let mut boundary = true;
    for c in value.to_lowercase().chars() {
        if n < needle.len() && c == needle[n] {
            score += 10 + if previous { 12 } else { 0 } + if boundary { 8 } else { 0 };
            previous = true;
            n += 1;
        } else {
            previous = false;
            score -= 1;
        }
        boundary = !c.is_alphanumeric();
    }
    (n == needle.len()).then_some(score)
}

/// Filters and ranks `options` using [`score_combobox_match`] over `label` and `detail`.
/// Blank queries return all indices in original order; ties preserve slice order.
pub fn filter_combobox_options(options: &[ComboboxOption], query: &str) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return (0..options.len()).collect();
    }
    let mut matches: Vec<_> = options
        .iter()
        .enumerate()
        .filter_map(|(i, o)| {
            score_combobox_match(&query, &o.label)
                .into_iter()
                .chain(score_combobox_match(&query, &o.detail))
                .max()
                .map(|s| (i, s))
        })
        .collect();
    matches.sort_by_key(|(i, s)| (Reverse(*s), *i));
    matches.into_iter().map(|(i, _)| i).collect()
}

/// Result of routing a search-field [`KeyEvent`] through [`handle_combobox_search_key`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComboboxKeyOutcome {
    /// Key should continue to the underlying text input.
    Ignored,
    /// Key was consumed (navigation, Escape, key-repeat Enter, or Enter with no enabled option).
    Handled,
    /// `Enter` selected the enabled option with this stable ID and closed the combobox.
    Choose(String),
}

/// Toggles `state` between open and closed, scheduling a scroll-reveal for `current` when opening.
/// Returns `true` when opening cleared a prior non-empty search query.
pub fn toggle_combobox(
    state: &mut ComboboxState,
    current: Option<&str>,
    key: &str,
    tx: &mut Tx,
) -> bool {
    let cleared = !state.is_open() && !state.search.text.is_empty();
    for effect in state.step(ComboboxEvent::Toggle { current }) {
        match effect {
            ComboboxEffect::Reveal(id) => tx.scroll_into_view(combobox_option_key(key, &id)),
        }
    }
    cleared && state.is_open()
}

/// Updates `state` after a search-field edit: drops any prior explicit highlight and, for
/// non-external filters, scrolls the first enabled matching option into view.
pub fn on_combobox_search_change(
    state: &mut ComboboxState,
    options: &[ComboboxOption],
    filter: &ComboboxFilter,
    key: &str,
    tx: &mut Tx,
) {
    state.step(ComboboxEvent::Edited);
    // External mode supplies a fresh pre-filtered slice on the next view commit, so the captured
    // slice's first option can be absent or re-ranked; `reveal_selected` reveals the new first
    // enabled row when that commit lands.
    if filter.is_external() {
        return;
    }
    if let Some(i) =
        filter.apply(options, &state.search.text).into_iter().find(|&i| !options[i].disabled)
    {
        tx.scroll_into_view(combobox_option_key(key, &options[i].id));
    }
}

/// Decodes and applies search-list keyboard navigation (`NavPolicy::search_list`) against `state`.
/// Returns [`ComboboxKeyOutcome::Ignored`] while IME composition (`preedit`) is active.
pub fn handle_combobox_search_key(
    state: &mut ComboboxState,
    options: &[ComboboxOption],
    filter: &ComboboxFilter,
    key: &str,
    page: usize,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> ComboboxKeyOutcome {
    if state.search.preedit().is_some() {
        return ComboboxKeyOutcome::Ignored;
    }
    let Some(action) = NavPolicy::search_list(state.search.text.is_empty()).decode(ev, page) else {
        return ComboboxKeyOutcome::Ignored;
    };
    if action == NavAction::Escape {
        if !tx.key_repeat() {
            state.close();
        }
        return ComboboxKeyOutcome::Handled;
    }
    let choices = filter.apply(options, &state.search.text);
    let enabled: Vec<_> = choices.into_iter().filter(|&i| !options[i].disabled).collect();
    let active = state.active_index(options, &enabled);
    match action {
        NavAction::Activate => {
            if tx.key_repeat() {
                return ComboboxKeyOutcome::Handled;
            }
            let selected = active.map(|i| options[i].id.clone());
            state.close();
            selected.map_or(ComboboxKeyOutcome::Handled, ComboboxKeyOutcome::Choose)
        }
        NavAction::Move { step, .. } => {
            let index = active.and_then(|i| enabled.iter().position(|v| *v == i));
            if !enabled.is_empty()
                && let Some(next) = step.target(index, enabled.len(), true)
            {
                let id = options[enabled[next]].id.clone();
                for effect in state.step(ComboboxEvent::Highlight { id, reveal: true }) {
                    match effect {
                        ComboboxEffect::Reveal(id) => tx.scroll_into_view(combobox_option_key(key, &id)),
                    }
                }
            }
            ComboboxKeyOutcome::Handled
        }
        NavAction::Escape | NavAction::SelectAll => ComboboxKeyOutcome::Handled,
    }
}

/// Moves the highlight to the hovered filtered row without triggering a scroll-reveal.
pub fn on_combobox_option_hover(
    state: &mut ComboboxState,
    options: &[ComboboxOption],
    choices: &[usize],
    visible_index: usize,
) {
    if let Some(&orig) = choices.get(visible_index) {
        state.step(ComboboxEvent::Highlight { id: options[orig].id.clone(), reveal: false });
    }
}

/// Resolves the accessible label for a combobox's search field (`custom` when non-blank, else the
/// localized `"Search"` / `"Search <name>"` label).
pub fn combobox_search_label(name: &str, custom: Option<&str>) -> String {
    custom
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let target = (!name.is_empty()).then_some(name);
            rune::labels::label(rune::Label::Search(target))
        })
}

/// Resolves the trigger's display label: `explicit` wins, else the label of the option whose `id`
/// matches `current`.
pub fn resolve_combobox_trigger_label<'a>(
    options: &'a [ComboboxOption],
    current: Option<&str>,
    explicit: Option<&'a str>,
) -> Option<&'a str> {
    explicit.or_else(|| {
        let id = current?;
        options.iter().find(|o| o.id == id).map(|o| o.label.as_str())
    })
}

/// State passed to a [`Combobox::render_option`] render callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ComboboxOptionState<'a> {
    /// Zero-based position inside the currently filtered list.
    pub index: usize,
    /// Zero-based index inside the original unfiltered options slice.
    pub option_index: usize,
    /// The underlying [`ComboboxOption`].
    pub option: &'a ComboboxOption,
    /// Whether this enabled option is the active descendant.
    pub active: bool,
    /// Whether this option matches [`Combobox::current`].
    pub selected: bool,
}

type AccessFn<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut ComboboxState>;
type ChooseFn<S> = Rc<dyn Fn(&mut S, &str, &mut Tx)>;
type SearchChangeFn<S> = Rc<dyn Fn(&mut S, &str, &mut Tx)>;
type RenderOptionFn = Box<dyn Fn(ComboboxOptionState<'_>) -> El>;

/// Composable headless searchable combobox builder built on [`Popover`], [`ListboxItem`],
/// [`FloatingPlacement`], and [`crate::list_nav`].
///
/// Renders a keyed trigger anchor (`{key}-trigger`) in place and, while open and enabled, mounts
/// a non-modal floating dialog (`{key}-content`) containing a search input (`autoComplete="list"`,
/// `aria-activedescendant`, `aria-controls="{key}-listbox"`) and a filtered `role="listbox"` with
/// `role="option"` rows. Supports both combined ([`Self::build`]) and split
/// ([`Self::build_trigger`] + [`Self::build_overlay`]) rendering.
pub struct Combobox<S> {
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
    access: AccessFn<S>,
    choose: Option<ChooseFn<S>>,
    search_change: Option<SearchChangeFn<S>>,
}

impl<S: 'static> Combobox<S> {
    /// Creates a headless combobox keyed `key` reading from `state` and routing mutations through
    /// `access`.
    pub fn new(
        key: impl Into<String>,
        state: &ComboboxState,
        options: &[ComboboxOption],
        access: impl for<'a> Fn(&'a mut S) -> &'a mut ComboboxState + 'static,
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
            access: Rc::new(access),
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
    /// Called when an enabled option is chosen via click or `Enter`.
    pub fn on_choose(mut self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self { self.choose = Some(Rc::new(f)); self }
    /// Called with the updated query when the search field changes, and with `""` when toggling
    /// open clears a prior non-empty query.
    pub fn on_search_change(mut self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self { self.search_change = Some(Rc::new(f)); self }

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
            trigger = trigger.on_press_tx(move |s: &mut S, tx: &mut Tx| {
                let cleared = toggle_combobox(access(s), current.as_deref(), &key, tx);
                if cleared
                    && let Some(cb) = &search_change
                {
                    cb(s, "", tx);
                }
            });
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
            .on_edit(move |s: &mut S| edit_access(s).search_mut())
            .on_input_change(move |s: &mut S, tx: &mut Tx| {
                let query = {
                    let state = change_access(s);
                    on_combobox_search_change(state, &change_options, &change_filter, &change_key, tx);
                    search_change.as_ref().map(|_| state.search.text.clone())
                };
                if let (Some(cb), Some(query)) = (&search_change, query) {
                    cb(s, &query, tx);
                }
            })
            .on_input_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
                match handle_combobox_search_key(key_access(s), &key_options, &key_filter, &key_name, page, ev, tx) {
                    ComboboxKeyOutcome::Ignored => false,
                    ComboboxKeyOutcome::Handled => true,
                    ComboboxKeyOutcome::Choose(selected) => {
                        if let Some(choose) = &key_choose {
                            choose(s, &selected, tx);
                        }
                        true
                    }
                }
            });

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
                        .on_hover(move |s: &mut S| {
                            on_combobox_option_hover(hover_access(s), &hover_options, &hover_choices, visible_idx);
                        })
                        .on_press_tx(move |s: &mut S, tx: &mut Tx| {
                            choose_access(s).close();
                            if let Some(cb) = &choose {
                                cb(s, &id, tx);
                            }
                        });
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
            .on_close(move |s: &mut S| close_access(s).close())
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

#[cfg(test)]
#[path = "combobox_tests.rs"]
mod tests;
