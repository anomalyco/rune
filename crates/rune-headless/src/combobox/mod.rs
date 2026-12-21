//! Composable headless [`Combobox`] primitive, explicit [`ComboboxState`] machine, fuzzy/custom
//! [`ComboboxFilter`], and shared search-field keyboard helpers (`Up`/`Down` wrapping, `Ctrl+N`/`P`,
//! `PageUp`/`PageDown`, empty-query `Home`/`End`, composition-safe `Enter`/`Escape`, and
//! disabled-option skipping) without any default visual chrome.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::rc::Rc;

use rune::machine::Effects;
mod builder;
mod chips;

use rune::{Key, KeyEvent, Mods, TextEdit, Tx};

pub use self::builder::{Combobox, ErasedCombobox};
pub use self::chips::{
    ComboboxChipKeyOutcome, ComboboxChipRemove, ComboboxChipState, ComboboxLabels,
    combobox_dir_probe, handle_combobox_chip_key, handle_combobox_chip_key_with,
    handle_combobox_search_preview_key, handle_combobox_trigger_chip_key,
    handle_combobox_trigger_chip_key_with,
};
use crate::list_nav::{NavAction, NavPolicy};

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
    pub(super) search: TextEdit,
    phase: ComboboxPhase,
    focused_chip: Option<String>,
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
    /// The selected chip ID that currently holds roving keyboard focus, if any.
    pub fn focused_chip(&self) -> Option<&str> { self.focused_chip.as_deref() }
    /// Updates the focused multi-select chip ID directly (clearing it with `None`).
    pub fn set_focused_chip(&mut self, id: Option<String>) { self.focused_chip = id; }
    /// Synchronizes [`Self::focused_chip`] from a chip element's `on_focus_change` callback
    /// without letting an outgoing chip's blur clear a newer chip's focus.
    pub fn sync_focused_chip(&mut self, id: &str, focused: bool) {
        if focused {
            self.focused_chip = Some(id.to_owned());
        } else if self.focused_chip.as_deref() == Some(id) {
            self.focused_chip = None;
        }
    }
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
                self.focused_chip = None;
                self.phase = ComboboxPhase::Open { highlight: current.map(str::to_owned) };
                current.map_or(Effects::none(), |id| Effects::one(ComboboxEffect::Reveal(id.to_owned())))
            }
            (ComboboxPhase::Open { .. }, ComboboxEvent::Toggle { .. } | ComboboxEvent::Close) => {
                self.phase = ComboboxPhase::Closed;
                self.search.focused = false;
                self.focused_chip = None;
                self.search.cancel_composition();
                self.search.break_history_group();
                Effects::none()
            }
            (ComboboxPhase::Closed, ComboboxEvent::Close) => {
                self.focused_chip = None;
                Effects::none()
            }
            (ComboboxPhase::Open { highlight }, ComboboxEvent::Edited) => {
                *highlight = None;
                self.focused_chip = None;
                Effects::none()
            }
            (ComboboxPhase::Open { highlight }, ComboboxEvent::Highlight { id, reveal }) => {
                if reveal {
                    *highlight = Some(id.clone());
                    Effects::one(ComboboxEffect::Reveal(id))
                } else {
                    *highlight = Some(id);
                    Effects::none()
                }
            }
            (ComboboxPhase::Closed, _) => Effects::none(),
        }
    }

    /// Resolves the active option's index into `options` from `filtered` indices: the explicit
    /// [`Self::active`] highlight when present and enabled, else the first enabled filtered row.
    pub fn active_index(&self, options: &[ComboboxOption], filtered: &[usize]) -> Option<usize> {
        if let Some(index) = filtered.iter().copied().find(|&i| {
            options
                .get(i)
                .is_some_and(|opt| !opt.disabled && Some(opt.id.as_str()) == self.active())
        }) {
            return Some(index);
        }
        filtered
            .iter()
            .copied()
            .find(|&i| options.get(i).is_some_and(|opt| !opt.disabled))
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
                let mut out = f(options, query);
                out.retain(|&i| match seen.get_mut(i) {
                    Some(slot) if !*slot => {
                        *slot = true;
                        true
                    }
                    _ => false,
                });
                out
            }
        }
    }
}

