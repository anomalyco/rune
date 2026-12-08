//! What `El` holds for focus and keys: `FocusSpec`, kept behind `Cold` because most elements set none of it.

mod modal;
mod ring;

use std::rc::Rc;

use crate::color::Color;
use crate::el::{El, InputKeyFn, Outline, PressFn, RoleTag, SetValueFn, StepFn, StepLimitFn, Tx};
use crate::states::downcast;

/// Per-element pointer-press focus policy (overrides [`crate::Cx::keyboard_focus_only`]).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PressFocus { Default, KeyboardOnly, OnPress }

#[derive(Clone)]
pub(crate) struct FocusSpec {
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
    /// [`crate::El::tab_always`]: stay in `Tab` order even when Full Keyboard Access is off.
    pub tab_always: bool,
    pub order: i32,
    pub group: bool,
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
    /// [`crate::El::press_on_return`]: Return presses this element while it has focus.
    pub press_on_return: bool,
    pub highlight: Option<Color>,
    /// `focus_fill`: painted over the element while it shows keyboard focus.
    pub fill: Option<Color>,
    /// `focus_border`: replaces the element's border colour while it shows keyboard focus.
    pub border: Option<Color>,
    pub follows: bool,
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
        tab_always: false,
        order: 0,
        group: false,
        directional: false,
        selected: false,
        reveal_selected: false,
        selected_row: None,
        preserve_on_press: crate::runtime::selectable::OnPress { focus: false, selection: false },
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
        press_on_return: false,
        highlight: None,
        fill: None,
        border: None,
        follows: false,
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
        caret_row_stops: false,
    };
}

#[derive(Clone)]
pub(crate) struct ModalSpec {
    pub dismiss: Option<PressFn>,
    pub outside: bool,
    pub wheel_outside: bool,
    pub secondary_repost: Option<bool>,
    pub scope: Option<String>,
}

