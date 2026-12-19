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
    Autofill, BoolHandler, ClipboardContent, Direction, EditLens, El, InputBudget, InputMode, InputPasteHandler, Key, KeyEvent,
    KeyHandler, Mods, StateAccess, TextEdit, Tx, TxHandler, el, row, text,
};

use crate::{ButtonSkin, ControlSize, IconButton, IconButtonVariant, Kit, State, TextInput, nonblank};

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

/// Placement of [`FindBar`]'s `role="status"` match readout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
pub enum FindBarStatusPlacement {
    /// Renders the match readout as a sibling beside the query input (default), after any
    /// [`FindBar::option`] toggles and before the divider.
    #[default]
    Beside,
    /// Renders the match readout inside the query [`TextInput`]'s trailing slot, before any
    /// [`FindBar::input_trailing`] accessory.
    InsideInput,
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
    tx.focused().is_some() && ((has_enter && is_step_enter(ev)) || (has_close && is_plain_escape(ev)))
}

enum CloseSkin {
    Fixed(ButtonSkin),
    With(Box<dyn FnOnce(ButtonSkin) -> ButtonSkin>),
}

#[derive(Default)]
struct Keys {
    root: Option<String>,
    input: Option<String>,
    previous: Option<String>,
    next: Option<String>,
    close: Option<String>,
    status: Option<String>,
    options: Option<String>,
    divider: Option<String>,
}

