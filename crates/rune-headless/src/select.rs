//! Composable headless [`Select`] primitive: pairs a caller-supplied trigger [`El`] with a
//! modal anchored listbox overlay (`role="combobox"` / `role="listbox"` / `role="option"`),
//! WAI-ARIA attributes, disabled-aware closed arrow stepping, grouped options, split
//! trigger/overlay rendering, focus return, and outside-press / Escape dismissal without any
//! default visual chrome.

use std::rc::Rc;

use rune::{El, HasPopup, Key, KeyHandler, Mods, Transition, Tx, TxHandler, col, row, text};

use crate::popover::{apply_opt, builder_setters, floating_builder_setters, tx_handler_setters};
use crate::{
    Dismiss, FloatingPlacement, Lens, ListboxItem, Placement, Popover, StrHandler, content_key,
    pin_lens, scrim_key, trigger_key,
};

/// Phase of a [`SelectState`] open/close machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SelectPhase {
    #[default]
    Closed,
    Open,
}

/// Events accepted by [`SelectState::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SelectEvent {
    /// Open the listbox if closed.
    Open,
    /// Flip between closed and open (trigger press).
    Toggle,
    /// Close the listbox (Escape, press outside, or choosing an option).
    Close,
}

/// App-owned open state for a [`Select`] (`SelectState::default()`), following
/// [`crate::ComboboxState`].
///
/// Pass a snapshot reference and a mutable lens to [`Select::open_state`] (or
/// [`Select::open_state_lens`]) so trigger presses toggle the listbox, `Escape` and outside
/// presses dismiss it, and choosing an enabled option closes it automatically before any
/// [`Select::on_choose`] callback runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SelectState {
    phase: SelectPhase,
}

impl SelectState {
    /// Creates a select state starting closed.
    pub const fn new() -> Self {
        Self {
            phase: SelectPhase::Closed,
        }
    }

    /// Creates a select state starting in `open`.
    pub const fn with_open(open: bool) -> Self {
        Self {
            phase: if open {
                SelectPhase::Open
            } else {
                SelectPhase::Closed
            },
        }
    }

    /// Returns whether the select listbox is currently open.
    pub const fn is_open(&self) -> bool {
        matches!(self.phase, SelectPhase::Open)
    }

    /// Returns the current [`SelectPhase`].
    pub const fn phase(&self) -> SelectPhase {
        self.phase
    }

    /// Transitions to [`SelectPhase::Open`].
    pub fn open(&mut self) {
        self.step(SelectEvent::Open);
    }

    /// Transitions to [`SelectPhase::Closed`].
    pub fn close(&mut self) {
        self.step(SelectEvent::Close);
    }

    /// Flips between [`SelectPhase::Closed`] and [`SelectPhase::Open`].
    pub fn toggle(&mut self) {
        self.step(SelectEvent::Toggle);
    }

    /// Advances the select state machine.
    pub fn step(&mut self, event: SelectEvent) {
        self.phase = match (self.phase, event) {
            (_, SelectEvent::Open) | (SelectPhase::Closed, SelectEvent::Toggle) => {
                SelectPhase::Open
            }
            (_, SelectEvent::Close) | (SelectPhase::Open, SelectEvent::Toggle) => {
                SelectPhase::Closed
            }
        };
    }
}

fn compose_state_tx(
    lens: Option<Lens<SelectState>>,
    user: Option<TxHandler>,
    event: SelectEvent,
) -> Option<TxHandler> {
    let Some(lens) = lens else { return user };
    Some(TxHandler::from_erased(move |mut s, tx| {
        lens(s.reborrow()).step(event);
        if let Some(cb) = &user {
            cb.call(s, tx);
        }
    }))
}

/// One option in a [`Select`] with a stable identifier distinct from its display label.
///
/// Use with [`Select::options`] when option labels can repeat or when application state stores
/// a stable value ID independently of the visible text.
///
/// ```
/// use rune_headless::{Select, SelectOption};
///
/// let options = [
///     SelectOption::new("pool-a", "Fast").detail("Pool A"),
///     SelectOption::new("pool-b", "Fast").detail("Pool B"),
/// ];
/// let _select = Select::new("storage").options(&options).current(Some("pool-b"));
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectOption {
    id: String,
    label: String,
    group: Option<String>,
    detail: Option<String>,
    disabled: bool,
}

