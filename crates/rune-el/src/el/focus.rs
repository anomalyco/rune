//! What `El` holds for focus and keys: `FocusSpec`, kept behind `Cold` because most elements set none of it.

mod group;
mod modal;
mod ring;

pub use group::{FocusGroupAxis, FocusGroupMove};
#[doc(hidden)] pub use group::FocusGroupMoveFn;

use std::rc::Rc;

use crate::color::Color;
use crate::el::layout::el_cold_setters;
use crate::el::handlers::zst_cache::CachedHandler;
use crate::el::{BoolHandler, El, InputKeyFn, KeyHandler, Outline, PressFn,
    SetValueFn, StepFn, StepHandler, StepLimitFn, Tx, ValueHandler, WindowFocusFn};
use crate::states::downcast;

/// Per-element pointer-press focus policy (overrides [`crate::Cx::keyboard_focus_only`]).
#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub enum PressFocus {
    Default,
    KeyboardOnly,
    OnPress,
}

/// Roving [`El::focus_group`] auto-activation policy on a group or an individual item
/// ([`El::focus_follows`] / [`El::no_focus_follows`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FocusFollows {
    /// Default policy: `tab` and `radio` items auto-press on roving focus moves; other roles do
    /// not unless their group sets [`FocusFollows::Always`].
    Default,
    /// Auto-press on roving focus moves (and, on a group, keep focus synced to `focus_selected`).
    Always,
    /// Manual activation: roving focus moves never press (`tab`/`radio` included), and on an item
    /// opts it out of a `focus_follows()` group's auto-press and selection-to-focus sync.
    Never,
}

#[derive(Clone)]
#[doc(hidden)] pub struct FocusSpec {
    pub physical: Option<crate::input::physical_input::Handler>,
    /// [`crate::El::on_focus_lost`]: observes `PhysicalInput::FocusLost` without taking it.
    pub focus_lost: Option<crate::input::physical_input::FocusLostFn>,
    pub enabled: bool,
    /// `focusable(false)`: not a Tab stop even where [`crate::Cx::web_focus`] would make it one.
    pub opt_out: bool,
    /// `El::disabled(true)`: hard-disabled for focus regardless of builder order (unlike
    /// `El::aria_disabled`, which leaves focusability untouched).
    pub disabled: bool,
    /// [`crate::El::keyboard_focus_only`] / [`crate::El::focus_on_press`].
    pub press_focus: PressFocus,
    /// [`crate::El::autofocus`].
    pub autofocus: bool,
    /// [`crate::El::landmark_entry`].
    pub landmark_entry: bool,
    /// [`crate::El::tab_always`]: stay in `Tab` order even when Full Keyboard Access is off.
    pub tab_always: bool, pub claims_menu_keys: bool,
    pub order: i32,
    pub group: bool,
    /// [`crate::El::focus_group_item`]: opt out of an enclosing roving [`crate::El::focus_group`].
    pub group_opt_out: bool,
    /// [`crate::El::focus_group_axis`]: arrow-key axis override for roving [`crate::El::focus_group`].
    pub group_axis: FocusGroupAxis,
    /// [`crate::El::focus_group_wrap`]: wrap-around override for roving [`crate::El::focus_group`].
    pub group_wrap: Option<bool>,
    /// [`crate::El::on_focus_group_move`] / [`crate::El::on_focus_group_move_handler`].
    pub on_group_move: Option<FocusGroupMoveFn>,
    /// [`crate::El::directional_focus`]: unhandled arrow keys move focus geometrically among
    /// focusable descendants while keeping all controls as normal Tab stops.
    pub directional: bool,
    pub selected: bool,
    pub reveal_selected: bool,
    /// [`crate::El::virtual_selected_row`]: `Some` once set, holding the selected row's key.
    pub selected_row: Option<Option<Rc<str>>>,
    pub preserve_on_press: crate::runtime::selectable::OnPress,
    pub ring: Option<Outline>,
    /// [`crate::El::focus_ring_radius`]: explicit outer corner radius in points for this element's focus ring.
    pub ring_radius: Option<f32>,
    /// `focus_within_ring`: `ring` shows while focus is on this element or inside it, from
    /// the pointer or the keyboard.
    pub within: bool,
    /// `no_focus_ring`: no default ring on this control, and none from this element.
    pub ring_off: bool,
    /// `focus_within_flat`: no outer or inset shadows and no hover fill while focus is on this
    /// element or inside it.
    pub flat_within: bool,
    /// `focus_visible_within_ring`: the within ring shows only while the keyboard put focus there.
    pub within_keyboard: bool,
    /// [`crate::El::focus_ring_for`]: `ring` shows while the element with this key has focus.
    pub ring_for: Option<Rc<str>>,
    /// [`crate::El::focus_ring_always`]: explicit `ring` shows on pointer and programmatic focus too.
    pub ring_always: bool,
    /// [`crate::El::focus_within_ring_except`]: descendant keys excluded from showing this element's within ring.
    pub ring_except: Vec<Rc<str>>,
    /// `default_button`: Return presses it.
    pub default: bool,
    /// [`crate::El::press_on_return`] / [`crate::El::no_press_on_return`]: `Some(true)` opts into
    /// Return activation; `Some(false)` opts out even when role/context defaults accept Return.
    pub press_on_return: Option<bool>,
    /// [`crate::El::press_on_space_release`] / [`crate::El::space_activates_on_release`]:
    /// `Some(true)` activates on Space key-up; `Some(false)` forces Space-down; `None` inherits.
    pub press_on_space_release: Option<bool>,
    pub highlight: Option<Color>,
    /// `focus_fill`: painted over the element while it shows keyboard focus.
    pub fill: Option<Color>,
    /// `focus_border`: replaces the element's border colour while it shows keyboard focus.
    pub border: Option<Color>,
    /// [`crate::El::focus_follows`] / [`crate::El::no_focus_follows`].
    pub follows: FocusFollows,
    pub return_to: Option<String>,
    /// [`crate::El::press_focuses_below`].
    pub below: bool,
    /// [`crate::El::hover_passes_below`].
    pub hover_below: bool,
    /// [`crate::El::wheel_dismiss_below`].
    pub wheel_dismiss: bool,
    /// `on_set_value`: a range control's absolute value from assistive technology.
    pub set_value: Option<SetValueFn>,
    /// `on_step`: a slider's arrow and page keys.
    pub step: Option<StepFn>,
    /// `on_step_limit`: a slider's Home and End.
    pub step_limit: Option<StepLimitFn>,
    /// `on_key_up`.
    pub key_up: Option<InputKeyFn>,
    /// `El::on_key`: keys while this element or one inside it has focus.
    pub key: Option<InputKeyFn>,
    /// `El::on_key_preview`: key-down preview while this element or one inside it has focus, outermost first.
    pub key_preview: Option<InputKeyFn>,
    /// [`crate::El::caret_browsing`]: opt-in keyboard caret browsing on selectable text or a
    /// `selection_group(true)` container.
    pub caret_browsing: bool,
    /// [`crate::El::caret_on_pointer_focus`]: paint the collapsed caret on pointer focus too.
    pub caret_on_pointer_focus: bool,
    /// [`crate::El::caret_row_stops`]: opt-in per-row `Tab` / `Shift+Tab` caret stops inside a
    /// `selection_group(true).caret_browsing(true)` host, interleaved with each row's focusable
    /// controls and inline links.
    pub caret_row_stops: bool,
}