fn resolve_key(opt: Option<String>, default: &'static str) -> String {
    opt.filter(|key| !key.is_empty()).unwrap_or_else(|| default.to_owned())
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
    previous_help: Option<String>,
    next_help: Option<String>,
    close_help: Option<String>,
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

macro_rules! find_bar_setters {
    () => {};
    ($(#[$m:meta])* [set] $f:ident($p:ident: $T:ty) => $($path:ident).+; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = $p; self }
        find_bar_setters!($($rest)*);
    };
    ($(#[$m:meta])* [flag] $f:ident => $field:ident; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self) -> Self { self.$field = true; self }
        find_bar_setters!($($rest)*);
    };
    ($(#[$m:meta])* [some] $f:ident($p:ident: $T:ty) => $($path:ident).+; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = Some($p); self }
        find_bar_setters!($($rest)*);
    };
    ($(#[$m:meta])* [some_into] $f:ident($p:ident: impl Into<String>) => $($path:ident).+; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $p: impl Into<String>) -> Self { self.$($path).+ = Some($p.into()); self }
        find_bar_setters!($($rest)*);
    };
    ($(#[$m:meta])* [val] $f:ident($($p:ident: $T:ty),+) => $field:ident = $e:expr; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $($p: $T),+) -> Self { self.$field = $e; self }
        find_bar_setters!($($rest)*);
    };
    ($(#[$m:meta])* [hook $S:ident] $f:ident($T:ty) => $field:ident = $W:ident::$ctor:ident; $($rest:tt)*) => {
        $(#[$m])* pub fn $f<$S: 'static>(mut self, f: $T) -> Self { self.hooks.$field = Some($W::$ctor(f)); self }
        find_bar_setters!($($rest)*);
    };
}

fn apply_opt<T, V>(v: V, opt: Option<T>, f: impl FnOnce(V, T) -> V) -> V {
    match opt {
        Some(x) => f(v, x),
        None => v,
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
/// # use rune_kit_core::{FindBar, FindBarAppearance, Kit};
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
    boxed_input: bool,
    status_placement: FindBarStatusPlacement,
    width: Option<Option<f32>>,
    control_size: ControlSize,
    state: State,
    matches: Option<(Option<usize>, usize)>,
    show_search_icon: bool,
    keys: Keys,
    close_variant: IconButtonVariant,
    close_skin: Option<CloseSkin>,
    autofocus: bool,
    autofill: Autofill,
    max_len: Option<usize>,
    input_budget: Option<InputBudget>,
    dir: Option<Direction>,
    drag_selection: Option<bool>,
    accepts_text_drop: Option<bool>,
    input_trailing: Option<El>,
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
            boxed_input: false,
            status_placement: FindBarStatusPlacement::Beside,
            width: None,
            control_size: ControlSize::Regular,
            state: State::Rest,
            matches: None,
            show_search_icon: true,
            keys: Keys::default(),
            close_variant: IconButtonVariant::GhostMuted,
            close_skin: None,
            autofocus: false,
            autofill: Autofill::Off,
            max_len: None,
            input_budget: None,
            dir: None,
            drag_selection: None,
            accepts_text_drop: None,
            input_trailing: None,
            options: Vec::new(),
            labels: Labels::default(),
            hooks: Hooks::default(),
        }
    }

    /// Overrides the Close [`IconButton`]'s surface [`ButtonSkin`], replacing any prior
    /// [`Self::close_skin`] or [`Self::close_skin_with`] override.
    pub fn close_skin(mut self, skin: ButtonSkin) -> Self {
        self.close_skin = Some(CloseSkin::Fixed(skin));
        self
    }

    /// Customizes the Close [`IconButton`]'s resolved variant [`ButtonSkin`] at build time,
    /// replacing any prior [`Self::close_skin`] or [`Self::close_skin_with`] override.
    pub fn close_skin_with(mut self, f: impl FnOnce(ButtonSkin) -> ButtonSkin + 'static) -> Self {
        self.close_skin = Some(CloseSkin::With(Box::new(f)));
        self
    }

    /// Appends an app-specific control (e.g. match-case, whole-word, regex toggle) to the bar.
    pub fn option(mut self, control: El) -> Self {
        self.options.push(control);
        self
    }

    /// Appends multiple app-specific controls to the inline options slot.
    pub fn options(mut self, controls: impl IntoIterator<Item = El>) -> Self {
        self.options.extend(controls);
        self
    }

    /// Overrides `Enter` (`true`) / `Shift+Enter` (`false`) key-down routing on the query input.
    /// Return `true` to consume (and swallow the matching `Enter` key-up) or `false` to propagate
    /// (e.g. when no match was found). Previous/Next button clicks still invoke [`Self::on_step`].
    pub fn on_enter<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) -> bool + 'static) -> Self {
        self.hooks.on_enter = Some(Rc::new(move |s, forward, tx| f(s.downcast::<S>(), forward, tx)));
        self
    }

    find_bar_setters! {
        /// Selects [`FindBarAppearance::Floating`] (default) or [`FindBarAppearance::Inline`].
        [set] appearance(appearance: FindBarAppearance) => appearance;
        /// Renders the query [`TextInput`] with its framed input surface instead of `.plain()`
        /// (`false` by default).
        [set] boxed_input(on: bool) => boxed_input;
        /// Places the `role="status"` match readout beside the query input
        /// ([`FindBarStatusPlacement::Beside`], default) or inside the query input's trailing slot
        /// ([`FindBarStatusPlacement::InsideInput`]).
        [set] status_placement(placement: FindBarStatusPlacement) => status_placement;
        /// Visual variant for the Close [`IconButton`] (default [`IconButtonVariant::GhostMuted`]).
        [set] close_variant(variant: IconButtonVariant) => close_variant;
        /// Width in points; `None` fills the parent (`w_full`). Defaults to `Some(340.0)` for
        /// [`FindBarAppearance::Floating`] and `None` for [`FindBarAppearance::Inline`].
        [some] width(width: Option<f32>) => width;
        /// Control size for the bar's icon buttons and query input height (default [`ControlSize::Regular`]).
        [set] control_size(size: ControlSize) => control_size;
        /// Reports the 0-based active match index and total match count.
        ///
        /// Empty queries hide the status readout. Non-empty queries display `Label::NoMatches`
        /// (`"No matches"`) when `total == 0`, `Label::MatchCount(i + 1, total)` (clamped to `total`)
        /// for `Some(i)`, and `Label::MatchCount(0, total)` for `None` when `total > 0`.
        /// Previous/Next buttons are disabled while `total == 0`.
        [val] matches(active: Option<usize>, total: usize) => matches = Some((active, total));
        /// Overrides the formatted `role="status"` readout text (empty string hides it explicitly).
        [some_into] status_text(text: impl Into<String>) => labels.status_text;
        /// Accessible name for the `role="search"` landmark (defaults to `rune::Label::Search(None)`).
        [some_into] label(label: impl Into<String>) => labels.label;
        /// Placeholder text inside the search input (defaults to `rune::Label::Search(None)`).
        [some_into] placeholder(placeholder: impl Into<String>) => labels.placeholder;
        /// Accessible name specifically for the inner search input (falls back to `label`, `placeholder`,
        /// then `rune::Label::Search(None)`).
        [some_into] input_label(label: impl Into<String>) => labels.input_label;
        /// Accessible name for the Previous match button (defaults to `rune::Label::PreviousMatch`).
        [some_into] previous_label(label: impl Into<String>) => labels.previous;
        /// Accessible name for the Next match button (defaults to `rune::Label::NextMatch`).
        [some_into] next_label(label: impl Into<String>) => labels.next;
        /// Accessible name for the Close button (defaults to `rune::Label::Close`).
        [some_into] close_label(label: impl Into<String>) => labels.close;
        /// Hover tooltip override for the Previous button (defaults to its resolved label; `""` omits without a shortcut).
        [some_into] previous_help(help: impl Into<String>) => labels.previous_help;
        /// Hover tooltip override for the Next button (defaults to its resolved label; `""` omits without a shortcut).
        [some_into] next_help(help: impl Into<String>) => labels.next_help;
        /// Hover tooltip override for the Close button (defaults to its resolved label; `""` omits without a shortcut).
        [some_into] close_help(help: impl Into<String>) => labels.close_help;
        /// Shortcut hint appended to the Previous button's hover tooltip (e.g. `"shift+enter"`).
        [some_into] previous_shortcut(shortcut: impl Into<String>) => labels.previous_shortcut;
        /// Shortcut hint appended to the Next button's hover tooltip (e.g. `"enter"`).
        [some_into] next_shortcut(shortcut: impl Into<String>) => labels.next_shortcut;
        /// Shortcut hint appended to the Close button's hover tooltip (e.g. `"escape"`).
        [some_into] close_shortcut(shortcut: impl Into<String>) => labels.close_shortcut;
        /// Whether to show the leading `k.glyph.search` icon inside the query input (default `true`).
        [set] show_search_icon(show: bool) => show_search_icon;
        /// Trailing accessory placed inside the query [`TextInput`] via [`TextInput::trailing`]
        /// (for example, a localized Clear [`IconButton`] shown while the query is non-empty).
        ///
        /// Unlike [`Self::option`], which appends controls outside the query input box alongside
        /// the match status and Previous/Next buttons, `input_trailing` sits at the trailing edge
        /// of the query input (`{input_key}/trailing`). When the bar is disabled, the control is
        /// marked [`El::disabled`] automatically.
        ///
        /// ```
        /// # use rune::{TextEdit, Tx};
        /// # use rune_kit_core::{ControlSize, FindBar, IconButton, IconButtonVariant, Kit};
        /// # struct App { query: TextEdit }
        /// # let s = App { query: TextEdit::new("rust") };
        /// # let kit = Kit::neutral(true);
        /// let mut bar = FindBar::new(&s.query).on_edit(|s: &mut App| &mut s.query);
        /// if !s.query.text.is_empty() {
        ///     bar = bar.input_trailing(
        ///         IconButton::new(kit.glyph.clear)
        ///             .variant(IconButtonVariant::GhostMuted)
        ///             .control_size(ControlSize::Regular)
        ///             .label("Clear search")
        ///             .on_press(|s: &mut App, tx: &mut Tx| {
        ///                 s.query.replace_text("");
        ///                 tx.focus("query", false);
        ///             })
        ///             .build(&kit)
        ///             .key("clear"),
        ///     );
        /// }
        /// # drop(bar.build(&kit));
        /// ```
        [some] input_trailing(control: El) => input_trailing;
        /// Optional key for the outer `role="search"` bar container (empty strings leave it unkeyed).
        [some_into] key(key: impl Into<String>) => keys.root;
        /// Key for the inner query [`TextInput`] wrapper (default `"query"`; empty falls back to default).
        [some_into] input_key(key: impl Into<String>) => keys.input;
        /// Key for the Previous match button (default `"prev"`; empty falls back to default).
        [some_into] previous_key(key: impl Into<String>) => keys.previous;
        /// Key for the Next match button (default `"next"`; empty falls back to default).
        [some_into] next_key(key: impl Into<String>) => keys.next;
        /// Key for the Close button (default `"close"`; empty falls back to default).
        [some_into] close_key(key: impl Into<String>) => keys.close;
        /// Key for the `role="status"` match readout (default `"status"`; empty falls back to default).
        [some_into] status_key(key: impl Into<String>) => keys.status;
        /// Key for the inline options container (default `"options"`; empty falls back to default).
        [some_into] options_key(key: impl Into<String>) => keys.options;
        /// Key for the vertical divider before the action buttons (default `"divider"`; empty falls back to default).
        [some_into] divider_key(key: impl Into<String>) => keys.divider;
        /// Marks the inner query input with [`TextInput::autofocus`].
        [flag] autofocus => autofocus;
        /// Browser/OS autofill hint for the query input ([`TextInput::autofill`], defaults to [`Autofill::Off`]).
        [set] autofill(hint: Autofill) => autofill;
        /// Caps the query length in Unicode scalar values ([`TextInput::max_len`]).
        [some] max_len(n: usize) => max_len;
        /// Sets an explicit length budget on the query input ([`TextInput::input_budget`]).
        [some] input_budget(budget: InputBudget) => input_budget;
        /// Text direction for the query input ([`TextInput::dir`]).
        [some] dir(dir: Direction) => dir;
        /// Whether dragging inside a non-empty selection starts a built-in text drag ([`TextInput::drag_selection`]).
        [some] drag_selection(on: bool) => drag_selection;
        /// Whether dropping plain text inserts it into the query input ([`TextInput::accepts_text_drop`]).
        [some] accepts_text_drop(on: bool) => accepts_text_drop;

        /// Mutable lens to the caller's query [`TextEdit`].
        [hook S] on_edit(impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static) => lens = EditLens::new;
        /// Fallible [`Self::on_edit`]: returning `None` drops events and focus sync when the query
        /// [`TextEdit`] is gone.
        [hook S] on_edit_opt(impl for<'a> Fn(&'a mut S) -> Option<&'a mut TextEdit> + 'static) => lens = EditLens::new_opt;
        /// Called after an edit changes the query text.
        [hook S] on_change(impl Fn(&mut S, &mut Tx) + 'static) => on_change = TxHandler::new;
        /// Called with `true` for Next (`Enter` or Next button) and `false` for Previous
        /// (`Shift+Enter` or Previous button). Consumes `Enter`/`Shift+Enter` key-down by default
        /// (skipped while IME composition `preedit()` is active).
        [hook S] on_step(impl Fn(&mut S, bool, &mut Tx) + 'static) => on_step = BoolHandler::new;
        /// Called on the Close button press and bare `Escape` key-down inside the bar (non-repeating).
        /// The bar stays non-modal; restore focus inside this callback as appropriate for the pane.
        [hook S] on_close(impl Fn(&mut S, &mut Tx) + 'static) => on_close = TxHandler::new;
        /// Optional key-down interceptor on the query input; runs before built-in `Enter`/`Escape`.
        [hook S] on_key(impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static) => on_key = KeyHandler::new;
        /// Optional key-up hook on the bar container; runs before matching `Enter`/`Escape` swallowing.
        [hook S] on_key_up(impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static) => on_key_up = KeyHandler::new;
        /// Optional paste interceptor on the query input (`TextInput::on_input_paste`), e.g. to reject
        /// file pastes. Return `true` to consume or `false` for default plain-text insertion.
        [hook S] on_input_paste(impl Fn(&mut S, &ClipboardContent, &mut Tx) -> bool + 'static) => on_input_paste = InputPasteHandler::new;
        /// Forwarded to [`TextInput::on_blur`] on the query input.
        [hook S] on_blur(impl Fn(&mut S, &mut Tx) + 'static) => on_blur = TxHandler::new;
        /// Forwarded to [`TextInput::on_focus_change`] on the query input.
        [hook S] on_focus_change(impl Fn(&mut S, bool, &mut Tx) + 'static) => on_focus_change = BoolHandler::new;
    }
    crate::controls::state_setters!();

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
        let root_key = self.keys.root.filter(|key| !key.is_empty());
        let input_key = resolve_key(self.keys.input, "query");
        let previous_key = resolve_key(self.keys.previous, "prev");
        let next_key = resolve_key(self.keys.next, "next");
        let close_key = resolve_key(self.keys.close, "close");
        let status_key = resolve_key(self.keys.status, "status");
        let options_key = resolve_key(self.keys.options, "options");
        let divider_key = resolve_key(self.keys.divider, "divider");

        let status_el = format_status(&self.edit.text, self.matches, labels.status_text.as_deref()).map(
            |(status_str, no_matches)| {
                let status_font = k.ty.small.features("'tnum' 1");
                let status_color = if k.forced.is_some() {
                    c.text_base
                } else if no_matches {
                    c.danger.fg
                } else {
                    c.text_muted
                };
                row()
                    .key(status_key)
                    .role("status")
                    .label(status_str.clone())
                    .px(4.0)
                    .center_y()
                    .child(text(status_str).key("label").font(status_font).color(status_color).a11y_hidden())
            },
        );
        let step_disabled = disabled || matches!(self.matches, Some((_, 0)));
        let has_enter = hooks.on_enter.is_some() || hooks.on_step.is_some();
        let has_close = hooks.on_close.is_some();

        let mut field = TextInput::new(&self.edit)
            .input_mode(InputMode::Search)
            .autofill(self.autofill)
            .width(None)
            .height(input_height)
            .placeholder(placeholder)
            .label(input_label)
            .state(self.state);
        if !self.boxed_input {
            field = field.plain();
        }
        if self.show_search_icon {
            field = field.leading_icon(k.glyph.search).leading_icon_size(k.text_size(14.0));
        }
        if self.autofocus {
            field = field.autofocus();
        }
        field = apply_opt(field, self.max_len, TextInput::max_len);
        field = apply_opt(field, self.input_budget, TextInput::input_budget);
        field = apply_opt(field, self.dir, TextInput::dir);
        field = apply_opt(field, self.drag_selection, TextInput::drag_selection);
        field = apply_opt(field, self.accepts_text_drop, TextInput::accepts_text_drop);
        let mut sibling_status = None;
        if let Some(status_el) = status_el {
            match self.status_placement {
                FindBarStatusPlacement::Beside => sibling_status = Some(status_el),
                // `TextInput::build` -> `field_shell` already dims the entire field including
                // `trailing`, so avoid applying a second `k.disabled_dim`.
                FindBarStatusPlacement::InsideInput => field = field.trailing_prefix(status_el),
            }
        }
        if let Some(mut trailing) = self.input_trailing {
            if disabled {
                trailing = trailing.disabled(true);
            }
            field = field.trailing(trailing);
        }

        let btn = |glyph, label: Option<String>, help: Option<String>, fallback, shortcut: Option<String>, off| {
            let resolved = resolve(label, fallback);
            let b = IconButton::new(glyph)
                .variant(IconButtonVariant::GhostMuted)
                .control_size(self.control_size)
                .disabled(off);
            // Default to passing `resolved` via `.help` so hover tooltips appear and
            // `ActionCommon::finish` promotes it to `label` without repeating it as a description.
            let b = match help {
                Some(h) if !h.is_empty() && h != resolved => b.label(resolved).help(h),
                Some(h) if h.is_empty() => b.label(resolved),
                _ => b.help(resolved),
            };
            apply_opt(b, shortcut, IconButton::shortcut)
        };
        let mut prev = btn(k.glyph.chevron_up, labels.previous, labels.previous_help, rune::Label::PreviousMatch, labels.previous_shortcut, step_disabled);
        let mut next = btn(k.glyph.chevron_down, labels.next, labels.next_help, rune::Label::NextMatch, labels.next_shortcut, step_disabled);
        let mut close = btn(k.glyph.close, labels.close, labels.close_help, rune::Label::Close, labels.close_shortcut, disabled)
            .variant(self.close_variant);
        match self.close_skin {
            Some(CloseSkin::Fixed(skin)) => close = close.skin(skin),
            Some(CloseSkin::With(f)) => close = close.skin_with(f),
            None => {}
        }

        let gate = (!disabled && (hooks.on_key.is_some() || hooks.on_key_up.is_some() || has_enter || has_close))
            .then(release_gate);
        let snapshot_composing = self.edit.preedit().is_some();
        if !disabled {
            field = apply_opt(field, hooks.lens.clone(), TextInput::on_edit_lens);
            field = apply_opt(field, hooks.on_change, TextInput::on_change_handler);
            field = apply_opt(field, hooks.on_input_paste, TextInput::on_input_paste_handler);
            field = apply_opt(field, hooks.on_blur, TextInput::on_blur_handler);
            field = apply_opt(field, hooks.on_focus_change, TextInput::on_focus_change_handler);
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
                field = field.on_key_handler(KeyHandler::from_erased(move |s, ev, tx| handlers.handle(s, ev, tx)));
            }
            if !step_disabled && let Some(step) = hooks.on_step {
                let step_prev = step.clone();
                prev = prev.on_press(TxHandler::from_erased(move |s, tx| step_prev.call(s, false, tx)));
                next = next.on_press(TxHandler::from_erased(move |s, tx| step.call(s, true, tx)));
            }
            if let Some(close_cb) = &hooks.on_close {
                close = close.on_press(close_cb.clone());
            }
        }

        let mut bar = row().role("search").label(bar_label).gap(4.0).center_y();
        if let Some(key) = root_key {
            bar = bar.key(key);
        }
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

        let default_w = match self.appearance {
            FindBarAppearance::Floating => Some(DEFAULT_FLOATING_WIDTH),
            FindBarAppearance::Inline => None,
        };
        let width = self.width.map_or(default_w, |w| crate::controls::sanitize_opt_width(w, default_w));
        bar = match width {
            Some(w) => bar.w(w),
            None => bar.w_full(),
        };
        bar = bar.child(field.build(k).key(input_key).grow(1.0).shrink().min_w(0.0));

        if !self.options.is_empty() {
            let mut opts = row().key(options_key).gap(2.0).center_y().children(self.options);
            if disabled {
                opts = opts.disabled(true);
            }
            bar = bar.child(opts);
        }

        if let Some(status_el) = sibling_status {
            bar = bar.child(k.disabled_dim(status_el, disabled));
        }

        let divider_h = (btn_size - 8.0).clamp(10.0, 20.0);
        let divider_color = if k.forced.is_some() { c.text_base } else { c.border_base };
        bar = bar
            .child(el().key(divider_key).size(1.0, divider_h).mx(2.0).fill(divider_color).a11y_hidden())
            .child(prev.build(k).key(previous_key).keeps_text_selection().press_on_return())
            .child(next.build(k).key(next_key).keeps_text_selection().press_on_return())
            .child(close.build(k).key(close_key).press_on_return());

        if !disabled {
            // When focus is on a non-input control inside the bar (Previous/Next/Close/option
            // toggle/input_trailing accessory), bare Escape closes the bar while Enter stays on
            // the focused button.
            if let (Some(close_cb), Some(key_gate)) = (hooks.on_close, gate.clone()) {
                bar = bar.on_key_handler(KeyHandler::from_erased(move |s, ev, tx| {
                    if is_plain_escape(ev) {
                        if !tx.key_repeat() {
                            close_cb.call(s, tx);
                        }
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

#[cfg(test)]
#[path = "find_bar_surface_tests.rs"]
mod surface_tests;
