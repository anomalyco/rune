//! Searchable select: Popover + TextInput + virtual rows. Keyboard contract follows
//! @opencode/ui's use-filtered-list: looping arrows, Ctrl-N/P, composition-safe Enter,
//! and editor modifiers left to the text field. Fuzzy scores are Rune's own ordering.
use std::borrow::Cow;
use std::rc::Rc;
use rune::machine::Effects;
use rune::{Color, El, Icon, TextEdit, Tx, col, el, icon, row};
use super::overlay::{anchor_trigger, trigger_key};
use super::popup_list::{PopupHandlers, PopupListCore, PopupRows};
use super::popover::{MenuWidth, PopupSurface};
use crate::list_nav::{NavAction, NavPolicy, page_size};
use crate::{Kit, Placement, Popover, PopupItem, Select, SelectAppearance, TextInput};

#[derive(Clone, Debug)]
pub struct ComboboxOption {
    pub id: String,
    pub label: String,
    pub detail: String,
    pub disabled: bool,
}
impl ComboboxOption {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self { id: id.into(), label: label.into(), detail: String::new(), disabled: false }
    }
    /// Secondary muted text shown after [`Self::label`] (and searched by the built-in filter).
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }
    /// Marks this option as disabled (skipped by keyboard navigation and cannot be chosen).
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ComboboxPhase {
    #[default]
    Closed,
    /// `highlight`: the row the keys or the pointer chose; none is the query's first enabled row.
    Open { highlight: Option<String> },
}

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

#[derive(Debug, PartialEq, Eq)]
pub enum ComboboxEffect {
    /// Scroll row `id` into view.
    Reveal(String),
}

impl ComboboxState {
    pub fn is_open(&self) -> bool { matches!(self.phase, ComboboxPhase::Open { .. }) }
    pub fn phase(&self) -> &ComboboxPhase { &self.phase }
    pub fn search(&self) -> &TextEdit { &self.search }
    /// The row the keys or the pointer chose, while open.
    pub fn active(&self) -> Option<&str> {
        match &self.phase {
            ComboboxPhase::Open { highlight } => highlight.as_deref(),
            ComboboxPhase::Closed => None,
        }
    }
    pub fn close(&mut self) { self.step(ComboboxEvent::Close); }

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

    fn active_index(&self, options: &[ComboboxOption], filtered: &[usize]) -> Option<usize> {
        if let Some(index) = filtered.iter().copied().find(|i| !options[*i].disabled && Some(options[*i].id.as_str()) == self.active()) {
            return Some(index);
        }
        filtered.iter().copied().find(|i| !options[*i].disabled)
    }
}

type FilterFn = Rc<dyn Fn(&[ComboboxOption], &str) -> Vec<usize>>;
type RowContentFn = Rc<dyn Fn(&ComboboxOption, bool) -> El>;
type RowLeadingFn = Rc<dyn Fn(&ComboboxOption) -> Option<El>>;
type RowTrailingFn = Rc<dyn Fn(&ComboboxOption, bool) -> Option<El>>;

#[derive(Clone, Default)]
enum FilterMode {
    #[default]
    BuiltIn,
    External,
    Custom(FilterFn),
}

impl FilterMode {
    fn apply(&self, options: &[ComboboxOption], query: &str) -> Vec<usize> {
        match self {
            Self::BuiltIn => filtered(options, query),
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

// Case-insensitive subsequence matching; contiguous matches and word starts rank first.
fn score(query: &str, value: &str) -> Option<i32> {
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
        } else { previous = false; score -= 1; }
        boundary = !c.is_alphanumeric();
    }
    (n == needle.len()).then_some(score)
}
fn filtered(options: &[ComboboxOption], query: &str) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    if query.is_empty() { return (0..options.len()).collect(); }
    let mut matches: Vec<_> = options.iter().enumerate().filter_map(|(i, o)| {
        score(&query, &o.label).into_iter().chain(score(&query, &o.detail)).max().map(|s| (i, s))
    }).collect();
    matches.sort_by_key(|(i, s)| (std::cmp::Reverse(*s), *i));
    matches.into_iter().map(|(i, _)| i).collect()
}

enum SearchKeyOutcome {
    Ignored,
    Handled,
    Choose(String),
}