impl crate::cold::Empty for FocusSpec {
    const EMPTY: &'static Self = &FocusSpec {
        physical: None,
        focus_lost: None,
        enabled: false,
        opt_out: false,
        disabled: false,
        press_focus: PressFocus::Default,
        autofocus: false,
        landmark_entry: false,
        tab_always: false, claims_menu_keys: false,
        order: 0,
        group: false,
        group_opt_out: false,
        group_axis: FocusGroupAxis::Auto,
        group_wrap: None,
        on_group_move: None,
        directional: false,
        selected: false,
        reveal_selected: false,
        selected_row: None,
        preserve_on_press: crate::runtime::selectable::OnPress {
            focus: false,
            selection: false,
        },
        ring: None,
        ring_radius: None,
        within: false,
        ring_off: false,
        flat_within: false,
        within_keyboard: false,
        ring_for: None,
        ring_always: false,
        ring_except: Vec::new(),
        default: false,
        press_on_return: None,
        press_on_space_release: None,
        highlight: None,
        fill: None,
        border: None,
        follows: FocusFollows::Default,
        return_to: None,
        below: false,
        hover_below: false,
        wheel_dismiss: false,
        set_value: None,
        step: None,
        step_limit: None,
        key_up: None,
        key: None,
        key_preview: None,
        caret_browsing: false,
        caret_on_pointer_focus: false,
        caret_row_stops: false,
    };

    const RECYCLES: bool = true;
    #[inline] fn alloc_cold_rc() -> Rc<Self> { alloc_focus_spec_rc() }
    #[inline] fn recycle_cold_rc(rc: Rc<Self>) { recycle_focus_spec_rc(rc); }
    #[inline(never)]
    fn drop_cold_rc(rc: Rc<Self>) { if Rc::strong_count(&rc) == 1 && Rc::weak_count(&rc) == 0 { Self::recycle_cold_rc(rc); } }

    #[cold]
    #[inline(never)]
    fn make_mut_slow(rc: &mut Rc<Self>) -> &mut Self {
        Rc::make_mut(rc)
    }
}

#[derive(Clone)]
#[doc(hidden)] pub struct ModalSpec {
    pub dismiss: Option<PressFn>,
    pub outside: bool, pub escape: bool,
    pub wheel_outside: bool, pub wheel_through: bool,
    pub primary_repost: bool,
    pub secondary_repost: Option<bool>,
    pub scope: Option<String>, pub accessories: Vec<String>,
}

struct OnKey;
struct OnKeyAny;
struct OnKeyPreview;
struct OnFocusChange;
struct OnFocusChangeAny;
struct OnFocusWithinChange;
struct OnFocusWithinChangeAny;
struct OnStepLimit;
struct OnSetValue;

#[inline] fn cached_key<Tag: 'static, S: 'static, F: Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static>(f: F) -> InputKeyFn {
    <InputKeyFn as CachedHandler>::get_or_init::<Tag, S, F>(f, |f| -> InputKeyFn { Rc::new(move |s, key, tx| f(downcast::<S>(s), key, tx)) })
}

#[inline] fn cached_key_any<Tag: 'static, F: Fn(&crate::KeyEvent, &mut Tx) -> bool + 'static>(f: F) -> InputKeyFn {
    <InputKeyFn as CachedHandler>::get_or_init::<Tag, (), F>(f, |f| -> InputKeyFn { Rc::new(move |_, key, tx| f(key, tx)) })
}
#[inline] fn cached_bool<Tag: 'static, S: 'static, F: Fn(&mut S, bool, &mut Tx) + 'static>(f: F) -> WindowFocusFn {
    <WindowFocusFn as CachedHandler>::get_or_init::<Tag, S, F>(f, |f| -> WindowFocusFn { Rc::new(move |s, v, tx| f(downcast::<S>(s), v, tx)) })
}
#[inline] fn cached_bool_any<Tag: 'static, F: Fn(bool, &mut Tx) + 'static>(f: F) -> WindowFocusFn {
    <WindowFocusFn as CachedHandler>::get_or_init::<Tag, (), F>(f, |f| -> WindowFocusFn { Rc::new(move |_, v, tx| f(v, tx)) })
}
#[inline] fn cached_set_value<Tag: 'static, S: 'static, F: Fn(&mut S, f64, &mut Tx) + 'static>(f: F) -> SetValueFn {
    <SetValueFn as CachedHandler>::get_or_init::<Tag, S, F>(f, |f| -> SetValueFn { Rc::new(move |s, v, tx| f(downcast::<S>(s), v, tx)) })
}