/// Standard option element key inside a [`Combobox`]: `{key}-option-{option_id}`.
pub fn combobox_option_key(key: &str, option_id: &str) -> String {
    let mut out = String::with_capacity(key.len() + "-option-".len() + option_id.len());
    out.push_str(key);
    out.push_str("-option-");
    out.push_str(option_id);
    out
}

/// Standard selected-chip element key inside a multi-select [`Combobox`]: `{key}-chip-{option_id}`.
pub fn combobox_chip_key(key: &str, option_id: &str) -> String {
    let mut out = String::with_capacity(key.len() + "-chip-".len() + option_id.len());
    out.push_str(key);
    out.push_str("-chip-");
    out.push_str(option_id);
    out
}

/// Standard chip remove-button element key inside a multi-select [`Combobox`]:
/// `{key}-chip-remove-{option_id}`.
pub fn combobox_chip_remove_key(key: &str, option_id: &str) -> String {
    let mut out = String::with_capacity(key.len() + "-chip-remove-".len() + option_id.len());
    out.push_str(key);
    out.push_str("-chip-remove-");
    out.push_str(option_id);
    out
}

/// Case-insensitive subsequence match score; contiguous runs and word-boundary matches rank first.
///
/// Expects `query` to already be lowercased (see [`filter_combobox_options`]).
pub fn score_combobox_match(query: &str, value: &str) -> Option<i32> {
    if query.is_ascii() && value.is_ascii() {
        let needle = query.as_bytes();
        let mut n = 0;
        let mut score = 0;
        let mut previous = false;
        let mut boundary = true;
        for &b in value.as_bytes() {
            let c = b.to_ascii_lowercase();
            if n < needle.len() && c == needle[n] {
                score += 10 + if previous { 12 } else { 0 } + if boundary { 8 } else { 0 };
                previous = true;
                n += 1;
            } else {
                previous = false;
                score -= 1;
            }
            boundary = !c.is_ascii_alphanumeric();
        }
        return (n == needle.len()).then_some(score);
    }
    let mut needle = query.chars();
    let mut expected = needle.next();
    let mut score = 0;
    let mut previous = false;
    let mut boundary = true;
    let mut step = |c: char| {
        if expected == Some(c) {
            score += 10 + if previous { 12 } else { 0 } + if boundary { 8 } else { 0 };
            previous = true;
            expected = needle.next();
        } else {
            previous = false;
            score -= 1;
        }
        boundary = !c.is_alphanumeric();
    };
    // Context-sensitive final sigma (`Σ` -> `ς`) is the only case where `str::to_lowercase`
    // differs from per-character `char::to_lowercase`; stream without allocation otherwise.
    if value.contains('\u{03A3}') {
        for c in value.to_lowercase().chars() {
            step(c);
        }
    } else {
        for c in value.chars().flat_map(char::to_lowercase) {
            step(c);
        }
    }
    expected.is_none().then_some(score)
}

/// Filters and ranks `options` using [`score_combobox_match`] over `label` and `detail`.
/// Blank queries return all indices in original order; ties preserve slice order.
pub fn filter_combobox_options(options: &[ComboboxOption], query: &str) -> Vec<usize> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return (0..options.len()).collect();
    }
    let query: Cow<'_, str> =
        if trimmed.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) {
            Cow::Borrowed(trimmed)
        } else {
            Cow::Owned(trimmed.to_lowercase())
        };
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
    matches.sort_unstable_by_key(|&(i, s)| (Reverse(s), i));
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