fn toggle_combobox(state: &mut ComboboxState, current: Option<&str>, key: &str, tx: &mut Tx) -> bool {
    let cleared = !state.is_open() && !state.search.text.is_empty();
    for effect in state.step(ComboboxEvent::Toggle { current }) {
        match effect { ComboboxEffect::Reveal(id) => tx.scroll_into_view(format!("{key}-option-{id}")) }
    }
    cleared && state.is_open()
}

fn on_search_change(state: &mut ComboboxState, options: &[ComboboxOption], filter: &FilterMode, key: &str, tx: &mut Tx) {
    state.step(ComboboxEvent::Edited);
    // External mode supplies a fresh pre-filtered slice on the next view commit, so the captured
    // slice's first option can be absent or re-ranked; `reveal_selected` reveals the new first
    // enabled row when that commit lands.
    if matches!(filter, FilterMode::External) {
        return;
    }
    if let Some(i) = filter.apply(options, &state.search.text).into_iter().find(|&i| !options[i].disabled) {
        tx.scroll_into_view(format!("{key}-option-{}", options[i].id));
    }
}

fn handle_search_key(
    state: &mut ComboboxState,
    options: &[ComboboxOption],
    filter: &FilterMode,
    key: &str,
    page: usize,
    ev: &rune::KeyEvent,
    tx: &mut Tx,
) -> SearchKeyOutcome {
    if state.search.preedit().is_some() { return SearchKeyOutcome::Ignored; }
    let Some(action) = NavPolicy::search_list(state.search.text.is_empty()).decode(ev, page) else {
        return SearchKeyOutcome::Ignored;
    };
    if action == NavAction::Escape {
        if !tx.key_repeat() { state.close(); }
        return SearchKeyOutcome::Handled;
    }
    let choices = filter.apply(options, &state.search.text);
    let enabled: Vec<_> = choices.into_iter().filter(|&i| !options[i].disabled).collect();
    let active = state.active_index(options, &enabled);
    match action {
        NavAction::Activate => {
            if tx.key_repeat() { return SearchKeyOutcome::Handled; }
            let selected = active.map(|i| options[i].id.clone());
            state.close();
            selected.map_or(SearchKeyOutcome::Handled, SearchKeyOutcome::Choose)
        }
        NavAction::Move { step, .. } => {
            let index = active.and_then(|i| enabled.iter().position(|v| *v == i));
            if !enabled.is_empty() && let Some(next) = step.target(index, enabled.len(), true) {
                let id = options[enabled[next]].id.clone();
                for effect in state.step(ComboboxEvent::Highlight { id, reveal: true }) {
                    match effect { ComboboxEffect::Reveal(id) => tx.scroll_into_view(format!("{key}-option-{id}")) }
                }
            }
            SearchKeyOutcome::Handled
        }
        NavAction::Escape | NavAction::SelectAll => SearchKeyOutcome::Handled,
    }
}

fn on_option_hover(state: &mut ComboboxState, options: &[ComboboxOption], choices: &[usize], i: usize) {
    if let Some(&orig) = choices.get(i) {
        state.step(ComboboxEvent::Highlight { id: options[orig].id.clone(), reveal: false });
    }
}

type Access<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut ComboboxState>;
type Choose<S> = Rc<dyn Fn(&mut S, &str, &mut Tx)>;
type SearchChange<S> = Rc<dyn Fn(&mut S, &str, &mut Tx)>;

trait ComboboxBind {
    fn bind_trigger(&self, trigger: El, current: Option<String>, key: String) -> El;
    fn bind_popover(&self, popover: Popover) -> Popover;
    fn bind_field(&self, field: TextInput, options: Rc<Vec<ComboboxOption>>, filter: FilterMode, key: String, page: usize) -> TextInput;
    fn build_list(&self, list: PopupListCore, options: Rc<Vec<ComboboxOption>>, choices: Rc<[usize]>, k: &Kit) -> El;
}

/// The options a query lists, each made a row only when it mounts.
struct ComboRows {
    options: Rc<Vec<ComboboxOption>>,
    choices: Rc<[usize]>,
    current: Option<String>,
    check: &'static Icon,
    ink: Color,
    show_check: bool,
    leading: Option<RowLeadingFn>,
    trailing: Option<RowTrailingFn>,
    render_option: Option<RowContentFn>,
}