impl SelectOption {
    /// Creates an option with a stable `id` and display `label`.
    ///
    /// `id` should be unique within a [`Select`]: each option row is keyed `{key}-option-{id}`,
    /// and [`Select::current`], [`Select::highlighted`], [`Select::step_closed`], and
    /// [`Select::on_choose`] match and report `id` while the trigger and listbox display `label`.
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            group: None,
            detail: None,
            disabled: false,
        }
    }

    builder_setters!(
        (nonblank: group, detail)
        (set(bool): disabled)
        (get_str: id => id, label => label)
        (get_opt_str: group_label => group, detail_text => detail)
        (get_copy(bool): is_disabled => disabled)
    );
}

impl From<&SelectOption> for SelectOption {
    fn from(option: &SelectOption) -> Self {
        option.clone()
    }
}

/// State passed to a [`Select::render_option`] render callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectOptionState<'a> {
    /// Zero-based index of this option in the full list.
    pub index: usize,
    /// Stable identifier of this option.
    pub id: &'a str,
    /// Display and accessible label of this option.
    pub label: &'a str,
    /// Optional section header label.
    pub group: Option<&'a str>,
    /// Resolved secondary description text (including any [`Select::details`] override).
    pub detail: Option<&'a str>,
    /// Whether this option matches [`Select::current`].
    pub selected: bool,
    /// Whether this enabled option matches [`Select::highlighted`].
    pub highlighted: bool,
    /// Whether this option is disabled.
    pub disabled: bool,
    /// Whether a group header row was emitted directly before this option.
    pub after_group_header: bool,
}

/// Standard option element key for a keyed [`Select`]: `{select_key}-option-{option_id}`.
pub fn select_option_key(select_key: &str, option_id: &str) -> String {
    [select_key, "-option-", option_id].concat()
}

/// Previous or next enabled option in `options` (`(id, disabled)` pairs) while a select is
/// closed, clamping at the first and last enabled option. When `current` is absent (or no longer
/// in `options`), `down == true` picks the first enabled option and `down == false` picks the
/// last enabled option.
pub fn step_select_option<'a>(
    options: &'a [(String, bool)],
    current: Option<&str>,
    down: bool,
) -> Option<&'a str> {
    let next = match current.and_then(|c| options.iter().position(|(id, _)| id == c)) {
        Some(i) if down => ((i + 1)..options.len()).find(|&j| !options[j].1)?,
        Some(i) => (0..i).rev().find(|&j| !options[j].1)?,
        None if down => options.iter().position(|(_, disabled)| !disabled)?,
        None => options.iter().rposition(|(_, disabled)| !disabled)?,
    };
    Some(options[next].0.as_str())
}