/// Configuration for [`handle_combobox_search_key_with`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ComboboxSearchKeyConfig<'a> {
    /// Whether pressing `Enter` on an enabled option closes the popover (default `true`;
    /// `false` in multi-select mode so multiple options can be toggled in one visit).
    pub close_on_choose: bool,
    /// When `Some(id)`, pressing bare `Backspace` while the search field is empty requests
    /// removal of `id` (the last selected chip in multi-select mode).
    pub backspace_remove: Option<&'a str>,
}

impl Default for ComboboxSearchKeyConfig<'_> {
    fn default() -> Self {
        Self { close_on_choose: true, backspace_remove: None }
    }
}

/// Result of routing a search-field [`KeyEvent`] through [`handle_combobox_search_key_with`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComboboxSearchKeyOutcome {
    /// Key should continue to the underlying text input.
    Ignored,
    /// Key was consumed (navigation, Escape, key-repeat Enter/Backspace, or Enter with no enabled option).
    Handled,
    /// `Enter` activated the enabled option with this stable ID.
    Choose(String),
    /// Bare `Backspace` on an empty search field requested removal of the last selected option ID.
    RemoveLast(String),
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

/// Decodes and applies search-list keyboard navigation (`NavPolicy::search_list`) against `state`,
/// honouring stay-open selection and empty-query `Backspace` chip removal via `config`.
/// Returns [`ComboboxSearchKeyOutcome::Ignored`] while IME composition (`preedit`) is active.
pub fn handle_combobox_search_key_with(
    state: &mut ComboboxState,
    options: &[ComboboxOption],
    filter: &ComboboxFilter,
    key: &str,
    page: usize,
    ev: &KeyEvent,
    tx: &mut Tx,
    config: ComboboxSearchKeyConfig<'_>,
) -> ComboboxSearchKeyOutcome {
    if state.search.preedit().is_some() {
        return ComboboxSearchKeyOutcome::Ignored;
    }
    if let Some(last_id) = config.backspace_remove
        && ev.key == Key::Backspace
        && ev.mods == Mods::default()
        && state.search.text.is_empty()
    {
        return if tx.key_repeat() {
            ComboboxSearchKeyOutcome::Handled
        } else {
            ComboboxSearchKeyOutcome::RemoveLast(last_id.to_owned())
        };
    }
    let Some(action) = NavPolicy::search_list(state.search.text.is_empty()).decode(ev, page) else {
        return ComboboxSearchKeyOutcome::Ignored;
    };
    if action == NavAction::Escape {
        if !tx.key_repeat() {
            state.close();
        }
        return ComboboxSearchKeyOutcome::Handled;
    }
    let mut enabled = filter.apply(options, &state.search.text);
    enabled.retain(|&i| !options[i].disabled);
    let active = state.active_index(options, &enabled);
    match action {
        NavAction::Activate => {
            if tx.key_repeat() {
                return ComboboxSearchKeyOutcome::Handled;
            }
            let selected = active.map(|i| options[i].id.clone());
            if config.close_on_choose {
                state.close();
            }
            selected.map_or(ComboboxSearchKeyOutcome::Handled, ComboboxSearchKeyOutcome::Choose)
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
            ComboboxSearchKeyOutcome::Handled
        }
        NavAction::Escape | NavAction::SelectAll => ComboboxSearchKeyOutcome::Handled,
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
    match handle_combobox_search_key_with(
        state,
        options,
        filter,
        key,
        page,
        ev,
        tx,
        ComboboxSearchKeyConfig::default(),
    ) {
        ComboboxSearchKeyOutcome::Ignored => ComboboxKeyOutcome::Ignored,
        ComboboxSearchKeyOutcome::Handled | ComboboxSearchKeyOutcome::RemoveLast(_) => {
            ComboboxKeyOutcome::Handled
        }
        ComboboxSearchKeyOutcome::Choose(id) => ComboboxKeyOutcome::Choose(id),
    }
}

/// Moves the highlight to the hovered filtered row without triggering a scroll-reveal.
pub fn on_combobox_option_hover(
    state: &mut ComboboxState,
    options: &[ComboboxOption],
    choices: &[usize],
    visible_index: usize,
) {
    if let Some(opt) = choices.get(visible_index).and_then(|&orig| options.get(orig))
        && !opt.disabled
    {
        state.step(ComboboxEvent::Highlight { id: opt.id.clone(), reveal: false });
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

const LINEAR_LOOKUP_LIMIT: usize = 8;

/// Lazy first-match index from option ID to slice position, using SipHash because option IDs may
/// come from caller or user data and skipping allocation while either side is small.
struct OptionIndex<'a> {
    options: &'a [ComboboxOption],
    map: Option<HashMap<&'a str, usize>>,
    should_index: bool,
}

impl<'a> OptionIndex<'a> {
    fn new(options: &'a [ComboboxOption], lookups: usize) -> Self {
        Self {
            options,
            map: None,
            should_index: lookups > LINEAR_LOOKUP_LIMIT && options.len() > LINEAR_LOOKUP_LIMIT,
        }
    }

    fn get(&mut self, id: &str) -> Option<&'a ComboboxOption> {
        let options = self.options;
        if self.should_index {
            let map = self.map.get_or_insert_with(|| {
                let mut map = HashMap::with_capacity(options.len());
                for (i, opt) in options.iter().enumerate() {
                    map.entry(opt.id.as_str()).or_insert(i);
                }
                map
            });
            map.get(id).map(|&i| &options[i])
        } else {
            options.iter().find(|o| o.id == id)
        }
    }
}

fn explicit_label(explicit_labels: Option<&[String]>, index: usize) -> Option<&str> {
    explicit_labels
        .and_then(|labels| labels.get(index))
        .map(String::as_str)
        .filter(|l| !l.is_empty())
}

fn resolve_selected_labels_with<'a>(
    selected: &'a [String],
    explicit_labels: Option<&'a [String]>,
    options: &mut OptionIndex<'a>,
) -> Vec<(&'a str, &'a str)> {
    selected
        .iter()
        .enumerate()
        .map(|(i, id)| {
            let label = explicit_label(explicit_labels, i)
                .or_else(|| options.get(id).map(|o| o.label.as_str()))
                .unwrap_or(id.as_str());
            (id.as_str(), label)
        })
        .collect()
}