impl PopupRows for ComboRows {
    fn len(&self) -> usize { self.choices.len() }
    fn id(&self, i: usize) -> Cow<'_, str> { Cow::Borrowed(&self.options[self.choices[i]].id) }
    fn disabled(&self, i: usize) -> bool { self.options[self.choices[i]].disabled }
    fn item(&self, i: usize) -> Cow<'_, PopupItem> {
        let option = &self.options[self.choices[i]];
        let chosen = self.current.as_deref() == Some(option.id.as_str());
        let mut item = PopupItem::new(&option.id, &option.label).disabled(option.disabled);
        if let Some(leading) = self.leading.as_ref().and_then(|f| f(option)) {
            item = item.leading(leading);
        }
        if let Some(render) = &self.render_option {
            item = item.label_with(render(option, chosen));
        } else {
            item = item.description(&option.detail);
        }
        let check = self.show_check.then(|| {
            icon(self.check, 14.0).color(self.ink).opacity(if chosen { 1.0 } else { 0.0 })
        });
        let extra_trailing = self.trailing.as_ref().and_then(|f| f(option, chosen));
        let trailing = match (extra_trailing, check) {
            (Some(extra), Some(check)) => Some(row().gap(6.0).center_y().child(extra).child(check)),
            (Some(extra), None) => Some(extra),
            (None, Some(check)) => Some(check),
            (None, None) => None,
        };
        if let Some(trailing) = trailing {
            item = item.trailing(trailing);
        }
        Cow::Owned(item)
    }
}

struct ComboboxHandlers<S> {
    access: Access<S>,
    choose: Option<Choose<S>>,
    search_change: Option<SearchChange<S>>,
}

impl<S: 'static> ComboboxBind for ComboboxHandlers<S> {
    fn bind_trigger(&self, trigger: El, current: Option<String>, key: String) -> El {
        let access = self.access.clone();
        let search_change = self.search_change.clone();
        trigger.on_press_tx(move |s: &mut S, tx| {
            let cleared = toggle_combobox(access(s), current.as_deref(), &key, tx);
            if cleared && let Some(cb) = &search_change {
                cb(s, "", tx);
            }
        })
    }

    fn bind_popover(&self, popover: Popover) -> Popover {
        let access = self.access.clone();
        popover.on_close(move |s: &mut S| access(s).close())
    }

    fn bind_field(&self, field: TextInput, options: Rc<Vec<ComboboxOption>>, filter: FilterMode, key: String, page: usize) -> TextInput {
        let (edit_access, change_access, key_access) = (self.access.clone(), self.access.clone(), self.access.clone());
        let (change_options, change_filter, change_key) = (options.clone(), filter.clone(), key.clone());
        let (choose, search_change) = (self.choose.clone(), self.search_change.clone());
        field
            .on_edit(move |s: &mut S| &mut edit_access(s).search)
            .on_change(move |s: &mut S, tx| {
                let query = {
                    let state = change_access(s);
                    on_search_change(state, &change_options, &change_filter, &change_key, tx);
                    search_change.as_ref().map(|_| state.search.text.clone())
                };
                if let (Some(cb), Some(query)) = (&search_change, query) {
                    cb(s, &query, tx);
                }
            })
            .on_key(move |s: &mut S, ev, tx| match handle_search_key(key_access(s), &options, &filter, &key, page, ev, tx) {
                SearchKeyOutcome::Ignored => false,
                SearchKeyOutcome::Handled => true,
                SearchKeyOutcome::Choose(selected) => {
                    if let Some(choose) = &choose { choose(s, &selected, tx); }
                    true
                }
            })
    }

    fn build_list(&self, list: PopupListCore, options: Rc<Vec<ComboboxOption>>, choices: Rc<[usize]>, k: &Kit) -> El {
        let (hover_access, choose_access, choose) = (self.access.clone(), self.access.clone(), self.choose.clone());
        let handlers: PopupHandlers<S> = PopupHandlers {
            on_active: Some(Rc::new(move |s: &mut S, i| on_option_hover(hover_access(s), &options, &choices, i))),
            on_hover_change: None,
            on_choose: Some(Rc::new(move |s: &mut S, id: &str, tx: &mut Tx| {
                choose_access(s).close();
                if let Some(choose) = &choose { choose(s, id, tx); }
            })),
            on_close: None,
        };
        list.build_list(k, &handlers)
    }
}