impl El {
    /// Keys while this element, or a control inside it, has focus: `f` sees each key before
    /// focus navigation (arrows in a group, Return and Space presses), the default button and
    /// the window's `on_key`, and returns true to consume it. Keys typed into a focused text
    /// field stay the field's. Nested handlers run innermost first.
    ///
    /// With `focusable(true)`, this is a control that owns its keyboard, like a virtualised
    /// list whose rows aren't all built: it keeps focus while its rows scroll in and out, and a
    /// click anywhere inside it focuses it (an NSTableView).
    pub fn on_key<S: 'static>(mut self, f: impl Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        self.cold_mut().focus.key = Some(Rc::new(move |s, key, tx| f(downcast::<S>(s), key, tx)));
        self
    }
    /// Like [`El::on_key`], but preserves any previously installed key handler on this element
    /// instead of overwriting it.
    ///
    /// Follows bubbling (innermost-first) order: when a handler is already installed, the
    /// previously installed (inner/base) handler runs first. If it returns `true`, it consumes
    /// the key and `f` does not run; if it returns `false`, any [`Tx::live_only`] or
    /// [`Tx::local_only`] set by the declined handler is cleared before `f` runs. When no handler
    /// is installed yet, behaves identically to [`El::on_key`] with zero extra `Rc` indirection.
    pub fn chain_on_key<S: 'static>(mut self, f: impl Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        let focus = &mut *self.cold_mut().focus;
        focus.key = Some(match focus.key.take() {
            Some(prev) => Rc::new(move |mut s, key, tx| {
                Tx::took(prev(s.reborrow(), key, tx), tx) || f(downcast::<S>(s), key, tx)
            }),
            None => Rc::new(move |s, key, tx| f(downcast::<S>(s), key, tx)),
        });
        self
    }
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
    pub fn on_key_any(mut self, f: impl Fn(&crate::KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        self.cold_mut().focus.key = Some(Rc::new(move |_, key, tx| f(key, tx)));
        self
    }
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
    pub fn on_key_preview<S: 'static>(mut self, f: impl Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        self.cold_mut().focus.key_preview = Some(Rc::new(move |s, key, tx| f(downcast::<S>(s), key, tx)));
        self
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
    pub fn chain_on_key_preview<S: 'static>(mut self, f: impl Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        let focus = &mut *self.cold_mut().focus;
        focus.key_preview = Some(match focus.key_preview.take() {
            Some(prev) => Rc::new(move |mut s, key, tx| {
                Tx::took(f(downcast::<S>(s.reborrow()), key, tx), tx) || prev(s, key, tx)
            }),
            None => Rc::new(move |s, key, tx| f(downcast::<S>(s), key, tx)),
        });
        self
    }
    /// Like [`El::on_key_up`], but preserves any previously installed key-up handler on this
    /// element instead of overwriting it.
    ///
    /// Follows bubbling (innermost-first) order: when a handler is already installed, the
    /// previously installed (inner/base) handler runs first. If it returns `true`, it consumes
    /// the release and `f` does not run; if it returns `false`, any [`Tx::live_only`] or
    /// [`Tx::local_only`] set by the declined handler is cleared before `f` runs. When no handler
    /// is installed yet, behaves identically to [`El::on_key_up`] with zero extra `Rc` indirection.
    pub fn chain_on_key_up<S: 'static>(mut self, f: impl Fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        let focus = &mut *self.cold_mut().focus;
        focus.key_up = Some(match focus.key_up.take() {
            Some(prev) => Rc::new(move |mut s, key, tx| {
                Tx::took(prev(s.reborrow(), key, tx), tx) || f(downcast::<S>(s), key, tx)
            }),
            None => Rc::new(move |s, key, tx| f(downcast::<S>(s), key, tx)),
        });
        self
    }
    /// Opt into keyboard and pointer focus. Disabled controls must set this false, which also
    /// keeps a pressable control out of the Tab order under [`Cx::web_focus`](crate::Cx::web_focus).
    pub fn focusable(mut self, enabled: bool) -> Self {
        // Recorded even on a bare element: under `Cx::web_focus` it keeps a pressable control
        // out of the Tab order.
        let focus = &mut self.cold_mut().focus;
        focus.enabled = enabled && !focus.disabled;
        focus.opt_out = !enabled || focus.disabled;
        self
    }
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
    pub fn keyboard_focus_only(mut self) -> Self {
        self.cold_mut().focus.press_focus = PressFocus::KeyboardOnly;
        self
    }
    /// Take pointer-press focus even under [`Cx::keyboard_focus_only`](crate::Cx::keyboard_focus_only)
    /// (or overriding an earlier [`El::keyboard_focus_only`]). Has no effect on an unfocusable
    /// element or in a window without `Cx::keyboard_focus_only`.
    pub fn focus_on_press(mut self) -> Self {
        self.cold_mut().focus.press_focus = PressFocus::OnPress;
        self
    }
    /// Positive overrides precede document order (0); negative values skip Tab only.
    pub fn tab_index(mut self, order: i32) -> Self {
        if order != 0 || !self.cold.focus.is_empty() {
            self.cold_mut().focus.order = order;
        }
        self
    }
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
    pub fn tab_always(mut self, enabled: bool) -> Self {
        if enabled || !self.cold.focus.is_empty() {
            self.cold_mut().focus.tab_always = enabled;
        }
        self
    }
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
    pub fn caret_row_stops(mut self, on: bool) -> Self {
        if on || !self.cold.focus.is_empty() {
            self.cold_mut().focus.caret_row_stops = on;
        }
        self
    }
    /// Arrow keys rove among focusable descendants; Tab visits only the current/selected item.
    /// Groups with role `menu`, `listbox`, `list` or `tree` move on Up and Down only; other
    /// groups (segments, tabs, radios, toolbars) move on Left and Right as well. Home and End
    /// jump to the ends. `list`, `tree` and `grid` stop at their ends, as NSTableView does;
    /// menus, popups and segments wrap.
    pub fn focus_group(mut self) -> Self {
        self.cold_mut().focus.group = true;
        self
    }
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
    pub fn directional_focus(mut self) -> Self {
        self.cold_mut().focus.directional = true;
        self
    }
    pub fn focus_selected(mut self, selected: bool) -> Self {
        if selected || !self.cold.focus.is_empty() {
            self.cold_mut().focus.selected = selected;
        }
        self
    }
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
    pub fn reveal_selected(mut self, enabled: bool) -> Self {
        if enabled || !self.cold.focus.is_empty() {
            self.cold_mut().focus.reveal_selected = enabled;
        }
        self
    }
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
    pub fn virtual_selected_row(mut self, key: Option<&str>) -> Self {
        self.cold_mut().focus.selected_row = Some(key.map(Rc::from));
        self
    }
    /// A press on this element or its unfocusable descendants leaves the current field
    /// focused instead of blurring it. Works on any element, not only popups: a list row, a
    /// button, a toolbar. The press still reaches `on_press` and the other handlers, and a
    /// scroll still cancels it as usual. Focusable descendants still take focus normally.
    pub fn preserve_focus_on_press(mut self, enabled: bool) -> Self {
        if enabled || !self.cold.focus.is_empty() {
            self.cold_mut().focus.preserve_on_press.focus = enabled;
        }
        self
    }
    /// On a focus group: arrow keys and type-select also press the item they focus, so
    /// selection follows focus (a source list). Radio and tab items always do.
    pub fn focus_follows(mut self) -> Self {
        self.cold_mut().focus.follows = true;
        self
    }
    /// A menu or list row's highlight: painted while focused from the keyboard or pointer,
    /// and moving the pointer over the row focuses it, so keys and mouse share one
    /// highlight (NSMenu). Use instead of `hover` and `focus_ring`.
    pub fn focus_highlight(mut self, color: Color) -> Self {
        self.cold_mut().focus.highlight = Some(color);
        self
    }
    /// A fill laid over this element while it shows keyboard focus, as CSS
    /// `:focus-visible { background }` paints one: a list row that Tab reaches. Unlike
    /// [`El::focus_highlight`] the pointer neither paints it nor moves focus. A row that shows
    /// focus by its fill alone also sets [`El::no_focus_ring`].
    pub fn focus_fill(mut self, color: Color) -> Self {
        self.cold_mut().focus.fill = Some(color);
        self
    }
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
    pub fn focus_border(mut self, color: Color) -> Self {
        self.cold_mut().focus.border = Some(color);
        self
    }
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
    pub fn on_focus_change<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.handlers.on_focus_change = Some(Rc::new(move |s, focused, tx| f(downcast::<S>(s), focused, tx)));
        self
    }
    /// Like [`El::on_focus_change`], but preserves any previously installed focus-change handler
    /// on this element instead of overwriting it.
    ///
    /// When no handler is installed yet, behaves identically to [`El::on_focus_change`] with zero
    /// extra `Rc` indirection. When a handler is already installed, runs the previously installed
    /// handler first and `f` second, reborrowing state across both layers.
    pub fn chain_on_focus_change<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        let h = &mut *self.handlers;
        h.on_focus_change = Some(match h.on_focus_change.take() {
            Some(prev) => Rc::new(move |mut s, focused, tx| {
                prev(s.reborrow(), focused, tx);
                let flags = super::handlers::take_chain_flags(tx);
                f(downcast::<S>(s), focused, tx);
                super::handlers::merge_chain_flags(tx, flags);
            }),
            None => Rc::new(move |s, focused, tx| f(downcast::<S>(s), focused, tx)),
        });
        self
    }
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
    pub fn on_focus_change_any(mut self, f: impl Fn(bool, &mut Tx) + 'static) -> Self {
        self.handlers.on_focus_change = Some(Rc::new(move |_, focused, tx| f(focused, tx)));
        self
    }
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
    pub fn on_focus_within_change<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.handlers.on_focus_within_change = Some(Rc::new(move |s, within, tx| f(downcast::<S>(s), within, tx)));
        self
    }
    /// Like [`El::on_focus_within_change`], but preserves any previously installed
    /// focus-within-change handler on this element instead of overwriting it.
    ///
    /// When no handler is installed yet, behaves identically to [`El::on_focus_within_change`]
    /// with zero extra `Rc` indirection. When a handler is already installed, runs the previously
    /// installed handler first and `f` second, reborrowing state across both layers.
    pub fn chain_on_focus_within_change<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        let h = &mut *self.handlers;
        h.on_focus_within_change = Some(match h.on_focus_within_change.take() {
            Some(prev) => Rc::new(move |mut s, within, tx| {
                prev(s.reborrow(), within, tx);
                let flags = super::handlers::take_chain_flags(tx);
                f(downcast::<S>(s), within, tx);
                super::handlers::merge_chain_flags(tx, flags);
            }),
            None => Rc::new(move |s, within, tx| f(downcast::<S>(s), within, tx)),
        });
        self
    }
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
    pub fn on_focus_within_change_any(mut self, f: impl Fn(bool, &mut Tx) + 'static) -> Self {
        self.handlers.on_focus_within_change = Some(Rc::new(move |_, within, tx| f(within, tx)));
        self
    }
    /// The window's default button, which Return presses (AppKit's `keyEquivalent = "\r"`).
    /// Return goes to it from anywhere in the window, or the open modal, unless the focused
    /// element takes Return itself: a text field with `on_submit`, a link, or a row of a
    /// `menu`, `listbox`, `list`, `tree` or `grid` group or a `focus_highlight` row, which
    /// Return presses. With several, the last one shown wins (a
    /// sheet's over its window's). It needs an `on_press`, and stays out of reach while hidden
    /// or behind a modal. A focused button presses on Space, and passes Return on to this.
    pub fn default_button(mut self) -> Self {
        self.cold_mut().focus.default = true;
        self
    }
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
    pub fn press_on_return(mut self) -> Self {
        self.cold_mut().focus.press_on_return = true;
        self
    }
    /// A slider's or spin button's keyboard, as NSSlider's: while this element is focused, Left
    /// and Down call `f` with -1, Right and Up with +1, Page Down with -10 and Page Up with +10,
    /// repeating while held. On a text field, Left and Right stay with the caret while Up, Down,
    /// Page Up and Page Down step. `f` moves the value by that many of its steps and clamps it.
    /// The element becomes focusable, and its role `slider` unless it has another. Home and End
    /// go to the ends with [`El::on_step_limit`].
    pub fn on_step<S: 'static>(mut self, f: impl Fn(&mut S, i32, &mut Tx) + 'static) -> Self {
        let focus = &mut self.cold_mut().focus;
        focus.step = Some(Rc::new(move |s, delta, tx| f(downcast::<S>(s), delta, tx)));
        if !focus.opt_out && !focus.disabled {
            focus.enabled = true;
        }
        if self.role == RoleTag::GROUP {
            self.role = RoleTag::SLIDER;
        }
        self
    }
    /// A slider's Home and End (see [`El::on_step`]): `f` gets `false` for Home, which goes to
    /// the minimum, and `true` for End, the maximum. Without it they scroll, as elsewhere.
    pub fn on_step_limit<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.cold_mut().focus.step_limit = Some(Rc::new(move |s, max, tx| f(downcast::<S>(s), max, tx)));
        self
    }
    /// Sets a range control's numeric value when assistive technology invokes AccessKit's numeric
    /// `SetValue` action, as a browser sets `<input type="range">` directly to the requested
    /// number.
    ///
    /// When [`El::range_value`] sets finite ordered bounds (`min <= max`), the requested value is
    /// clamped to `[min, max]` before `f` runs, so `f` receives the target and snaps it to its
    /// own grid (if any); non-finite targets and unusable range bounds are ignored. Works with or
    /// without [`El::range_step`]. When both `on_set_value` and [`El::on_step`] are set,
    /// `SetValue` calls `on_set_value` while `Increment`, `Decrement` and keyboard stepping still
    /// call `on_step`.
    pub fn on_set_value<S: 'static>(mut self, f: impl Fn(&mut S, f64, &mut Tx) + 'static) -> Self {
        self.cold_mut().focus.set_value = Some(Rc::new(move |s, value, tx| f(downcast::<S>(s), value, tx)));
        self
    }
    /// Return focus to this keyed trigger (or its first focusable child) when removed. With
    /// [`Cx::focus_into_popovers`](crate::Cx::focus_into_popovers) set, a non-modal dialog (role
    /// `"dialog"`, a popover's content) with it that mounts while the keyboard has focus on the
    /// trigger takes focus: its [`El::autofocus`] control, else its first focusable one.
    pub fn focus_return(mut self, trigger: impl Into<String>) -> Self {
        self.cold_mut().focus.return_to = Some(trigger.into());
        self
    }
    /// A press on this layer (the scrim under a context menu) focuses what a press there would
    /// focus without it: the focusable scroll region under the pointer, as a web page's press
    /// outside a menu focuses the `tabIndex` scroller it lands on, else nothing.
    pub fn press_focuses_below(mut self) -> Self {
        self.cold_mut().focus.below = true;
        self
    }
    /// Hover passes through this layer to what lies under it (the dismiss layer under a menu
    /// that isn't modal): the layer still takes its presses, and the elements under the pointer
    /// keep their hover styles, hover groups and `on_hover_change`, as a web page's elements
    /// keep `:hover` beside an open context menu, which puts nothing over them.
    pub fn hover_passes_below(mut self) -> Self {
        self.cold_mut().focus.hover_below = true;
        self
    }
    /// A non-momentum wheel event on this layer (a non-modal overlay's outside-press scrim) runs
    /// its [`El::on_press`] / [`El::on_press_tx`] callback and, once this layer unmounts,
    /// forwards the wheel event to what lies beneath — matching [`El::modal_wheel_outside`] for
    /// non-modal popovers and popup lists without trapping focus or making the background inert.
    ///
    /// Off by default. Ignored on elements without a press handler, on zero-delta or momentum
    /// wheels, and when a higher-painted anchored overlay covers the pointer. If the dismissal
    /// callback leaves this layer mounted or opens a new modal, the reposted wheel is dropped.
    pub fn wheel_dismiss_below(mut self, enabled: bool) -> Self {
        self.cold_mut().focus.wheel_dismiss = enabled;
        self
    }
    /// The control a [`El::modal`] focuses when it opens, as HTML's `autofocus` attribute in a
    /// dialog: a Cancel button, say. Without one the modal focuses its first text field, else
    /// its first Tab stop, or itself under [`Cx::web_focus`](crate::Cx::web_focus).
    pub fn autofocus(mut self) -> Self {
        self.cold_mut().focus.autofocus = true;
        self
    }
}