fn join_selected_labels(pairs: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (i, (_, label)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(label);
    }
    out
}

/// Resolves `(id, label)` pairs for ordered `selected` IDs against `options`, honouring
/// optional per-index `explicit_labels` overrides and falling back to each raw `id` when absent
/// from `options`.
pub fn resolve_combobox_selected_labels<'a>(
    options: &'a [ComboboxOption],
    selected: &'a [String],
    explicit_labels: Option<&'a [String]>,
) -> Vec<(&'a str, &'a str)> {
    let mut index = OptionIndex::new(options, selected.len());
    resolve_selected_labels_with(selected, explicit_labels, &mut index)
}

/// Joins resolved multi-select labels with `", "` for a trigger's accessible value, or returns
/// `explicit` when provided. Returns `None` when no options are selected and `explicit` is `None`.
pub fn resolve_combobox_multi_trigger_value(
    options: &[ComboboxOption],
    selected: &[String],
    explicit_labels: Option<&[String]>,
    explicit: Option<&str>,
) -> Option<String> {
    if let Some(explicit) = explicit {
        return Some(explicit.to_owned());
    }
    if selected.is_empty() {
        return None;
    }
    let pairs = resolve_combobox_selected_labels(options, selected, explicit_labels);
    Some(join_selected_labels(&pairs))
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


#[cfg(test)]
mod chips_tests;

#[cfg(test)]
#[path = "../combobox_tests.rs"]
mod tests;