struct ComboboxCore {
    key: String,
    state: ComboboxState,
    options: Rc<Vec<ComboboxOption>>,
    filter: FilterMode,
    current: Option<String>,
    current_label: Option<String>,
    placeholder: String,
    search_placeholder: Option<String>,
    search_label: Option<String>,
    empty: String,
    width: f32,
    fill: bool,
    menu_width: MenuWidth,
    max_height: f32,
    placement: Placement,
    trigger: Option<El>,
    footer: Option<El>,
    show_check: bool,
    leading: Option<RowLeadingFn>,
    trailing: Option<RowTrailingFn>,
    render_option: Option<RowContentFn>,
    disabled: bool,
    animate_filtering: bool,
    label: Option<String>,
    surface: PopupSurface,
    modal_wheel_outside: bool,
}

impl ComboboxCore {
    fn new(key: String, state: &ComboboxState, options: &[ComboboxOption]) -> Self {
        Self {
            key,
            state: state.clone(),
            options: Rc::new(options.to_vec()),
            filter: FilterMode::BuiltIn,
            current: None,
            current_label: None,
            placeholder: String::new(),
            search_placeholder: None,
            search_label: None,
            empty: "No results".into(),
            width: 280.0,
            fill: false,
            menu_width: MenuWidth::default(),
            max_height: 192.0,
            placement: Placement::BottomStart,
            trigger: None,
            footer: None,
            show_check: true,
            leading: None,
            trailing: None,
            render_option: None,
            disabled: false,
            animate_filtering: false,
            label: None,
            surface: PopupSurface::default(),
            modal_wheel_outside: false,
        }
    }

    fn name(&self) -> String {
        self.label.clone().unwrap_or_else(|| self.placeholder.clone())
    }

    fn make_trigger(&mut self, k: &Kit, bind: &dyn ComboboxBind) -> El {
        let name = self.name();
        let selected = self.options.iter().find(|o| Some(&o.id) == self.current.as_ref());
        let trigger_label = self.current_label.as_deref().or_else(|| selected.map(|o| o.label.as_str()));
        let mut trigger = match self.trigger.take() {
            Some(trigger) => trigger,
            None => {
                let s = Select::new::<&str>(format!("{}-value", self.key), &[])
                    .current(trigger_label).placeholder(self.placeholder.clone()).label(name)
                    .appearance(SelectAppearance::Field).width(self.width).disabled(self.disabled);
                (if self.fill { s.fill() } else { s }).trigger(k)
            }
        };
        if !self.disabled {
            trigger = bind.bind_trigger(trigger, self.current.clone(), self.key.clone());
        }
        trigger
    }