impl El {
    // Generic key, focus, and value setters delegate through inline-never sinks.
        /// Keys while this element, or a control inside it, has focus: `f` sees each key before
        /// focus navigation (arrows in a group, Return and Space presses), the default button and
        /// the window's `on_key`, and returns true to consume it. Keys typed into a focused text
        /// field stay the field's. Nested handlers run innermost first.
        ///
        /// With `focusable(true)`, this is a control that owns its keyboard, like a virtualised
        /// list whose rows aren't all built: it keeps focus while its rows scroll in and out, and a
        /// click anywhere inside it focuses it (an NSTableView).
    #[inline] pub fn on_key<S: 'static>(self, f: impl Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static) -> Self { self.on_key_handler(KeyHandler(cached_key::<OnKey, S, _>(f))) }
        /// [`El::on_key`] for a component that doesn't read the app's state, so it works in any app.
        ///
        /// Runs while this element or a descendant has focus (skipped while a text field has focus),
        /// innermost first, before focus navigation, the default button and the window's `on_key`.
        /// Return `true` to consume the key, or `false` to let ancestor handlers and focus
        /// navigation handle it. With `focusable(true)`, a click anywhere inside it focuses it, just
        /// as [`El::on_key`] does.
        ///
        /// ```
        /// use rune::{El, Key, KeyEvent, Live, Tx, el};
        ///
        /// let step = Live::new(0.0_f32);
        /// let s = step.clone();
        /// let _control: El = el()
        ///     .focusable(true)
        ///     .on_key_any(move |ev: &KeyEvent, tx: &mut Tx| match ev.key {
        ///         Key::Right => { s.set((s.get() + 1.0).min(3.0)); tx.live_only(); true }
        ///         Key::Left => { s.set((s.get() - 1.0).max(0.0)); tx.live_only(); true }
        ///         _ => false,
        ///     });
        /// ```
    #[inline] pub fn on_key_any(self, f: impl Fn(&crate::KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        self.set_on_key_any_inner(cached_key_any::<OnKeyAny, _>(f)) }
        /// Preview key-down events while this element, or a control inside it (including a focused
        /// text field), has focus: `f` runs outermost first from the root down to the focused element
        /// (DOM capture-phase `keydown` / WPF `PreviewKeyDown`), after the IME composition guard
        /// and before bubbling [`El::on_key`], default buttons, `on_input_key`, focus navigation
        /// and text editing. Return `true` to consume the key so no inner preview or focused handler
        /// sees it.
        ///
        /// Never runs on key-up, stops at an active modal or inert boundary so modals block previews
        /// behind them, and does not make this element focusable, click-focusable or a Tab stop.
        ///
        /// ```
        /// use rune::{El, Key, KeyEvent, Tx, col, el};
        ///
        /// struct App { tooltip_open: bool }
        /// let _wrap: El = col()
        ///     .on_key_preview(|s: &mut App, ev: &KeyEvent, tx: &mut Tx| {
        ///         if ev.key == Key::Escape && !tx.key_repeat() && s.tooltip_open {
        ///             s.tooltip_open = false;
        ///             return true;
        ///         }
        ///         false
        ///     })
        ///     .child(el().focusable(true));
        /// ```
    #[inline] pub fn on_key_preview<S: 'static>(self, f: impl Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static) -> Self { self.on_key_preview_handler(KeyHandler(cached_key::<OnKeyPreview, S, _>(f))) } el_cold_setters! {
        /// Reachable via Tab, modal initial focus, [`Tx::focus`](crate::Tx::focus) and assistive
        /// technology (`Focus`), while pointer clicks run `on_press` without focusing this element
        /// (as AppKit's `NSButton` and Safari's buttons do).
        ///
        /// For focus, a click on this element acts like a click on plain content: it blurs a focused
        /// control or focuses a qualifying ancestor (`on_key` or focusable scroll region), unless
        /// [`El::preserve_focus_on_press`] is also set.
        ///
        /// ```
        /// use rune::{El, el};
        ///
        /// struct App { runs: usize }
        /// let _btn: El = el()
        ///     .role("button")
        ///     .label("Run")
        ///     .focusable(true)
        ///     .keyboard_focus_only()
        ///     .on_press(|s: &mut App| s.runs += 1);
        /// ```
        [focus(press_focus)] keyboard_focus_only() => PressFocus::KeyboardOnly;
        /// Take pointer-press focus even under [`Cx::keyboard_focus_only`](crate::Cx::keyboard_focus_only)
        /// (or overriding an earlier [`El::keyboard_focus_only`]). Has no effect on an unfocusable
        /// element or in a window without `Cx::keyboard_focus_only`.
        [focus(press_focus)] focus_on_press() => PressFocus::OnPress;
        /// Positive overrides precede document order (0); negative values skip Tab only.
        [focus_default(order, 0)] tab_index(order: i32);
        /// Keep this control in the `Tab` / `Shift+Tab` order even when system Full Keyboard Access
        /// is off and [`App::tab_visits_controls`](crate::App::tab_visits_controls) is `false`.
        ///
        /// On macOS with Keyboard navigation off, `Tab` visits only text fields, caret-browsing text,
        /// list groups (`listbox`, `list`, `tree`, `grid`), and controls with [`El::on_key`]. Set this
        /// to opt an individual focusable control (such as an [`El::press_on_return`] action) into
        /// that restricted ring without turning on `App::tab_visits_controls(true)` window-wide or
        /// attaching a dummy `on_key` handler. On a [`El::focus_group`] container, admits the group's
        /// active Tab stop item as list groups do.
        ///
        /// Does not make an element focusable on its own, alter pointer-press focus or accessibility
        /// roles, or bypass [`El::disabled`], [`El::focusable(false)`](Self::focusable),
        /// [`El::tab_index(-1)`](Self::tab_index), [`El::inert`], or modal/key-layer boundaries.
        /// Passing `false` clears an earlier `tab_always(true)`.
        ///
        /// ```
        /// use rune::{El, el};
        ///
        /// struct App { refreshes: usize }
        /// let _btn: El = el()
        ///     .role("button")
        ///     .label("Refresh")
        ///     .focusable(true)
        ///     .press_on_return()
        ///     .tab_always(true)
        ///     .on_press(|s: &mut App| s.refreshes += 1);
        /// ```
        [focus_bool(tab_always)] tab_always(enabled: bool);
        /// Gives each selectable message/row inside a [`El::selection_group`] with
        /// [`El::caret_browsing`] its own `Tab` / `Shift+Tab` caret stop while keeping keyboard focus
        /// on the group host and preserving cross-row `Shift`-arrow / `Home` / `End` / `PageUp` /
        /// `PageDown` selection and copy (including `virtual_document_copy`).
        ///
        /// - `Tab` and `Shift+Tab` are focus traversal only: when a selection is active, `Tab`
        ///   collapses to its trailing edge before moving forward and `Shift+Tab` collapses to its
        ///   leading edge before moving backward.
        /// - Focusable controls and inline links inside a mounted row are interleaved immediately after
        ///   that row's caret stop in document order (and visited in reverse on `Shift+Tab`).
        /// - Inside `virtual_rows` / `virtualize` lists, unmounted rows are scrolled in and mounted on
        ///   demand, and non-selectable rows without focusable controls are skipped.
        /// - Publishes the landed row's caret via AccessKit `TextSelection` (offset 0 on the row's
        ///   first text run) and sets `active_descendant` on the host when no explicit
        ///   [`El::active_descendant`] is set (plus the web accessibility focus proxy mirror).
        ///
        /// Off (`false`) by default so single-stop `caret_browsing(true)` documents stay unchanged.
        ///
        /// ```
        /// use rune::{El, col, text};
        ///
        /// let _transcript: El = col()
        ///     .selection_group(true)
        ///     .caret_browsing(true)
        ///     .caret_row_stops(true)
        ///     .child(text("First message").selectable(true))
        ///     .child(text("Second message").selectable(true));
        /// ```
        [focus_bool(caret_row_stops)] caret_row_stops(on: bool);
        /// Arrow keys rove among focusable descendants; Tab visits only the current/selected item.
        /// Groups with role `menu`, `listbox`, `list` or `tree` move on Up and Down only; other
        /// groups (segments, tabs, radios, toolbars) move on Left and Right as well. Home and End
        /// jump to the ends. `list`, `tree` and `grid` stop at their ends, as NSTableView does;
        /// menus, popups and segments wrap.
        ///
        /// When wrapping a virtual list ([`El::virtual_rows`], [`El::virtual_cols`],
        /// [`El::virtual_grid`], or [`El::virtualize`]), arrows, `Home`, `End`, `PageUp` /
        /// `PageDown` (on `menu` and `listbox`), and type-select (with [`El::virtual_row_labels`])
        /// navigate across the full logical row range, scrolling unmounted target rows into view
        /// and transferring focus once mounted.
        [focus(group)] focus_group() => true;
        /// Opt-in 2D directional arrow focus navigation by laid-out geometry (as GTK 4's
        /// `gtk_widget_child_focus` and CSS Spatial Navigation do).
        ///
        /// Unlike [`El::focus_group`], every focusable descendant stays a normal `Tab` / `Shift+Tab`
        /// stop. Unhandled `Up`, `Down`, `Left` and `Right` keys (those not consumed by a focused
        /// text field, slider, caret-browsing text, inner `focus_group`, combobox, or `on_key`
        /// handler) move focus to the nearest reachable focusable control in that direction inside
        /// this scope, preferring candidates overlapping along the perpendicular band and staying put
        /// without wrapping when no candidate exists in that direction.
        ///
        /// When nothing currently has focus, an unhandled unmodified arrow key enters the nearest
        /// reachable `directional_focus` scope (preferring an `El::autofocus` descendant, else the
        /// first focusable descendant on `Down`/`Right` or the last on `Up`/`Left`), enabling
        /// cold-launch D-pad and TV remote navigation. Pair with
        /// [`Cx::press_on_return`](crate::Cx::press_on_return) or [`El::press_on_return`] so remote
        /// Select / `Enter` activates focused controls.
        ///
        /// Nested `directional_focus` containers search the innermost scope first and fall through to
        /// an enclosing `directional_focus` container at an edge, stopping at modal and inert
        /// boundaries.
        ///
        /// ```
        /// use rune::{El, col, el, row};
        ///
        /// let _dialog: El = col()
        ///     .role("dialog")
        ///     .label("Confirm")
        ///     .directional_focus()
        ///     .child(row().child(el().size(80.0, 32.0).focusable(true)).child(el().size(80.0, 32.0).focusable(true)))
        ///     .child(row().child(el().size(80.0, 32.0).focusable(true)).child(el().size(80.0, 32.0).focusable(true)));
        /// ```
        [focus(directional)] directional_focus() => true;
        [focus_bool(selected)] focus_selected(selected: bool);
        /// On an [`El::virtualize`] stack with eager child rows, reveal its [`El::focus_selected`]
        /// child row when the selected key changes, even while another control owns keyboard focus.
        /// Frames dispatching `on_hover` do not scroll, so hover-driven selection does not move the
        /// row under the pointer. Off by default; useful for short lists such as suggestions
        /// controlled by an outside text field.
        ///
        /// Only inspects eager child rows of [`El::virtualize`]: an [`El::virtual_rows`] list builds
        /// only its mounted rows, so name its selected row with [`El::virtual_selected_row`]
        /// (without it, debug builds warn once per list). Or reveal rows from selection-moving
        /// handlers via [`Tx::scroll_into_view`](crate::Tx::scroll_into_view) or
        /// [`Tx::scroll_into_view_in`](crate::Tx::scroll_into_view_in) (or
        /// [`Tx::scroll_center`](crate::Tx::scroll_center) /
        /// [`Tx::scroll_key_to`](crate::Tx::scroll_key_to)).
        [focus_bool(reveal_selected)] reveal_selected(enabled: bool);
        /// On an [`El::virtual_rows`] list with [`El::reveal_selected`], the key of its selected row
        /// (the key `virtual_rows` gives it), or `None`: when it changes the list scrolls that row
        /// into view, built or not, as an eager list does its [`El::focus_selected`] row. Frames
        /// dispatching `on_hover` don't scroll, as there.
        ///
        /// ```
        /// # use rune::{GrowthSpec, ScrollSpec, col, text};
        /// # struct App { rows: Vec<String>, active: Option<usize> }
        /// # let s = App { rows: vec!["a".into()], active: Some(0) };
        /// # let _ =
        /// col().scroll(ScrollSpec { stick_bottom: false }).grow(1.0).child(
        ///     col().key("rows").growth(GrowthSpec::default())
        ///         .virtual_rows(s.rows.len(), 24.0, |s: &App, i| s.rows[i].as_str().into(), |s: &App, i| text(&s.rows[i]))
        ///         .reveal_selected(true)
        ///         .virtual_selected_row(s.active.map(|i| s.rows[i].as_str())),
        /// )
        /// # ;
        /// ```
        [el(e)] virtual_selected_row(key: Option<&str>) => if e.cold.focus.selected_row.as_ref().map(Option::as_deref) != Some(key) { e.cold_mut().focus.selected_row = Some(key.map(Rc::from)); };
        /// A press on this element or its unfocusable descendants leaves the current field
        /// focused instead of blurring it. Works on any element, not only popups: a list row, a
        /// button, a toolbar. The press still reaches `on_press` and the other handlers, and a
        /// scroll still cancels it as usual. Focusable descendants still take focus normally.
        [focus_bool(preserve_on_press.focus)] preserve_focus_on_press(enabled: bool);
        /// On a [`El::focus_group`] (or an individual roving item): arrow keys, Home, End and
        /// type-select also press the item they focus, so selection follows focus (a source list),
        /// and app-driven [`El::focus_selected`] changes move focus in that group. Radio and tab
        /// items auto-press by default unless opted out with [`El::no_focus_follows`].
        [focus(follows)] focus_follows() => FocusFollows::Always;
        /// Opt out of roving auto-activation on a [`El::focus_group`] or an individual roving item
        /// (WAI-ARIA manual activation).
        ///
        /// - On a `focus_group` container (such as a `tablist` or `radiogroup`): arrow keys, Home,
        ///   End and type-select move roving focus without calling `on_press` — including for
        ///   `tab` and `radio` items — and app-driven `focus_selected` changes do not move focus.
        ///   Focused `tab` items with `on_press` then activate on `Enter` or `Space`, matching
        ///   WAI-ARIA Tabs with Manual Activation.
        /// - On an individual item inside a `focus_group` (such as an overflow menu button inside a
        ///   [`El::focus_follows`] group, or a single `tab`/`radio` item): moving roving focus
        ///   onto this item never fires its `on_press`, and group selection sync leaves focus on
        ///   it.
        ///
        /// ```
        /// use rune::{El, el, row};
        ///
        /// struct App { active: usize }
        /// let _tabs: El = row()
        ///     .role("tablist")
        ///     .focus_group()
        ///     .no_focus_follows()
        ///     .child(el().key("a").role("tab").focusable(true).on_press(|s: &mut App| s.active = 0))
        ///     .child(el().key("b").role("tab").focusable(true).on_press(|s: &mut App| s.active = 1));
        /// ```
        [focus(follows)] no_focus_follows() => FocusFollows::Never;
        /// A menu or list row's highlight: painted while focused from the keyboard or pointer,
        /// and moving the pointer over the row focuses it, so keys and mouse share one
        /// highlight (NSMenu). Use instead of `hover` and `focus_ring`.
        [focus(highlight)] focus_highlight(color: Color) => Some(color);
        /// A fill laid over this element while it shows keyboard focus, as CSS
        /// `:focus-visible { background }` paints one: a list row that Tab reaches. Unlike
        /// [`El::focus_highlight`] the pointer neither paints it nor moves focus. A row that shows
        /// focus by its fill alone also sets [`El::no_focus_ring`].
        [focus(fill)] focus_fill(color: Color) => Some(color);
        /// Border colour painted in place of [`El::border`]'s colour while this element shows
        /// keyboard focus, as CSS `:focus-visible { border-color }` does: a switch, checkbox, radio
        /// or button whose stroke changes on keyboard focus without changing on a pointer click.
        ///
        /// Requires a non-zero border width from [`El::border`], [`El::border_sides`],
        /// [`El::border_dash`], or [`El::border_gradient`]; when border width is `0.0`, this draws
        /// nothing. Also applies to a visual child of a focused control, as [`El::focus_fill`] and
        /// [`El::focus_ring`] do.
        ///
        /// ```
        /// use rune::{Color, El, el};
        ///
        /// let _card: El = el()
        ///     .size(160.0, 40.0)
        ///     .border(1.0, Color { r: 0.5, g: 0.5, b: 0.5, a: 1.0 })
        ///     .focusable(true)
        ///     .focus_border(Color { r: 0.0, g: 0.62, b: 1.0, a: 1.0 });
        /// ```
        [focus(border)] focus_border(color: Color) => Some(color); }
        /// Called with `true` when this element gains actual focus and `false` when it loses focus,
        /// across keyboard navigation, pointer clicks, assistive technology, programmatic
        /// [`Tx::focus`](crate::Tx::focus)/[`Tx::blur`](crate::Tx::blur), text-field blur, modal
        /// autofocus/return, and removal or disabling while focused.
        ///
        /// Stays silent on window deactivation and return (use
        /// [`El::on_focus_lost`](Self::on_focus_lost) when window deactivation should also notify).
        /// Initial unfocused mounts fire nothing. Does not make the element focusable or a pointer
        /// hit target. Actual focus is kept separate from `:focus-visible`: read
        /// [`Tx::focus_visible`](crate::Tx::focus_visible) inside the callback to distinguish keyboard
        /// focus from pointer focus.
        ///
        /// ```
        /// use rune::{El, Tx, el};
        ///
        /// struct App { focused: bool, keyboard: bool }
        /// let _card: El = el()
        ///     .focusable(true)
        ///     .on_focus_change(|s: &mut App, focused, tx: &mut Tx| {
        ///         s.focused = focused;
        ///         s.keyboard = focused && tx.focus_visible();
        ///     });
        /// ```
    #[inline] pub fn on_focus_change<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self { self.on_focus_change_handler(BoolHandler(cached_bool::<OnFocusChange, S, _>(f))) }
        /// [`El::on_focus_change`] for a component that doesn't read the app's state.
        ///
        /// ```
        /// use rune::{El, Tx, el};
        ///
        /// let _card: El = el()
        ///     .focusable(true)
        ///     .on_focus_change_any(|focused, tx: &mut Tx| {
        ///         if focused { tx.live_only(); }
        ///     });
        /// ```
    #[inline] pub fn on_focus_change_any(self, f: impl Fn(bool, &mut Tx) + 'static) -> Self { self.on_focus_change_handler(BoolHandler(cached_bool_any::<OnFocusChangeAny, _>(f))) }
        /// Called with `true` when focus enters this element or any descendant and `false` when focus
        /// leaves the subtree (DOM `focusin`/`focusout` / CSS `:focus-within`), across keyboard,
        /// pointer, assistive technology, programmatic moves, text-field blur, modal autofocus/return,
        /// and removal of the focused subtree.
        ///
        /// Moving focus between descendants of this element fires nothing. Initial unfocused mounts
        /// fire nothing. Does not make the element focusable or a pointer hit target.
        ///
        /// ```
        /// use rune::{El, Tx, col, el};
        ///
        /// struct App { active: bool }
        /// let _pane: El = col()
        ///     .on_focus_within_change(|s: &mut App, within, _tx: &mut Tx| s.active = within)
        ///     .child(el().focusable(true));
        /// ```
    #[inline] pub fn on_focus_within_change<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self { self.on_focus_within_change_handler(BoolHandler(cached_bool::<OnFocusWithinChange, S, _>(f))) }
        /// [`El::on_focus_within_change`] for a component that doesn't read the app's state.
        ///
        /// ```
        /// use rune::{El, Tx, col, el};
        ///
        /// let _pane: El = col()
        ///     .on_focus_within_change_any(|within, tx: &mut Tx| {
        ///         if !within { tx.live_only(); }
        ///     })
        ///     .child(el().focusable(true));
        /// ```
    #[inline] pub fn on_focus_within_change_any(self, f: impl Fn(bool, &mut Tx) + 'static) -> Self { self.on_focus_within_change_handler(BoolHandler(cached_bool_any::<OnFocusWithinChangeAny, _>(f))) } el_cold_setters! {
        /// The window's default button, which Return presses (AppKit's `keyEquivalent = "\r"`).
        /// Return goes to it from anywhere in the window, or the open modal, unless the focused
        /// element takes Return itself: a text field with `on_submit`, a link, or a row of a
        /// `menu`, `listbox`, `list`, `tree` or `grid` group or a `focus_highlight` row, which
        /// Return presses. With several, the last one shown wins (a
        /// sheet's over its window's). It needs an `on_press`, and stays out of reach while hidden
        /// or behind a modal. A focused button presses on Space, and passes Return on to this.
        [focus(default)] default_button() => true;
        /// Return presses this element while it has focus (as Space does), without enabling
        /// [`Cx::press_on_return`](crate::Cx::press_on_return) or [`Cx::web_focus`](crate::Cx::web_focus)
        /// window-wide.
        ///
        /// Rune follows AppKit by default: Return goes to the window's [`El::default_button`], while
        /// Space presses the focused control. Set this on a focusable control with `on_press` that
        /// should also activate on Return (matching the WAI-ARIA Button pattern, GTK and Win32).
        /// While this element has focus, Return activates it ahead of any [`El::default_button`] and
        /// ignores key repeats.
        ///
        /// ```
        /// use rune::{El, el};
        ///
        /// struct App { count: usize }
        /// let _btn: El = el()
        ///     .role("button")
        ///     .label("Apply")
        ///     .focusable(true)
        ///     .press_on_return()
        ///     .on_press(|s: &mut App| s.count += 1);
        /// ```
        [focus(press_on_return)] press_on_return() => Some(true);
        /// Opt out of Return-key activation even when a role or context default would accept it
        /// (such as a manual-activation `tab`, [`Cx::press_on_return`](crate::Cx::press_on_return),
        /// or [`Cx::web_focus`](crate::Cx::web_focus)). `Space` activation is unaffected.
        [focus(press_on_return)] no_press_on_return() => Some(false);
        /// Hold press state on unmodified Space key-down and activate on Space key-up instead of
        /// Rune's default Space-down activation.
        ///
        /// While Space is held, press visuals (`press`, `press_scale`, `press_offset`) and
        /// [`El::on_pressing_change`] stay engaged; releasing Space while this control still holds
        /// focus activates it once. Key repeats are ignored, and Escape, focus change, disabling,
        /// unmounting, or losing window focus cancels without firing `on_press`.
        [focus(press_on_space_release)] press_on_space_release() => Some(true);
        /// Per-element override for [`El::press_on_space_release`] and
        /// [`Cx::press_on_space_release`](crate::Cx::press_on_space_release): `true` activates on
        /// Space key-up, `false` keeps Space-down activation even when enabled window-wide.
        [el(e)] space_activates_on_release(on: bool) => if e.cold.focus.press_on_space_release != Some(on) { e.cold_mut().focus.press_on_space_release = Some(on); }; }
        /// A slider's Home and End (see [`El::on_step`]): `f` gets `false` for Home, which goes to
        /// the minimum, and `true` for End, the maximum. Without it they scroll, as elsewhere.
    #[inline] pub fn on_step_limit<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self { self.on_step_limit_handler(BoolHandler(cached_bool::<OnStepLimit, S, _>(f))) }
        /// Sets a range control's numeric value when assistive technology invokes the numeric
        /// `SetValue` action, as a browser sets `<input type="range">` directly to the requested
        /// number.
        ///
        /// When [`El::range_value`] sets finite ordered bounds (`min <= max`), the requested value is
        /// clamped to `[min, max]` before `f` runs, so `f` receives the target and snaps it to its
        /// own grid (if any); non-finite targets and unusable range bounds are ignored. Works with or
        /// without [`El::range_step`]. When both `on_set_value` and [`El::on_step`] are set,
        /// `SetValue` calls `on_set_value` while `Increment`, `Decrement` and keyboard stepping still
        /// call `on_step`.
    #[inline] pub fn on_set_value<S: 'static>(self, f: impl Fn(&mut S, f64, &mut Tx) + 'static) -> Self { self.on_set_value_handler(ValueHandler(cached_set_value::<OnSetValue, S, _>(f))) }
        /// Return focus to this keyed trigger (or its first focusable child) when removed. With
        /// [`Cx::focus_into_popovers`](crate::Cx::focus_into_popovers) set, a non-modal dialog (role
        /// `"dialog"`, a popover's content) with it that mounts while the keyboard has focus on the
        /// trigger takes focus: its [`El::autofocus`] control, else its first focusable one.
    #[inline] pub fn focus_return(self, trigger: impl Into<String>) -> Self { self.set_focus_return_inner(trigger.into()) } el_cold_setters! {
        /// A press on this layer (the scrim under a context menu) focuses what a press there would
        /// focus without it: the focusable scroll region under the pointer, as a web page's press
        /// outside a menu focuses the `tabIndex` scroller it lands on, else nothing.
        [focus(below)] press_focuses_below() => true;
        /// Hover passes through this layer to what lies under it (the dismiss layer under a menu
        /// that isn't modal): the layer still takes its presses, and the elements under the pointer
        /// keep their hover styles, hover groups and `on_hover_change`, as a web page's elements
        /// keep `:hover` beside an open context menu, which puts nothing over them.
        [focus(hover_below)] hover_passes_below() => true;
        /// A non-momentum wheel event on this layer (a non-modal overlay's outside-press scrim) runs
        /// its [`El::on_press`] callback and, once this layer unmounts,
        /// forwards the wheel event to what lies beneath — matching [`El::modal_wheel_outside`] for
        /// non-modal popovers and popup lists without trapping focus or making the background inert.
        ///
        /// Off by default. Ignored on elements without a press handler, on zero-delta or momentum
        /// wheels, and when a higher-painted anchored overlay covers the pointer. If the dismissal
        /// callback leaves this layer mounted or opens a new modal, the reposted wheel is dropped.
        [focus_bool(wheel_dismiss)] wheel_dismiss_below(enabled: bool);
        /// The control a [`El::modal`] focuses when it opens, as HTML's `autofocus` attribute in a
        /// dialog: a Cancel button, say. On the modal itself, it focuses the modal (unless a child
        /// also sets it) on open and lost focus; otherwise the first field or Tab stop takes focus.
        [focus(autofocus)] autofocus() => true;
        /// Preferred initial control when `F6` / `Shift+F6` cycles into this element's enclosing
        /// landmark (`banner`, `navigation`, `main`, `complementary`, `form`, `search`, or a
        /// labelled `region`) with no live remembered control.
        ///
        /// Priority on `F6` / `Shift+F6` entry:
        /// 1. The last-focused live, enabled control inside that landmark.
        /// 2. The first eligible control marked with `landmark_entry` owned by that landmark (not
        ///    inside a nested landmark). On an [`El::focus_group`] container, resolves to that
        ///    group's active Tab stop (such as its [`El::focus_selected`] row).
        /// 3. The landmark's first Tab stop (fallback when no entry control is set, or when the
        ///    entry control is disabled, inert, hidden, or removed).
        ///
        /// Unlike [`El::autofocus`], this does not affect modal, popover, or directional-focus
        /// initial focus.
        ///
        /// ```
        /// use rune::{El, col, el};
        ///
        /// let _pane: El = col()
        ///     .role("main")
        ///     .child(el().role("button").label("Toolbar").focusable(true))
        ///     .child(el().role("textbox").label("Message").focusable(true).landmark_entry());
        /// ```
        [focus(landmark_entry)] landmark_entry() => true;
    }

    /// Like [`El::on_key`], but preserves any previously installed key handler on this element
    /// instead of overwriting it.
    ///
    /// Follows bubbling (innermost-first) order: when a handler is already installed, the
    /// previously installed (inner/base) handler runs first. If it returns `true`, it consumes
    /// the key and `f` does not run; if it returns `false`, any [`Tx::live_only`] or
    /// [`Tx::local_only`] set by the declined handler is cleared before `f` runs. When no handler
    /// is installed yet, behaves identically to [`El::on_key`] with zero extra `Rc` indirection.
    #[inline] pub fn chain_on_key<S: 'static>(
        self,
        f: impl Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static,
    ) -> Self {
        let handler = KeyHandler::new(f);
        self.chain_on_key_handler(handler)
    }

    /// Like [`El::on_key_preview`], but preserves any previously installed preview handler on
    /// this element instead of overwriting it.
    ///
    /// Follows capture (outermost-first) order: when a preview handler is already installed, the
    /// newly chained (outer) handler `f` runs first. If `f` returns `true`, it consumes the key
    /// and the earlier (inner) preview does not run; if `f` returns `false`, any
    /// [`Tx::live_only`] or [`Tx::local_only`] set by `f` is cleared before the earlier handler
    /// runs. When no preview handler is installed yet, behaves identically to
    /// [`El::on_key_preview`] with zero extra `Rc` indirection.
    #[inline] pub fn chain_on_key_preview<S: 'static>(
        self,
        f: impl Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.chain_on_key_preview_handler(KeyHandler::new(f))
    }

    #[inline(never)] fn set_on_key_any_inner(mut self, f: InputKeyFn) -> Self {
        self.cold_mut().focus.key = Some(f); self
    }
    #[inline(never)] fn set_focus_return_inner(mut self, trigger: String) -> Self {
        self.cold_mut().focus.return_to = Some(trigger); self
    }

    /// Like [`El::on_key_up`], but preserves any previously installed key-up handler on this
    /// element instead of overwriting it.
    ///
    /// Follows bubbling (innermost-first) order: when a handler is already installed, the
    /// previously installed (inner/base) handler runs first. If it returns `true`, it consumes
    /// the release and `f` does not run; if it returns `false`, any [`Tx::live_only`] or
    /// [`Tx::local_only`] set by the declined handler is cleared before `f` runs. When no handler
    /// is installed yet, behaves identically to [`El::on_key_up`] with zero extra `Rc` indirection.
    #[inline] pub fn chain_on_key_up<S: 'static>(
        self,
        f: impl Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static,
    ) -> Self {
        let handler = KeyHandler::new(f);
        self.chain_on_key_up_handler(handler)
    }

    /// Opt into keyboard and pointer focus. Disabled controls must set this false, which also
    /// keeps a pressable control out of the Tab order under [`Cx::web_focus`](crate::Cx::web_focus).
    pub fn focusable(mut self, enabled: bool) -> Self {
        // Recorded even on a bare element: under `Cx::web_focus` it keeps a pressable control
        // out of the Tab order.
        let focus = &*self.cold.focus;
        let next_enabled = enabled && !focus.disabled;
        let next_opt_out = !enabled || focus.disabled;
        if focus.enabled != next_enabled || focus.opt_out != next_opt_out {
            let focus = &mut self.cold_mut().focus;
            focus.enabled = next_enabled;
            focus.opt_out = next_opt_out;
        }
        self
    }

    /// Like [`El::on_focus_change`], but preserves any previously installed focus-change handler
    /// on this element instead of overwriting it.
    ///
    /// When no handler is installed yet, behaves identically to [`El::on_focus_change`] with zero
    /// extra `Rc` indirection. When a handler is already installed, runs the previously installed
    /// handler first and `f` second, reborrowing state across both layers.
    #[inline] pub fn chain_on_focus_change<S: 'static>(
        self,
        f: impl Fn(&mut S, bool, &mut Tx) + 'static,
    ) -> Self {
        let handler = BoolHandler::new(f);
        self.chain_on_focus_change_handler(handler)
    }

    /// Like [`El::on_focus_within_change`], but preserves any previously installed
    /// focus-within-change handler on this element instead of overwriting it.
    ///
    /// When no handler is installed yet, behaves identically to [`El::on_focus_within_change`]
    /// with zero extra `Rc` indirection. When a handler is already installed, runs the previously
    /// installed handler first and `f` second, reborrowing state across both layers.
    #[inline] pub fn chain_on_focus_within_change<S: 'static>(
        self,
        f: impl Fn(&mut S, bool, &mut Tx) + 'static,
    ) -> Self {
        let handler = BoolHandler::new(f);
        self.chain_on_focus_within_change_handler(handler)
    }

    /// A slider's or spin button's keyboard, as NSSlider's: while this element is focused, Left
    /// and Down call `f` with -1, Right and Up with +1, Page Down with -10 and Page Up with +10,
    /// repeating while held. On a text field, Left and Right stay with the caret while Up, Down,
    /// Page Up and Page Down step. `f` moves the value by that many of its steps and clamps it.
    /// The element becomes focusable, and its role `slider` unless it has another. Home and End
    /// go to the ends with [`El::on_step_limit`].
    #[inline] pub fn on_step<S: 'static>(self, f: impl Fn(&mut S, i32, &mut Tx) + 'static) -> Self {
        self.on_step_handler(StepHandler::new(f))
    }
}