type RenderOptionFn = Box<dyn Fn(SelectOptionState<'_>) -> El>;
type RenderGroupFn = Box<dyn Fn(usize, &str) -> El>;
type WrapElFn = Box<dyn FnOnce(El) -> El>;

/// Composable headless select (`role="combobox"` trigger + modal anchored `role="listbox"` overlay)
/// built on [`Popover`], [`ListboxItem`], [`FloatingPlacement`], and [`Dismiss`].
///
/// Supports both combined rendering ([`Self::build`]) and split rendering
/// ([`Self::build_trigger`] + [`Self::build_overlay`]) for clipped or memoized trigger subtrees.
pub struct Select {
    key: String,
    options: Vec<SelectOption>,
    details: Vec<Option<String>>,
    current: Option<String>,
    current_label: Option<String>,
    match_current_by_id: bool,
    highlighted: Option<String>,
    label: Option<String>,
    placeholder: String,
    open: bool,
    state_lens: Option<Lens<SelectState>>,
    disabled: bool,
    step_closed: bool,
    key_repeat: bool,
    press_on_return: bool,
    autofocus: bool,
    popup_autofocus: bool,
    emit_position_in_set: bool,
    has_popup: bool,
    key_options_by_index: bool,
    emit_active_descendant: bool,
    floating: FloatingPlacement,
    modal_wheel_outside: bool,
    trigger: Option<El>,
    surface: Option<El>,
    rows_container: Option<El>,
    wrap_rows: Option<WrapElFn>,
    transition: Option<Transition>,
    wrap_anchored: Option<WrapElFn>,
    render_option: Option<RenderOptionFn>,
    render_group: Option<RenderGroupFn>,
    toggle: Option<TxHandler>,
    close: Option<TxHandler>,
    dismiss: Option<Dismiss>,
    choose: Option<StrHandler>,
}

impl Select {
    /// Creates a headless select keyed `key` (closed, enabled, `BottomStart` placement,
    /// `aria-haspopup="listbox"`, option keys `{key}-option-{id}`, and `active_descendant`
    /// enabled by default).
    #[inline]
    pub fn new(key: impl Into<String>) -> Self {
        Self::new_inner(key.into())
    }

    fn new_inner(key: String) -> Self {
        Self {
            key,
            options: Vec::new(),
            details: Vec::new(),
            current: None,
            current_label: None,
            match_current_by_id: true,
            highlighted: None,
            label: None,
            placeholder: String::new(),
            open: false,
            state_lens: None,
            disabled: false,
            step_closed: false,
            key_repeat: true,
            press_on_return: false,
            autofocus: false,
            popup_autofocus: false,
            emit_position_in_set: true,
            has_popup: true,
            key_options_by_index: false,
            emit_active_descendant: true,
            floating: FloatingPlacement::new(Placement::BottomStart),
            modal_wheel_outside: false,
            trigger: None,
            surface: None,
            rows_container: None,
            wrap_rows: None,
            transition: None,
            wrap_anchored: None,
            render_option: None,
            render_group: None,
            toggle: None,
            close: None,
            dismiss: None,
            choose: None,
        }
    }

    builder_setters!(
        (get_str: key => key, placeholder_text => placeholder)
        (get_copy(bool): is_open => open, is_disabled => disabled)
        (push_into: option, options => options: SelectOption)
    );

    /// Returns the resolved accessible name (explicit [`Self::label`] or [`Self::placeholder`]).
    pub fn accessible_name(&self) -> String {
        self.label
            .clone()
            .unwrap_or_else(|| self.placeholder.clone())
    }

    /// Resolves the trigger's display and accessibility value label: explicit
    /// [`Self::current_label`] wins, else looks up [`Self::current`] by ID in options (when
    /// [`Self::match_current_by_id`] is true) or returns [`Self::current`] directly.
    pub fn resolve_current_label(&self) -> Option<String> {
        self.current_label.clone().or_else(|| {
            let id = self.current.as_deref()?;
            if self.match_current_by_id {
                self.options
                    .iter()
                    .find(|o| o.id == id)
                    .map(|o| o.label.clone())
            } else {
                Some(id.to_owned())
            }
        })
    }

    /// Per-option secondary description overrides (in option order; `None` keeps
    /// [`SelectOption::detail`]).
    pub fn details<S: AsRef<str>>(mut self, details: &[Option<S>]) -> Self {
        self.details = details
            .iter()
            .map(|d| d.as_ref().map(|s| s.as_ref().to_owned()))
            .collect();
        self
    }

    /// Explicit display label exposed as the trigger's accessibility value instead of looking up
    /// [`Self::current`] in options (useful for out-of-list values or split memoized triggers).
    pub fn current_label(mut self, label: Option<impl Into<String>>) -> Self {
        self.current_label = label.map(Into::into);
        self
    }

    /// Controls whether the listbox overlay is mounted and `aria-expanded` is true.
    ///
    /// Clears any prior [`Self::open_state`] / [`Self::open_state_lens`] binding so the caller
    /// drives open state manually (last call between `open` and `open_state` wins).
    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self.state_lens = None;
        self
    }

    /// Binds this select's open state to an app-owned [`SelectState`] reached through `access`
    /// (matching [`crate::Combobox`]).
    pub fn open_state<S: 'static>(
        self,
        state: &SelectState,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut SelectState + 'static,
    ) -> Self {
        let lens = Rc::new(pin_lens(move |s| access(s.downcast::<S>())));
        self.open_state_lens(state, lens)
    }

    /// Like [`Self::open_state`], accepting a pre-erased [`Lens<SelectState>`] without threading
    /// `<S: 'static>` through caller signatures.
    pub fn open_state_lens(mut self, state: &SelectState, lens: Lens<SelectState>) -> Self {
        self.open = state.is_open();
        self.state_lens = Some(lens);
        self
    }

    floating_builder_setters!(trigger_floating:);
    builder_setters!(
        (opt_str: current, highlighted)
        (set(bool): match_current_by_id, disabled, step_closed, key_repeat, press_on_return, autofocus, popup_autofocus, emit_position_in_set, has_popup, key_options_by_index, emit_active_descendant, modal_wheel_outside)
        (some_into(String): label)
        (into(String): placeholder)
        (some(El): surface, rows_container)
        (some(Transition): transition)
        (some: on_toggle_handler => toggle: TxHandler, on_choose_handler => choose: StrHandler)
        (boxed:
            wrap_rows: impl FnOnce(El) -> El + 'static,
            wrap_anchored: impl FnOnce(El) -> El + 'static,
            render_option: impl Fn(SelectOptionState<'_>) -> El + 'static,
            render_group: impl Fn(usize, &str) -> El + 'static
        )
    );

    tx_handler_setters!(
        on_toggle,
        on_toggle_tx,
        on_toggle_handler,
        "Registers a trigger press callback (open or close the listbox)."
    );

    /// Supplies a custom [`Dismiss`] strategy for the open listbox.
    pub fn dismiss(mut self, dismiss: Dismiss) -> Self {
        self.dismiss = Some(dismiss);
        self.close = None;
        self
    }

    tx_handler_setters!(
        on_close,
        on_close_tx,
        on_close_handler,
        "Registers a modal close callback for outside presses and `Escape`."
    );

    /// Installs a pre-erased [`TxHandler`] for modal outside-press and `Escape` dismissal.
    pub fn on_close_handler(mut self, handler: TxHandler) -> Self {
        self.close = Some(handler);
        self.dismiss = None;
        self
    }

    /// Registers the selection callback invoked when an enabled option is chosen (via click,
    /// `Enter`/`Space` inside the open listbox, or closed arrow stepping when
    /// [`Self::step_closed`] is enabled).
    pub fn on_choose<S: 'static>(
        self,
        f: impl Fn(&mut S, &str, &mut Tx) + Clone + 'static,
    ) -> Self {
        self.on_choose_handler(Rc::new(move |s, id, tx| f(s.downcast::<S>(), id, tx)))
    }

    fn option_row_key(&self, index: usize, id: &str) -> String {
        if self.key_options_by_index {
            format!("option{index}")
        } else {
            select_option_key(&self.key, id)
        }
    }

    fn resolve_active_idx(&self) -> Option<usize> {
        let find = |t: Option<&str>| {
            t.and_then(|id| self.options.iter().position(|o| !o.disabled && o.id == id))
        };
        find(self.highlighted.as_deref())
            .or_else(|| find(self.current.as_deref()))
            .or_else(|| self.options.iter().position(|o| !o.disabled))
    }

    fn build_trigger_part(&mut self) -> El {
        let anchor_key = trigger_key(&self.key);
        let current_label = self.resolve_current_label();
        let name = self.accessible_name();
        let open = self.open && !self.disabled;
        let mut trigger = self
            .trigger
            .take()
            .unwrap_or_else(row)
            .key(anchor_key)
            .role("combobox")
            .label(name)
            .expanded(open)
            .disabled(self.disabled)
            .focusable(!self.disabled);
        apply_opt!(trigger; current_label => a11y_value);
        if self.has_popup {
            trigger = trigger
                .has_popup(HasPopup::Listbox)
                .controls(content_key(&self.key));
        }
        if !self.disabled {
            if self.press_on_return {
                trigger = trigger.press_on_return();
            }
            if self.autofocus {
                trigger = trigger.autofocus();
            }
            if let Some(toggle) =
                compose_state_tx(self.state_lens.clone(), self.toggle.take(), SelectEvent::Toggle)
            {
                let handler = if self.key_repeat {
                    toggle
                } else {
                    TxHandler::from_erased(move |s, tx| {
                        if tx.key_repeat() {
                            tx.live_only();
                            return;
                        }
                        toggle.call(s, tx);
                    })
                };
                trigger = trigger.on_press(handler);
            }
            if self.step_closed
                && !open
                && let Some(step) = self.choose.clone()
            {
                let options: Vec<(String, bool)> = self
                    .options
                    .iter()
                    .map(|opt| (opt.id.clone(), opt.disabled))
                    .collect();
                let focus_key = trigger_key(&self.key);
                let current = self.current.clone();
                let allow_repeat = self.key_repeat;
                trigger = trigger.on_key_handler(KeyHandler::from_erased(move |s, ev, tx| {
                    if ev.mods != Mods::default() || !matches!(ev.key, Key::Up | Key::Down) {
                        return false;
                    }
                    if !allow_repeat && tx.key_repeat() {
                        tx.live_only();
                        return true;
                    }
                    let Some(next) =
                        step_select_option(&options, current.as_deref(), ev.key == Key::Down)
                    else {
                        return true;
                    };
                    if current.as_deref() != Some(next) {
                        step(s, next, tx);
                        if tx.by_keys() && !tx.blur && tx.cold().is_none_or(|c| c.focus_to.is_none()) {
                            tx.focus(focus_key.clone(), true);
                        }
                    }
                    true
                }));
            }
        }
        trigger
    }

    /// Builds only the keyed trigger element (`{key}-trigger`) without mounting any overlay, for
    /// pairing with [`Self::build_overlay`] using the same `key`.
    pub fn build_trigger(mut self) -> El {
        self.build_trigger_part()
    }

    /// Pushes only the open listbox's dismiss scrim and anchored surface (`{key}-content`,
    /// anchored to `{key}-trigger` with focus return) into `layer`. Does nothing while closed or
    /// disabled.
    pub fn build_overlay(self, layer: &mut Vec<El>) {
        self.build_overlay_with(layer, std::convert::identity);
    }

    /// Like [`Self::build_overlay`], passing the built rows container through a borrowed
    /// `wrap_rows` closure (for wrapping in a scroll viewport using a borrowed theme handle).
    #[inline]
    pub fn build_overlay_with(mut self, layer: &mut Vec<El>, wrap_rows: impl FnOnce(El) -> El) {
        let Some((reveal_key, active_key, name, rows)) = self.build_overlay_rows() else {
            return;
        };
        let wrapped = wrap_rows(rows);
        self.finish_overlay(layer, reveal_key, active_key, name, wrapped);
    }

    fn build_overlay_rows(&mut self) -> Option<(Option<String>, Option<String>, String, El)> {
        if self.disabled || !self.open {
            return None;
        }
        let active_idx = self.resolve_active_idx();
        let reveal_key = active_idx.map(|idx| self.option_row_key(idx, &self.options[idx].id));
        let active_key = self
            .emit_active_descendant
            .then(|| reveal_key.clone())
            .flatten();
        let name = self.accessible_name();
        let count = self.options.len();
        let mut rows = self
            .rows_container
            .take()
            .unwrap_or_else(|| col().key("rows"));
        let mut group: Option<&str> = None;
        for (i, opt) in self.options.iter().enumerate() {
            let mut after_group_header = false;
            if opt.group.as_deref() != group {
                group = opt.group.as_deref();
                if let Some(g) = group {
                    let header = match &self.render_group {
                        Some(render) => render(i, g),
                        None => row().key(format!("group{i}")).child(text(g)),
                    };
                    rows = rows.child(header);
                    after_group_header = true;
                }
            }
            let selected = self.current.as_deref() == Some(opt.id.as_str());
            let highlighted = !opt.disabled && self.highlighted.as_deref() == Some(opt.id.as_str());
            let detail = self
                .details
                .get(i)
                .and_then(|d| d.as_deref())
                .or(opt.detail.as_deref());
            let row_key = self.option_row_key(i, &opt.id);
            let visual = match &self.render_option {
                Some(render) => render(SelectOptionState {
                    index: i,
                    id: &opt.id,
                    label: &opt.label,
                    group: opt.group.as_deref(),
                    detail,
                    selected,
                    highlighted,
                    disabled: opt.disabled,
                    after_group_header,
                }),
                None => row().child(text(opt.label.clone()).a11y_hidden()),
            };
            let is_active = active_idx == Some(i);
            let mut h_item = ListboxItem::new(&opt.id, &opt.label)
                .disabled(opt.disabled)
                .selected(selected)
                .visual(visual);
            apply_opt!(h_item; detail => description);
            let mut item = h_item
                .build_option_selected(self.emit_position_in_set.then_some((i, count)), is_active)
                .key(row_key)
                .focusable(!opt.disabled);
            if self.popup_autofocus && is_active && !opt.disabled {
                item = item.autofocus();
            }
            if !opt.disabled && (self.state_lens.is_some() || self.choose.is_some()) {
                let lens = self.state_lens.clone();
                let cb = self.choose.clone();
                let id = opt.id.clone();
                let allow_repeat = self.key_repeat;
                item = item.chain_on_press(TxHandler::from_erased(move |mut s, tx| {
                    if !allow_repeat && tx.key_repeat() {
                        tx.live_only();
                        return;
                    }
                    if let Some(lens) = &lens {
                        lens(s.reborrow()).close();
                    }
                    if let Some(cb) = &cb {
                        cb(s, &id, tx);
                    }
                }));
            }
            rows = rows.child(item);
        }

        let rows = match self.wrap_rows.take() {
            Some(w) => w(rows),
            None => rows,
        };
        Some((reveal_key, active_key, name, rows))
    }

    fn finish_overlay(
        self,
        layer: &mut Vec<El>,
        reveal_key: Option<String>,
        active_key: Option<String>,
        name: String,
        rows: El,
    ) {
        let highlight_current = self
            .resolve_active_idx()
            .is_some_and(|idx| self.current.as_deref() == Some(self.options[idx].id.as_str()));
        let mut surface = self.surface.unwrap_or_else(col).label(name).focus_group();
        apply_opt!(surface; active_key => active_descendant);
        if let Some(target_key) = reveal_key {
            let scope_key = content_key(&self.key);
            surface = surface.child(
                rune::el()
                    .key("reveal")
                    .role("none")
                    .size(0.0, 0.0)
                    .pin(Some(0.0), None, None, Some(0.0))
                    .transition(Transition::none())
                    .inert()
                    .a11y_hidden()
                    .on_mount_handler(TxHandler::any(move |tx| {
                        tx.scroll_into_view_in(scope_key.clone(), target_key.clone());
                        // `sync_modals` already recorded `Opened::PointerMenu` before `on_mount`,
                        // so visibly focusing an enabled current option highlights it immediately
                        // (and lets the first arrow move on) while closing still returns focus to
                        // the trigger without a ring.
                        if highlight_current && !tx.focus_visible() {
                            tx.focus_in(scope_key.clone(), target_key.clone(), true);
                        }
                        tx.live_only();
                    })),
            );
        }
        surface = surface.child(rows);

        let mut pop = Popover::new(&self.key)
            .open(true)
            .floating(self.floating)
            .role("listbox")
            .focus_return(true)
            .modal(true)
            .modal_wheel_outside(self.modal_wheel_outside)
            .content(surface);
        let dismiss = self.dismiss.or_else(|| {
            compose_state_tx(self.state_lens, self.close, SelectEvent::Close)
                .map(|handler| Dismiss::modal_handler(scrim_key(&self.key), handler))
        });
        apply_opt!(pop;
            dismiss => dismiss,
            self.transition => transition,
            self.wrap_anchored => wrap_anchored_boxed,
        );
        let _anchor = pop.build(layer);
    }

    /// Builds the keyed trigger in place and, while open and enabled, pushes the anchored modal
    /// listbox overlay (and any dismiss scrim) into `layer`.
    pub fn build(self, layer: &mut Vec<El>) -> El {
        self.build_with(layer, std::convert::identity)
    }

    /// Like [`Self::build`], wrapping the open listbox's rows container with a borrowed closure.
    pub fn build_with(mut self, layer: &mut Vec<El>, wrap_rows: impl FnOnce(El) -> El) -> El {
        let trigger = self.build_trigger_part();
        self.build_overlay_with(layer, wrap_rows);
        trigger
    }
}

#[cfg(test)]
#[path = "select_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "select_focus_tests.rs"]
mod focus_tests;