    fn build_open_popover(self, k: &Kit, trigger: Option<El>, bind: &dyn ComboboxBind) -> Popover {
        let name = self.name();
        let menu_w = if self.menu_width.fixed.is_none() && self.menu_width.match_trigger {
            let value_key = trigger_key(&format!("{}-value", self.key));
            let anchor_key = trigger_key(&self.key);
            self.menu_width.resolve_fixed(Some((&value_key, &anchor_key)), self.width, 280.0)
        } else {
            self.menu_width.resolve_fixed(None, self.width, 280.0)
        };
        let mut popover = Popover::new(&self.key).label(name.clone()).placement(self.placement).padding(0.0)
            .width(menu_w)
            .open(true);
        if let Some(trigger) = trigger { popover = popover.trigger(trigger); }
        if let Some(sigma) = self.surface.backdrop_blur { popover = popover.backdrop_blur(sigma); }
        if let Some(fill) = self.surface.surface_fill { popover = popover.surface_fill(fill); }
        if self.modal_wheel_outside { popover = popover.modal_wheel_outside(true); }
        let popover = bind.bind_popover(popover);
        let choices: Rc<[usize]> = self.filter.apply(&self.options, &self.state.search.text).into();
        let active = self.state.active_index(&self.options, &choices);
        let page = page_size(self.max_height, k.popup_row_metrics().height);
        // The search field sits borderless over a divider: the open popover is its frame, and the
        // caret shows its focus.
        let search_placeholder = self.search_placeholder
            .unwrap_or_else(|| rune::labels::label(rune::Label::Search(None)));
        let search_label = self.search_label
            .filter(|l| !l.trim().is_empty())
            .unwrap_or_else(|| {
                let target = (!name.is_empty()).then_some(name.as_str());
                rune::labels::label(rune::Label::Search(target))
            });
        let mut field = TextInput::new(&self.state.search).plain().leading_icon(k.glyph.search).height(36.0)
            .width(None).placeholder(search_placeholder).label(search_label)
            .auto_complete(rune::AutoComplete::List)
            .active_descendant(active.map(|i| format!("{}-option-{}", self.key, self.options[i].id)));
        // Without it, an edit's commit is instant: the filtered rows and the height land with the text.
        if self.animate_filtering { field = field.animate_edit_layout(); }
        let field = bind.bind_field(field, self.options.clone(), self.filter, self.key.clone(), page).build(k).key("search");
        let active_pos = active.and_then(|orig| choices.iter().position(|&c| c == orig));
        let rows = ComboRows {
            options: self.options.clone(),
            choices: choices.clone(),
            current: self.current,
            check: k.glyph.check_small,
            ink: k.c.icon_base,
            show_check: self.show_check,
            leading: self.leading,
            trailing: self.trailing,
            render_option: self.render_option,
        };
        let mut list = PopupListCore::new(self.key, String::new());
        list.label = Some(name);
        list.max_height = self.max_height;
        list.rows = Some(Rc::new(rows));
        list.active = active_pos;
        list.empty = self.empty;
        let list = bind.build_list(list, self.options, choices, k);
        let results = col().key("results").w_full().padding(4.0).shrink().min_h(0.0).child(list);
        let mut body = col().w_full().shrink().min_h(0.0)
            .child(row().key("header").w_full().px(4.0).child(field))
            .child(el().key("divider").w_full().h(1.0).fill(k.c.border_weak).a11y_hidden())
            .child(results);
        if let Some(footer) = self.footer {
            body = body
                .child(el().key("footer-divider").w_full().h(1.0).fill(k.c.border_weak).a11y_hidden())
                .child(col().key("footer").w_full().child(footer));
        }
        popover.child(body)
    }

    fn build_trigger(mut self, k: &Kit, bind: &dyn ComboboxBind) -> El {
        let open = self.state.is_open() && !self.disabled;
        let trigger = self.make_trigger(k, bind);
        let anchor = anchor_trigger(trigger_key(&self.key), Some(trigger.expanded(open)));
        if self.fill { anchor.w_full().shrink() } else { anchor }
    }

    fn build_overlay(self, k: &Kit, layer: &mut Vec<El>, bind: &dyn ComboboxBind) {
        if !self.state.is_open() || self.disabled {
            return;
        }
        let _anchor = self.build_open_popover(k, None, bind).build(k, layer);
    }

    fn build(mut self, k: &Kit, layer: &mut Vec<El>, bind: &dyn ComboboxBind) -> El {
        let fill = self.fill;
        let trigger = self.make_trigger(k, bind);
        let anchor = if !self.state.is_open() || self.disabled {
            anchor_trigger(trigger_key(&self.key), Some(trigger.expanded(false)))
        } else {
            self.build_open_popover(k, Some(trigger), bind).build(k, layer)
        };
        if fill { anchor.w_full().shrink() } else { anchor }
    }
}