/// Maximum recycled `Rc<FocusSpec>` allocations retained in TLS (`~368 B` payload + `16 B` `Rc`
/// header + `8 B` `Vec` slot, `<= 784 KiB` on 64-bit; drained to `0 B` on idle `rest()`).
const MAX_FOCUS_SPEC_POOL_LEN: usize = 2_048;

rune_core::tls::thread_local! {
    static FOCUS_SPEC_POOL: std::cell::RefCell<crate::el::visuals::slot::ColdRcPool<FocusSpec>> =
        const { std::cell::RefCell::new(crate::el::visuals::slot::ColdRcPool::new(&crate::el::visuals::slot::COLD_POOL_GAUGE)) };
}

fn clear_focus_spec_pool() {
    crate::el::visuals::slot::clear_cold_rc_pool(&FOCUS_SPEC_POOL);
}

fn trim_focus_spec_pool() {
    crate::el::visuals::slot::trim_cold_rc_pool(&FOCUS_SPEC_POOL);
}

#[inline]
fn alloc_focus_spec_rc() -> Rc<FocusSpec> {
    use crate::cold::Empty;
    crate::el::visuals::slot::pop_cold_rc(&FOCUS_SPEC_POOL)
        .unwrap_or_else(|| Rc::new(FocusSpec::EMPTY.clone()))
}

