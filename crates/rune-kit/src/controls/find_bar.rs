//! Compact in-pane find bar pairing [`crate::TextInput`] (`InputMode::Search`) with match count
//! status (`role="status"`), Previous/Next buttons that preserve text selection
//! ([`El::keeps_text_selection`]), a Close button, an optional slot for app-specific search
//! toggles, and standard `Enter` / `Shift+Enter` / `Escape` keyboard routing.
//!
//! Designed to pair with [`crate::search::Fold`], `rune_kit::markdown::find`, and
//! [`Kit::find_highlight`] / [`Kit::find_highlight_colors`] ([`crate::FindHighlightColors`])
//! without owning search state: callers keep their own [`TextEdit`] query buffer and match
//! indices.

use std::cell::RefCell;
use std::rc::Rc;

use rune::{
    BoolHandler, ClipboardContent, Direction, EditLens, El, InputBudget, InputMode,
    InputPasteHandler, Key, KeyEvent, KeyHandler, Mods, StateAccess, TextEdit, Tx, TxHandler, el,
    row, text,
};

use crate::{ControlSize, IconButton, IconButtonVariant, Kit, State, TextInput, nonblank};

const DEFAULT_FLOATING_WIDTH: f32 = 340.0;

type EnterFn = Rc<dyn Fn(StateAccess<'_>, bool, &mut Tx) -> bool>;

#[derive(Clone, Copy, Default)]
struct ReleaseGate {
    /// `Some(true)` swallows the matching `Enter` key-up; `Some(false)` lets it propagate.
    enter: Option<bool>,
    /// `true` swallows the matching `Escape` key-up.
    escape: bool,
}

fn release_gate() -> Rc<RefCell<ReleaseGate>> {
    rune::runtime_slot(ReleaseGate::default, None)
}

fn note_enter_down(gate: &RefCell<ReleaseGate>, consumed: bool) {
    gate.borrow_mut().enter = Some(consumed);
}
fn note_escape_down(gate: &RefCell<ReleaseGate>) {
    gate.borrow_mut().escape = true;
}
fn take_enter_release(gate: &RefCell<ReleaseGate>) -> Option<bool> {
    gate.borrow_mut().enter.take()
}
fn take_escape_release(gate: &RefCell<ReleaseGate>) -> bool {
    std::mem::replace(&mut gate.borrow_mut().escape, false)
}

fn is_step_enter(ev: &KeyEvent) -> bool {
    ev.key == Key::Enter && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.logo
}

fn is_plain_escape(ev: &KeyEvent) -> bool {
    ev.key == Key::Escape && ev.mods == Mods::default()
}

/// Visual presentation of a [`FindBar`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
pub enum FindBarAppearance {
    /// Compact floating card (`c.surface_raised`, `k.radius.md`, subtle border and
    /// `k.elevation.floating` shadow) for overlay placement inside a pane. Defaults to 340 pt wide.
    #[default]
    Floating,
    /// Full-width docked toolbar strip (`c.layer_01`, bottom hairline `c.border_base`, square
    /// corners, no drop shadow) for sitting above or below a pane's content.
    Inline,
}

/// Formats the status text and whether it represents a "no matches" state.
pub(crate) fn format_status(
    query: &str,
    matches: Option<(Option<usize>, usize)>,
    status_text: Option<&str>,
) -> Option<(String, bool)> {
    if let Some(custom) = status_text {
        return (!custom.is_empty()).then(|| (custom.to_owned(), false));
    }
    let (active, total) = matches?;
    if query.is_empty() {
        return None;
    }
    if total == 0 {
        return Some((rune::labels::label(rune::Label::NoMatches), true));
    }
    let current = active.map_or(0, |i| i.saturating_add(1).min(total));
    Some((rune::labels::label(rune::Label::MatchCount(current, total)), false))
}

struct InputKeyHandlers {
    gate: Rc<RefCell<ReleaseGate>>,
    lens: Option<EditLens>,
    snapshot_composing: bool,
    user_key: Option<KeyHandler>,
    on_enter: Option<EnterFn>,
    on_step: Option<BoolHandler>,
    on_close: Option<TxHandler>,
}

impl InputKeyHandlers {
    fn handle(&self, mut s: StateAccess<'_>, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if let Some(user_key) = &self.user_key
            && user_key.call(s.reborrow(), ev, tx)
        {
            if is_step_enter(ev) {
                note_enter_down(&self.gate, true);
            } else if is_plain_escape(ev) {
                note_escape_down(&self.gate);
            }
            return true;
        }
        let composing = match &self.lens {
            Some(lens) => {
                let Some(edit) = lens.try_call(s.reborrow()) else {
                    return false;
                };
                edit.preedit().is_some()
            }
            None => self.snapshot_composing,
        };
        if composing {
            return false;
        }
        if is_step_enter(ev) {
            let forward = !ev.mods.shift;
            if let Some(on_enter) = &self.on_enter {
                let took = on_enter(s, forward, tx);
                note_enter_down(&self.gate, took);
                return took;
            }
            if let Some(on_step) = &self.on_step {
                on_step.call(s, forward, tx);
                note_enter_down(&self.gate, true);
                return true;
            }
            return false;
        }
        if is_plain_escape(ev)
            && let Some(on_close) = &self.on_close
        {
            if !tx.key_repeat() {
                on_close.call(s, tx);
            }
            note_escape_down(&self.gate);
            return true;
        }
        false
    }
}

fn handle_bar_key_up(
    gate: &RefCell<ReleaseGate>,
    s: StateAccess<'_>,
    ev: &KeyEvent,
    tx: &mut Tx,
    user_key_up: &Option<KeyHandler>,
    has_enter: bool,
    has_close: bool,
) -> bool {
    let pending_enter = if is_step_enter(ev) { take_enter_release(gate) } else { None };
    let pending_escape = is_plain_escape(ev) && take_escape_release(gate);
    if let Some(f) = user_key_up
        && f.call(s, ev, tx)
    {
        return true;
    }
    if let Some(swallow) = pending_enter {
        return swallow;
    }
    if pending_escape {
        return true;
    }
    tx.focused().is_some()
        && ((has_enter && is_step_enter(ev)) || (has_close && is_plain_escape(ev)))
}

#[derive(Default)]
struct Labels {
    status_text: Option<String>,
    label: Option<String>,
    placeholder: Option<String>,
    input_label: Option<String>,
    previous: Option<String>,
    next: Option<String>,
    close: Option<String>,
    previous_shortcut: Option<String>,
    next_shortcut: Option<String>,
    close_shortcut: Option<String>,
}

#[derive(Default)]
struct Hooks {
    lens: Option<EditLens>,
    on_change: Option<TxHandler>,
    on_step: Option<BoolHandler>,
    on_enter: Option<EnterFn>,
    on_close: Option<TxHandler>,
    on_key: Option<KeyHandler>,
    on_key_up: Option<KeyHandler>,
    on_input_paste: Option<InputPasteHandler>,
    on_blur: Option<TxHandler>,
    on_focus_change: Option<BoolHandler>,
}

fn icon_btn(
    glyph: &'static rune::Icon,
    size: ControlSize,
    label: String,
    shortcut: Option<String>,
    disabled: bool,
) -> IconButton {
    let b = IconButton::new(glyph)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(size)
        .label(label)
        .disabled(disabled);
    match shortcut {
        Some(sc) => b.shortcut(sc),
        None => b,
    }
}

/// A stateless in-pane Find bar (`role="search"`): search [`TextInput`] (`InputMode::Search`),
/// optional app-specific option toggles, polite live match readout (`role="status"`),
/// Previous/Next buttons marked [`El::keeps_text_selection`], and a Close button.
///
/// The bar is non-modal so the underlying pane stays interactive; focus restoration on `Escape`
/// or Close belongs in [`Self::on_close`].
///
/// The root element is unkeyed and its inner keys (`"query"`, `"options"`, `"status"`,
/// `"divider"`, `"prev"`, `"next"`, `"close"`) are scoped under it. Key the built element with
/// `.build(&kit).key("find")` when targeting it with `Tx::focus` (which lands on the inner query
/// input).
///
/// ```
/// # use rune::TextEdit;
/// # use rune_kit::{FindBar, FindBarAppearance, Kit};
/// # struct App { query: TextEdit, active: Option<usize>, total: usize, open: bool }
/// # let s = App { query: TextEdit::new("rust"), active: Some(0), total: 3, open: true };
/// # let kit = Kit::neutral(true);
/// let bar = FindBar::new(&s.query)
///     .appearance(FindBarAppearance::Floating)
///     .matches(s.active, s.total)
///     .on_edit(|s: &mut App| &mut s.query)
///     .on_step(|s: &mut App, forward, _| {
///         if s.total == 0 { return; }
///         let cur = s.active.unwrap_or(0);
///         s.active = Some(if forward { (cur + 1) % s.total } else { (cur + s.total - 1) % s.total });
///     })
///     .on_close(|s: &mut App, _| s.open = false)
///     .build(&kit);
/// # drop(bar);
/// ```
pub struct FindBar {
    edit: TextEdit,
    appearance: FindBarAppearance,
    width: Option<Option<f32>>,
    control_size: ControlSize,
    state: State,
    matches: Option<(Option<usize>, usize)>,
    show_search_icon: bool,
    input_key: Option<String>,
    autofocus: bool,
    max_len: Option<usize>,
    input_budget: Option<InputBudget>,
    dir: Option<Direction>,
    options: Vec<El>,
    labels: Labels,
    hooks: Hooks,
}

impl FindBar {
    /// Creates a find bar bound to a snapshot of the caller's query [`TextEdit`].
    pub fn new(edit: &TextEdit) -> FindBar {
        FindBar {
            edit: edit.clone(),
            appearance: FindBarAppearance::Floating,
            width: None,
            control_size: ControlSize::Regular,
            state: State::Rest,
            matches: None,
            show_search_icon: true,
            input_key: None,
            autofocus: false,
            max_len: None,
            input_budget: None,
            dir: None,
            options: Vec::new(),
            labels: Labels::default(),
            hooks: Hooks::default(),
        }
    }
    /// Selects [`FindBarAppearance::Floating`] (default) or [`FindBarAppearance::Inline`].
    pub fn appearance(mut self, appearance: FindBarAppearance) -> Self { self.appearance = appearance; self }
    /// Width in points; `None` fills the parent (`w_full`). Defaults to `Some(340.0)` for
    /// [`FindBarAppearance::Floating`] and `None` for [`FindBarAppearance::Inline`].
    pub fn width(mut self, width: Option<f32>) -> Self { self.width = Some(width); self }
    /// Control size for the bar's icon buttons and query input height (default [`ControlSize::Regular`]).
    pub fn control_size(mut self, size: ControlSize) -> Self { self.control_size = size; self }
    /// Reports the 0-based active match index and total match count.
    ///
    /// Empty queries hide the status readout. Non-empty queries display `Label::NoMatches`
    /// (`"No matches"`) when `total == 0`, `Label::MatchCount(i + 1, total)` (clamped to `total`)
    /// for `Some(i)`, and `Label::MatchCount(0, total)` for `None` when `total > 0`.
    /// Previous/Next buttons are disabled while `total == 0`.
    pub fn matches(mut self, active: Option<usize>, total: usize) -> Self { self.matches = Some((active, total)); self }
    /// Overrides the formatted `role="status"` readout text (empty string hides it explicitly).
    pub fn status_text(mut self, text: impl Into<String>) -> Self { self.labels.status_text = Some(text.into()); self }
    /// Accessible name for the `role="search"` landmark (defaults to `rune::Label::Search(None)`).
    pub fn label(mut self, label: impl Into<String>) -> Self { self.labels.label = Some(label.into()); self }
    /// Placeholder text inside the search input (defaults to `rune::Label::Search(None)`).
    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self { self.labels.placeholder = Some(placeholder.into()); self }
    /// Accessible name specifically for the inner search input (falls back to `label`, `placeholder`,
    /// then `rune::Label::Search(None)`).
    pub fn input_label(mut self, label: impl Into<String>) -> Self { self.labels.input_label = Some(label.into()); self }
    /// Accessible name for the Previous match button (defaults to `rune::Label::PreviousMatch`).
    pub fn previous_label(mut self, label: impl Into<String>) -> Self { self.labels.previous = Some(label.into()); self }
    /// Accessible name for the Next match button (defaults to `rune::Label::NextMatch`).
    pub fn next_label(mut self, label: impl Into<String>) -> Self { self.labels.next = Some(label.into()); self }
    /// Accessible name for the Close button (defaults to `rune::Label::Close`).
    pub fn close_label(mut self, label: impl Into<String>) -> Self { self.labels.close = Some(label.into()); self }
    /// Shortcut hint appended to the Previous button's hover tooltip (e.g. `"shift+enter"`).
    pub fn previous_shortcut(mut self, shortcut: impl Into<String>) -> Self { self.labels.previous_shortcut = Some(shortcut.into()); self }
    /// Shortcut hint appended to the Next button's hover tooltip (e.g. `"enter"`).
    pub fn next_shortcut(mut self, shortcut: impl Into<String>) -> Self { self.labels.next_shortcut = Some(shortcut.into()); self }
    /// Shortcut hint appended to the Close button's hover tooltip (e.g. `"escape"`).
    pub fn close_shortcut(mut self, shortcut: impl Into<String>) -> Self { self.labels.close_shortcut = Some(shortcut.into()); self }
    /// Whether to show the leading `k.glyph.search` icon inside the query input (default `true`).
    pub fn show_search_icon(mut self, show: bool) -> Self { self.show_search_icon = show; self }
    /// Key for the inner query [`TextInput`] wrapper (default `"query"`).
    pub fn input_key(mut self, key: impl Into<String>) -> Self { self.input_key = Some(key.into()); self }
    /// Marks the inner query input with [`TextInput::autofocus`].
    pub fn autofocus(mut self) -> Self { self.autofocus = true; self }
    /// Caps the query length in Unicode scalar values ([`TextInput::max_len`]).
    pub fn max_len(mut self, n: usize) -> Self { self.max_len = Some(n); self }
    /// Sets an explicit length budget on the query input ([`TextInput::input_budget`]).
    pub fn input_budget(mut self, budget: InputBudget) -> Self { self.input_budget = Some(budget); self }
    /// Text direction for the query input ([`TextInput::dir`]).
    pub fn dir(mut self, dir: Direction) -> Self { self.dir = Some(dir); self }
    /// Appends an app-specific control (e.g. match-case, whole-word, regex toggle) to the bar.
    pub fn option(mut self, control: El) -> Self { self.options.push(control); self }
    /// Appends multiple app-specific controls to the inline options slot.
    pub fn options(mut self, controls: impl IntoIterator<Item = El>) -> Self { self.options.extend(controls); self }
    crate::controls::state_setters!();

    /// Mutable lens to the caller's query [`TextEdit`].
    pub fn on_edit<S: 'static>(mut self, f: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static) -> Self {
        self.hooks.lens = Some(EditLens::new(f));
        self
    }
    /// Fallible [`Self::on_edit`]: returning `None` drops events and focus sync when the query
    /// [`TextEdit`] is gone.
    pub fn on_edit_opt<S: 'static>(mut self, f: impl for<'a> Fn(&'a mut S) -> Option<&'a mut TextEdit> + 'static) -> Self {
        self.hooks.lens = Some(EditLens::new_opt(f));
        self
    }
    /// Called after an edit changes the query text.
    pub fn on_change<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.hooks.on_change = Some(TxHandler::new(f));
        self
    }
    /// Called with `true` for Next (`Enter` or Next button) and `false` for Previous
    /// (`Shift+Enter` or Previous button). Consumes `Enter`/`Shift+Enter` key-down by default
    /// (skipped while IME composition `preedit()` is active).
    pub fn on_step<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.hooks.on_step = Some(BoolHandler::new(f));
        self
    }
    /// Overrides `Enter` (`true`) / `Shift+Enter` (`false`) key-down routing on the query input.
    /// Return `true` to consume (and swallow the matching `Enter` key-up) or `false` to propagate
    /// (e.g. when no match was found). Previous/Next button clicks still invoke [`Self::on_step`].
    pub fn on_enter<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) -> bool + 'static) -> Self {
        self.hooks.on_enter = Some(Rc::new(move |s, forward, tx| f(s.downcast::<S>(), forward, tx)));
        self
    }
    /// Called on the Close button press and bare `Escape` key-down inside the bar (non-repeating).
    /// The bar stays non-modal; restore focus inside this callback as appropriate for the pane.
    pub fn on_close<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.hooks.on_close = Some(TxHandler::new(f));
        self
    }
    /// Optional key-down interceptor on the query input; runs before built-in `Enter`/`Escape`.
    pub fn on_key<S: 'static>(mut self, f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        self.hooks.on_key = Some(KeyHandler::new(f));
        self
    }
    /// Optional key-up hook on the bar container; runs before matching `Enter`/`Escape` swallowing.
    pub fn on_key_up<S: 'static>(mut self, f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        self.hooks.on_key_up = Some(KeyHandler::new(f));
        self
    }
    /// Optional paste interceptor on the query input (`TextInput::on_input_paste`), e.g. to reject
    /// file pastes. Return `true` to consume or `false` for default plain-text insertion.
    pub fn on_input_paste<S: 'static>(mut self, f: impl Fn(&mut S, &ClipboardContent, &mut Tx) -> bool + 'static) -> Self {
        self.hooks.on_input_paste = Some(InputPasteHandler::new(f));
        self
    }
    /// Forwarded to [`TextInput::on_blur`] on the query input.
    pub fn on_blur<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.hooks.on_blur = Some(TxHandler::new(f));
        self
    }
    /// Forwarded to [`TextInput::on_focus_change`] on the query input.
    pub fn on_focus_change<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.hooks.on_focus_change = Some(BoolHandler::new(f));
        self
    }

    /// Builds the find bar as a single `El`.
    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let disabled = self.state == State::Disabled;
        let btn_size = k.icon_button_metrics(self.control_size).size;
        let input_height = btn_size.max(k.ty.ui_compact.line_px() + 8.0);
        let labels = self.labels;
        let hooks = self.hooks;

        let default_search = || rune::labels::label(rune::Label::Search(None));
        let bar_label = labels.label.as_deref().and_then(nonblank).unwrap_or_else(default_search);
        let placeholder = labels.placeholder.unwrap_or_else(default_search);
        let input_label = labels
            .input_label
            .as_deref()
            .and_then(nonblank)
            .or_else(|| labels.label.as_deref().and_then(nonblank))
            .or_else(|| nonblank(placeholder.as_str()))
            .unwrap_or_else(default_search);
        let resolve = |opt: Option<String>, fallback: rune::Label<'_>| {
            opt.as_deref().and_then(nonblank).unwrap_or_else(|| rune::labels::label(fallback))
        };
        let input_key = self.input_key.filter(|key| !key.is_empty()).unwrap_or_else(|| "query".to_owned());

        let status = format_status(&self.edit.text, self.matches, labels.status_text.as_deref());
        let step_disabled = disabled || matches!(self.matches, Some((_, 0)));
        let has_enter = hooks.on_enter.is_some() || hooks.on_step.is_some();
        let has_close = hooks.on_close.is_some();

        let mut field = TextInput::new(&self.edit)
            .plain()
            .input_mode(InputMode::Search)
            .width(None)
            .height(input_height)
            .placeholder(placeholder)
            .label(input_label)
            .state(self.state);
        if self.show_search_icon { field = field.leading_icon(k.glyph.search).leading_icon_size(k.text_size(14.0)); }
        if self.autofocus { field = field.autofocus(); }
        if let Some(n) = self.max_len { field = field.max_len(n); }
        if let Some(budget) = self.input_budget { field = field.input_budget(budget); }
        if let Some(dir) = self.dir { field = field.dir(dir); }

        let mut prev = icon_btn(k.glyph.chevron_up, self.control_size, resolve(labels.previous, rune::Label::PreviousMatch), labels.previous_shortcut, step_disabled);
        let mut next = icon_btn(k.glyph.chevron_down, self.control_size, resolve(labels.next, rune::Label::NextMatch), labels.next_shortcut, step_disabled);
        let mut close = icon_btn(k.glyph.close, self.control_size, resolve(labels.close, rune::Label::Close), labels.close_shortcut, disabled);

        let gate = (!disabled && (hooks.on_key.is_some() || hooks.on_key_up.is_some() || has_enter || has_close))
            .then(release_gate);
        let snapshot_composing = self.edit.preedit().is_some();
        if !disabled {
            if let Some(lens) = &hooks.lens { field = field.on_edit_lens(lens.clone()); }
            if let Some(change) = hooks.on_change { field = field.on_change_handler(change); }
            if let Some(paste) = hooks.on_input_paste { field = field.on_input_paste_handler(paste); }
            if let Some(blur) = hooks.on_blur { field = field.on_blur_handler(blur); }
            if let Some(fc) = hooks.on_focus_change { field = field.on_focus_change_handler(fc); }
            if let Some(gate) = gate.as_ref().filter(|_| hooks.on_key.is_some() || has_enter || has_close) {
                let handlers = InputKeyHandlers {
                    gate: Rc::clone(gate),
                    lens: hooks.lens,
                    snapshot_composing,
                    user_key: hooks.on_key,
                    on_enter: hooks.on_enter,
                    on_step: hooks.on_step.clone(),
                    on_close: hooks.on_close.clone(),
                };
                field = field.on_key_handler(KeyHandler::from_erased(move |s, ev, tx| {
                    handlers.handle(s, ev, tx)
                }));
            }
            if !step_disabled
                && let Some(step) = hooks.on_step
            {
                let step_prev = step.clone();
                prev = prev.on_press_handler(TxHandler::from_erased(move |s, tx| {
                    step_prev.call(s, false, tx);
                }));
                next = next.on_press_handler(TxHandler::from_erased(move |s, tx| {
                    step.call(s, true, tx);
                }));
            }
            if let Some(close_cb) = &hooks.on_close {
                close = close.on_press_handler(close_cb.clone());
            }
        }

        let mut bar = row().role("search").label(bar_label).gap(4.0).center_y();
        bar = match self.appearance {
            FindBarAppearance::Floating => {
                let b = bar.padding(4.0).radius(k.radius.md).fill(c.surface_raised);
                if k.forced.is_some() {
                    b.border(1.0, c.text_base)
                } else {
                    k.elevate(b.border(0.5, c.border_base), &k.elevation.floating)
                }
            }
            FindBarAppearance::Inline => {
                let edge = if k.forced.is_some() { c.text_base } else { c.border_base };
                bar.px(8.0).py(4.0).fill(c.layer_01).border_sides([0.0, 0.0, 1.0, 0.0], edge)
            }
        };

        let width = self.width.unwrap_or(match self.appearance {
            FindBarAppearance::Floating => Some(DEFAULT_FLOATING_WIDTH),
            FindBarAppearance::Inline => None,
        });
        bar = match width {
            Some(w) => bar.w(w.max(1.0)),
            None => bar.w_full(),
        };
        bar = bar.child(field.build(k).key(input_key).grow(1.0).shrink().min_w(0.0));

        if !self.options.is_empty() {
            let mut opts = row().key("options").gap(2.0).center_y().children(self.options);
            if disabled { opts = opts.disabled(true); }
            bar = bar.child(opts);
        }

        if let Some((status_str, no_matches)) = status {
            let status_font = k.ty.small.features("'tnum' 1");
            let status_color = if k.forced.is_some() {
                c.text_base
            } else if no_matches {
                c.danger.fg
            } else {
                c.text_muted
            };
            let status_el = row()
                .key("status")
                .role("status")
                .label(status_str.clone())
                .px(4.0)
                .center_y()
                .child(text(status_str).key("label").font(status_font).color(status_color).a11y_hidden());
            bar = bar.child(k.disabled_dim(status_el, disabled));
        }

        let divider_h = (btn_size - 8.0).clamp(10.0, 20.0);
        let divider_color = if k.forced.is_some() { c.text_base } else { c.border_base };
        bar = bar
            .child(el().key("divider").size(1.0, divider_h).mx(2.0).fill(divider_color).a11y_hidden())
            .child(prev.build(k).key("prev").keeps_text_selection().press_on_return())
            .child(next.build(k).key("next").keeps_text_selection().press_on_return())
            .child(close.build(k).key("close").press_on_return());

        if !disabled {
            // When focus is on a non-input control inside the bar (Previous/Next/Close/option
            // toggle), bare Escape closes the bar while Enter stays on the focused button.
            if let (Some(close_cb), Some(key_gate)) = (hooks.on_close, gate.clone()) {
                bar = bar.on_key_handler(KeyHandler::from_erased(move |s, ev, tx| {
                    if is_plain_escape(ev) {
                        if !tx.key_repeat() { close_cb.call(s, tx); }
                        note_escape_down(&key_gate);
                        return true;
                    }
                    false
                }));
            }
            if let Some(up_gate) = gate.filter(|_| hooks.on_key_up.is_some() || has_enter || has_close) {
                let user_key_up = hooks.on_key_up;
                bar = bar.on_key_up_handler(KeyHandler::from_erased(move |s, ev, tx| {
                    handle_bar_key_up(&up_gate, s, ev, tx, &user_key_up, has_enter, has_close)
                }));
            }
        }

        bar
    }
}

#[cfg(test)]
#[path = "find_bar_tests.rs"]
mod tests;