/// `Combobox::new("models", &s.combo, &options, |s: &mut App| &mut s.combo)`.
/// Selection is app-controlled through `current` and `on_choose`; search/open/highlight
/// state belongs to the supplied ComboboxState. Only mounted rows are laid out/shaped.
pub struct Combobox<S> {
    core: ComboboxCore,
    handlers: ComboboxHandlers<S>,
}
impl<S: 'static> Combobox<S> {
    pub fn new(key: impl Into<String>, state: &ComboboxState, options: &[ComboboxOption],
        access: impl for<'a> Fn(&'a mut S) -> &'a mut ComboboxState + 'static) -> Self {
        Self {
            core: ComboboxCore::new(key.into(), state, options),
            handlers: ComboboxHandlers { access: Rc::new(access), choose: None, search_change: None },
        }
    }
    /// The accessible name: what the choice is for ("Model"). The chosen option is read as its
    /// value; without it the placeholder names the field.
    pub fn label(mut self, text: impl Into<String>) -> Self { self.core.label = Some(text.into()); self }
    pub fn current(mut self, id: Option<&str>) -> Self { self.core.current = id.map(str::to_owned); self }
    /// Explicit label shown on the default field trigger instead of looking up [`Self::current`]
    /// inside `options`. Useful with [`Self::external_filter`] (when a query hides the chosen
    /// option) or [`Self::build_trigger`] inside a `rune::memo` subtree passed an empty slice.
    pub fn current_label(mut self, label: Option<&str>) -> Self {
        self.core.current_label = label.map(str::to_owned);
        self
    }
    pub fn placeholder(mut self, text: impl Into<String>) -> Self { self.core.placeholder = text.into(); self }
    pub fn search_placeholder(mut self, text: impl Into<String>) -> Self { self.core.search_placeholder = Some(text.into()); self }
    /// The accessible name for the popover's search input (the web's `aria-label`), for
    /// localisation or a more specific prompt than the default `"Search"` / `"Search <label>"`.
    /// Accessibility-only (not drawn); blank values fall back to the default.
    ///
    /// ```
    /// # use rune_kit::{Combobox, ComboboxOption, ComboboxState, Kit};
    /// # struct App { combo: ComboboxState }
    /// # let s = App { combo: ComboboxState::default() };
    /// # let options: [ComboboxOption; 0] = [];
    /// # let kit = Kit::neutral(true);
    /// # let mut layer = Vec::new();
    /// Combobox::new("models", &s.combo, &options, |s: &mut App| &mut s.combo)
    ///     .label("Modèle")
    ///     .search_placeholder("Rechercher des modèles…")
    ///     .search_label("Rechercher des modèles")
    ///     .build(&kit, &mut layer);
    /// ```
    pub fn search_label(mut self, text: impl Into<String>) -> Self { self.core.search_label = Some(text.into()); self }
    pub fn empty_message(mut self, text: impl Into<String>) -> Self { self.core.empty = text.into(); self }
    /// Skips the built-in subsequence filter when `true` and renders `options` in slice order as
    /// supplied by the caller (for pre-filtered, locale-folded, domain-ranked, or pinned results).
    /// Passing `false` restores the built-in filter; last call among `external_filter`,
    /// [`Self::filter`], and [`Self::filter_with`] wins.
    ///
    /// ```
    /// # use rune_kit::{Combobox, ComboboxOption, ComboboxState};
    /// # struct App { combo: ComboboxState }
    /// # let s = App { combo: ComboboxState::default() };
    /// # let prefiltered = [ComboboxOption::new("epsg:4326", "WGS 84")];
    /// let _combo = Combobox::new("crs", &s.combo, &prefiltered, |s: &mut App| &mut s.combo)
    ///     .external_filter(true);
    /// ```
    pub fn external_filter(mut self, enabled: bool) -> Self {
        self.core.filter = if enabled { FilterMode::External } else { FilterMode::BuiltIn };
        self
    }
    /// Filters `options` with a caller predicate receiving each option and the raw (unfolded)
    /// search query, preserving original slice order. Also invoked when the query is empty.
    /// Last call among [`Self::external_filter`], `filter`, and [`Self::filter_with`] wins.
    ///
    /// ```
    /// # use rune_kit::{Combobox, ComboboxOption, ComboboxState};
    /// # struct App { combo: ComboboxState }
    /// # let s = App { combo: ComboboxState::default() };
    /// # let options = [ComboboxOption::new("ist", "İstanbul")];
    /// let _combo = Combobox::new("city", &s.combo, &options, |s: &mut App| &mut s.combo)
    ///     .filter(|opt, query| query.is_empty() || opt.label.contains(query));
    /// ```
    pub fn filter(mut self, predicate: impl Fn(&ComboboxOption, &str) -> bool + 'static) -> Self {
        self.core.filter = FilterMode::Custom(Rc::new(move |options, query| {
            options.iter().enumerate().filter_map(|(i, option)| predicate(option, query).then_some(i)).collect()
        }));
        self
    }
    /// Filters and ranks `options` with a caller function receiving the full option slice and the
    /// raw search query, returning indices into `options` in display order (such as pinned rows
    /// above domain-ranked matches). Out-of-bounds and duplicate indices are ignored.
    /// Last call among [`Self::external_filter`], [`Self::filter`], and `filter_with` wins.
    pub fn filter_with(mut self, rank: impl Fn(&[ComboboxOption], &str) -> Vec<usize> + 'static) -> Self {
        self.core.filter = FilterMode::Custom(Rc::new(rank));
        self
    }
    /// Notified with the updated search query whenever the user edits the search field, and with
    /// `""` when toggling the combobox open clears a prior non-empty query.
    pub fn on_search_change(mut self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        self.handlers.search_change = Some(Rc::new(f));
        self
    }
    /// Lazy per-row custom content replacing the default `label` and `detail` text inside each
    /// mounted virtual row (`(&ComboboxOption, selected)`). `option.label` remains the option's
    /// accessible name while the returned element fills the row width and is hidden from the
    /// accessibility tree. Composes with [`Self::option_leading`], [`Self::option_trailing`], and
    /// [`Self::show_check`].
    ///
    /// ```
    /// # use rune::{row, text};
    /// # use rune_kit::{Combobox, ComboboxOption, ComboboxState};
    /// # struct App { combo: ComboboxState }
    /// # let s = App { combo: ComboboxState::default() };
    /// # let options = [ComboboxOption::new("EPSG:4326", "WGS 84")];
    /// let _combo = Combobox::new("crs", &s.combo, &options, |s: &mut App| &mut s.combo)
    ///     .render_option(|opt, _selected| {
    ///         row().gap(8.0).center_y()
    ///             .child(text(&opt.id).w(72.0))
    ///             .child(text(&opt.label).grow(1.0).truncate())
    ///     });
    /// ```
    pub fn render_option(mut self, render: impl Fn(&ComboboxOption, bool) -> El + 'static) -> Self {
        self.core.render_option = Some(Rc::new(render));
        self
    }
    /// Lazy leading element (icon, colour swatch, or visual preview such as a line-type dash
    /// sample) placed before each mounted row's label.
    pub fn option_leading(mut self, render: impl Fn(&ComboboxOption) -> Option<El> + 'static) -> Self {
        self.core.leading = Some(Rc::new(render));
        self
    }
    /// Lazy trailing element (badge, preview, or code hint) placed before each mounted row's
    /// selection checkmark (`(&ComboboxOption, selected)`).
    pub fn option_trailing(mut self, render: impl Fn(&ComboboxOption, bool) -> Option<El> + 'static) -> Self {
        self.core.trailing = Some(Rc::new(render));
        self
    }
    /// Whether each row shows the default trailing selection checkmark column (default `true`).
    /// Set to `false` when [`Self::render_option`] draws its own selection indicator or needs the
    /// full row width.
    pub fn show_check(mut self, show: bool) -> Self {
        self.core.show_check = show;
        self
    }
    /// Optional status or warning footer pinned below a hairline divider beneath the scrolling
    /// result list inside the open popover.
    ///
    /// ```
    /// # use rune::{row, text};
    /// # use rune_kit::{Combobox, ComboboxOption, ComboboxState};
    /// # struct App { combo: ComboboxState }
    /// # let s = App { combo: ComboboxState::default() };
    /// # let options: [ComboboxOption; 0] = [];
    /// let _combo = Combobox::new("crs", &s.combo, &options, |s: &mut App| &mut s.combo)
    ///     .footer(row().px(10.0).py(6.0).child(text("Showing top 50 results")));
    /// ```
    pub fn footer(mut self, footer: El) -> Self {
        self.core.footer = Some(footer);
        self
    }
    /// The popover's width, 280 by default; a custom trigger keeps its own.
    pub fn width(mut self, width: f32) -> Self { self.core.width = width; self }
    /// Makes the trigger anchor (and default field trigger) fill its parent's width instead of
    /// using [`Self::width`] (taking precedence regardless of call order), shrinking inside a
    /// horizontal row beside a label (matching [`Select::fill`]).
    pub fn fill(mut self) -> Self { self.core.fill = true; self }
    /// Explicit width in points for the open popover (clamped to `>= 0.0`; non-finite values
    /// clear it), overriding [`Self::match_trigger_width`], [`Self::menu_min_width`], and
    /// [`Self::width`] regardless of call order while leaving the trigger's own width unchanged.
    pub fn menu_width(mut self, width: f32) -> Self { self.core.menu_width = self.core.menu_width.fixed(width); self }
    /// Matches the open popover's width to the trigger's laid-out width (floored at
    /// [`Self::menu_min_width`] when set and clamped to the viewport bounds), updating when the
    /// trigger resizes. Works with both [`Self::build`] and split [`Self::build_trigger`] /
    /// [`Self::build_overlay`]; overridden by explicit [`Self::menu_width`] regardless of order.
    pub fn match_trigger_width(mut self) -> Self { self.core.menu_width = self.core.menu_width.match_trigger(); self }
    /// Minimum width floor in points for the open popover (clamped to `>= 0.0`; non-finite values
    /// clear it). Floors [`Self::match_trigger_width`] (`trigger_w.max(min_w)`) or [`Self::width`];
    /// overridden by explicit [`Self::menu_width`].
    pub fn menu_min_width(mut self, width: f32) -> Self { self.core.menu_width = self.core.menu_width.min(width); self }
    /// The tallest the result list grows, 192 by default. A window with less room below (or
    /// above) the trigger shortens it further, and it scrolls.
    pub fn max_height(mut self, height: f32) -> Self { self.core.max_height = height; self }
    pub fn placement(mut self, placement: Placement) -> Self { self.core.placement = placement; self }
    /// Blurs what the window draws behind the open popover surface ([`El::backdrop_blur`](rune::El::backdrop_blur)),
    /// overriding [`Kit::metrics`](crate::Kit::metrics)'s `popup_backdrop`. `0.0` turns blur off;
    /// negative or non-finite values clamp to `0.0`.
    pub fn backdrop_blur(mut self, sigma: f32) -> Self {
        self.core.surface = self.core.surface.backdrop_blur(sigma);
        self
    }
    /// Replaces the open popover's surface fill colour (for example a translucent tint over
    /// [`Self::backdrop_blur`]), overriding the theme fill and `Kit::metrics.popup_backdrop`.
    pub fn surface_fill(mut self, fill: Color) -> Self {
        self.core.surface = self.core.surface.surface_fill(fill);
        self
    }
    /// Replaces the default field trigger (the chosen label and a chevron) with any element;
    /// pressing it opens and closes the popover.
    pub fn trigger(mut self, trigger: El) -> Self { self.core.trigger = Some(trigger); self }
    pub fn disabled(mut self, disabled: bool) -> Self { self.core.disabled = disabled; self }
    /// Animate each keystroke's filtering: the popover springs to its new height and the
    /// rows crossfade, as [`crate::PopupList::animate_filtering`]. Off by default, so the rows and
    /// the height a keystroke changes land in the same frame.
    pub fn animate_filtering(mut self, animate: bool) -> Self { self.core.animate_filtering = animate; self }
    /// Dismisses the open combobox popover on a non-momentum wheel event outside its surface and
    /// forwards that wheel to what lies beneath (matching [`Popover::modal_wheel_outside`]).
    /// Off by default (`false`).
    pub fn modal_wheel_outside(mut self, enabled: bool) -> Self {
        self.core.modal_wheel_outside = enabled;
        self
    }
    pub fn on_choose(mut self, choose: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        self.handlers.choose = Some(Rc::new(choose)); self
    }
    /// Builds only the keyed trigger anchor (`{key}-trigger`) without mounting any overlay, for
    /// pairing with [`Self::build_overlay`] using the same `key` when the trigger sits inside a
    /// `rune::memo` subtree and overlays mount at the window root.
    pub fn build_trigger(self, k: &Kit) -> El {
        self.core.build_trigger(k, &self.handlers)
    }
    /// Pushes only the open popover's dismiss scrim and anchored surface (`{key}-content`,
    /// anchored to `{key}-trigger` with focus return) into `layer`. Does nothing while closed or
    /// disabled. Pair with [`Self::build_trigger`] using the same `key`.
    pub fn build_overlay(self, k: &Kit, layer: &mut Vec<El>) {
        self.core.build_overlay(k, layer, &self.handlers);
    }
    pub fn build(self, k: &Kit, layer: &mut Vec<El>) -> El {
        self.core.build(k, layer, &self.handlers)
    }
}

#[cfg(test)]
#[path = "combobox_tests.rs"]
mod tests;