fn recycle_focus_spec_rc(mut rc: Rc<FocusSpec>) {
    use crate::cold::Empty;
    let Some(slot) = Rc::get_mut(&mut rc) else { return };
    // Reset strictly outside any TLS borrow so dropped handler closures/strings never re-enter.
    *slot = FocusSpec::EMPTY.clone();
    crate::el::visuals::slot::park_cold_rc(
        &FOCUS_SPEC_POOL,
        rc,
        MAX_FOCUS_SPEC_POOL_LEN,
        clear_focus_spec_pool,
        trim_focus_spec_pool,
    );
}

#[cfg(test)]
mod pool_tests {
    use super::*;
    use crate::cold::Cold;
    use crate::el::visuals::slot::{COLD_POOL_TRIM_KEEP, cold_rc_pool_stats};

    struct OnDrop(Option<Box<dyn FnOnce()>>);
    impl Drop for OnDrop {
        fn drop(&mut self) {
            if let Some(f) = self.0.take() {
                f();
            }
        }
    }

    #[test]
    fn focus_spec_recycles_pointer_resets_fields_and_drains_on_hooks() {
        clear_focus_spec_pool();

        let addr = {
            let mut f: Cold<FocusSpec> = Cold::NONE;
            f.enabled = true;
            f.opt_out = true;
            f.disabled = true;
            f.press_focus = PressFocus::OnPress;
            f.order = 3;
            f.selected = true;
            f.selected_row = Some(Some(Rc::from("row-1")));
            f.ring_radius = Some(6.0);
            f.within = true;
            f.ring_for = Some(Rc::from("target"));
            f.ring_except.push(Rc::from("skip"));
            f.default = true;
            f.highlight = Some(Color::WHITE);
            f.fill = Some(Color::BLACK);
            f.border = Some(Color::WHITE);
            f.follows = FocusFollows::Always;
            f.return_to = Some(String::from("back"));
            f.caret_browsing = true;
            let noop: StepFn = Rc::new(|_: crate::states::States<'_>, _: i32, _: &mut Tx| {});
            f.step = Some(noop);
            std::ptr::from_ref(f.get().unwrap()).addr()
        };
        assert_eq!(cold_rc_pool_stats(&FOCUS_SPEC_POOL).0, 1);

        let mut reused: Cold<FocusSpec> = Cold::NONE;
        let r = &mut *reused;
        assert_eq!(std::ptr::from_ref(r).addr(), addr);
        assert!(!r.enabled);
        assert!(!r.opt_out);
        assert!(!r.disabled);
        assert!(matches!(r.press_focus, PressFocus::Default));
        assert!(matches!(r.group_axis, FocusGroupAxis::Auto));
        assert_eq!(r.order, 0);
        assert!(!r.selected);
        assert_eq!(r.selected_row, None);
        assert_eq!(r.ring_radius, None);
        assert!(!r.within);
        assert_eq!(r.ring_for, None);
        assert!(r.ring_except.is_empty());
        assert!(!r.default);
        assert_eq!(r.highlight, None);
        assert_eq!(r.fill, None);
        assert_eq!(r.border, None);
        assert_eq!(r.follows, FocusFollows::Default);
        assert_eq!(r.return_to, None);
        assert!(!r.caret_browsing);
        assert!(r.step.is_none());
        drop(reused);
        clear_focus_spec_pool();

        // Shared `Cold<FocusSpec>` stays out of the pool until uniquely owned.
        let mut shared: Cold<FocusSpec> = Cold::NONE;
        shared.enabled = true;
        let clone = shared.clone();
        drop(shared);
        assert_eq!(cold_rc_pool_stats(&FOCUS_SPEC_POOL).0, 0);
        assert!(clone.enabled);
        drop(clone);
        assert_eq!(cold_rc_pool_stats(&FOCUS_SPEC_POOL).0, 1);
        clear_focus_spec_pool();

        // Re-entrant drop from a captured closure runs strictly outside the TLS borrow.
        let guard = OnDrop(Some(Box::new(|| {
            let mut inner: Cold<FocusSpec> = Cold::NONE;
            inner.enabled = true;
            drop(inner);
        })));
        let mut outer: Cold<FocusSpec> = Cold::NONE;
        let reenter: StepFn = Rc::new(move |_: crate::states::States<'_>, _: i32, _: &mut Tx| {
            let _ = &guard;
        });
        outer.step = Some(reenter);
        drop(outer);
        assert_eq!(cold_rc_pool_stats(&FOCUS_SPEC_POOL).0, 2);
        clear_focus_spec_pool();

        let mut burst: Vec<Cold<FocusSpec>> = Vec::with_capacity(MAX_FOCUS_SPEC_POOL_LEN + 8);
        for _ in 0..(MAX_FOCUS_SPEC_POOL_LEN + 8) {
            let mut f: Cold<FocusSpec> = Cold::NONE;
            f.enabled = true;
            burst.push(f);
        }
        drop(burst);
        let (len, retained, lease) = cold_rc_pool_stats(&FOCUS_SPEC_POOL);
        assert_eq!(len, MAX_FOCUS_SPEC_POOL_LEN);
        #[cfg(target_pointer_width = "64")]
        assert!(retained <= 1024 * 1024);
        if procwatch::gauges_enabled() {
            assert_eq!(lease, retained);
        }

        rune_core::rest_hooks::run_thread_trim_hooks();
        let (len, retained, lease) = cold_rc_pool_stats(&FOCUS_SPEC_POOL);
        assert_eq!(len, COLD_POOL_TRIM_KEEP);
        if procwatch::gauges_enabled() {
            assert_eq!(lease, retained);
        }

        rune_core::rest_hooks::run_thread_rest_hooks();
        assert_eq!(cold_rc_pool_stats(&FOCUS_SPEC_POOL), (0, 0, 0));
    }
}
