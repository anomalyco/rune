//! Coordinated horizontal menu bar (`role="menubar"`) for non-modal hover-switching [`Menu`]s.
//!
//! Unlike a standalone [`Menu::on_close`], which mounts a blocking modal trap over the window,
//! [`Menubar`] coordinates a contiguous row of menu triggers so hovering or clicking any enabled
//! sibling trigger immediately switches menus while an outside click still dismisses and swallows
//! by default (matching native Win32, GTK and macOS menu bars).

use std::cell::Cell;
use std::rc::Rc;

use rune::{
    El, HasPopup, Key, KeyEvent, Picked, PointerButton, PointerEvent, PointerPress, Tx, TxHandler, el, row,
};

use super::super::overlay::{scrim_key, trigger_key};
use super::super::popover::anchored;
use super::access_key::{
    EnabledSlot, access_key_text, default_alt_activation, handle_closed_menubar_key,
    handle_menubar_activation_key, normalize_access_key,
};
use super::{
    AnyState, Bind, Closers, HoverFn, KeyFn, Menu, close_submenus, open_submenus, plain,
    submenu_arrows,
};
use crate::{Button, ButtonVariant, ControlSize, Kit, headless};

/// Default horizontal spacing between menubar triggers, in points.
const DEFAULT_GAP: f32 = 2.0;

pub(super) type OpenChangeFn = Rc<dyn Fn(&mut AnyState, Option<&str>, &mut Tx)>;
type PressFn = Rc<dyn Fn(&mut AnyState, &mut Tx)>;
type SecondaryPressFn = Rc<dyn Fn(&mut AnyState, PointerPress, &mut Tx)>;
type AnyPressFn = Rc<dyn Fn(&mut AnyState, PointerButton, PointerEvent, &mut Tx)>;
type PickStackFn = Rc<dyn Fn(&mut AnyState, Vec<Picked>, &mut Tx)>;

/// State-type-erased handler binder for [`Menubar::on_open_change_tx`], matching [`super::SubToggle`]
/// so [`Menubar`] stays non-generic over app state.
#[derive(Clone)]
struct ChangeBind {
    set: OpenChangeFn,
    press: Rc<dyn Fn(El, PressFn) -> El>,
    secondary: Rc<dyn Fn(El, SecondaryPressFn) -> El>,
    middle: Rc<dyn Fn(El, PressFn) -> El>,
    hover: Bind<HoverFn>,
    key: Bind<KeyFn>,
    key_layer: Bind<KeyFn>,
    menu_bar_key: Bind<KeyFn>,
    escape: Rc<dyn Fn(El, PressFn) -> El>,
    any_press: Rc<dyn Fn(El, AnyPressFn) -> El>,
    elements_at: Rc<dyn Fn(&mut Tx, f32, f32, PickStackFn)>,
    elements_at_in: Rc<dyn Fn(&mut Tx, String, f32, f32, PickStackFn)>,
}

impl ChangeBind {
    fn new<S: 'static>(f: impl Fn(&mut S, Option<&str>, &mut Tx) + 'static) -> Self {
        Self {
            set: Rc::new(move |s: &mut AnyState, open, tx| {
                if let Some(s) = s.downcast_mut::<S>() { f(s, open, tx); }
            }),
            press: Rc::new(|e, h| e.on_press(move |s: &mut S, tx: &mut Tx| h(s as &mut AnyState, tx))),
            secondary: Rc::new(|e, h| e.on_secondary_press(move |s: &mut S, p, tx| h(s as &mut AnyState, p, tx))),
            middle: Rc::new(|e, h| e.on_middle_press(move |s: &mut S, tx: &mut Tx| h(s as &mut AnyState, tx))),
            hover: Rc::new(|e, h| e.on_hover_change(move |s: &mut S, inside, tx| h(s as &mut AnyState, inside, tx))),
            key: Rc::new(|e, h| e.on_key(move |s: &mut S, ev, tx| h(s as &mut AnyState, ev, tx))),
            key_layer: Rc::new(|e, h| e.key_layer(move |s: &mut S, ev, tx| h(s as &mut AnyState, ev, tx))),
            menu_bar_key: Rc::new(|e, h| e.on_menu_bar_key(move |s: &mut S, ev, tx| h(s as &mut AnyState, ev, tx))),
            escape: Rc::new(|e, h| e.on_escape(move |s: &mut S, tx| h(s as &mut AnyState, tx))),
            any_press: Rc::new(|e, h| e.on_any_press(move |s: &mut S, b, p, tx| h(s as &mut AnyState, b, p, tx))),
            elements_at: Rc::new(|tx, x, y, h| {
                tx.elements_at(x, y, move |s: &mut S, stack, tx| h(s as &mut AnyState, stack, tx));
            }),
            elements_at_in: Rc::new(|tx, within, x, y, h| {
                tx.elements_at_in(within, x, y, move |s: &mut S, stack, tx| h(s as &mut AnyState, stack, tx));
            }),
        }
    }
}

/// Wraps around `count` enabled slots when stepping forward or backward; returns `None` when
/// there is no distinct sibling to move to.
fn step_enabled(count: usize, current: usize, forward: bool) -> Option<usize> {
    if count <= 1 || current >= count {
        return None;
    }
    let step = if forward { crate::list_nav::NavStep::Down } else { crate::list_nav::NavStep::Up };
    headless::RovingFocus::horizontal().wrap(true).active(Some(current)).step(step, count, |_| false)
}

pub(super) fn focus_slot_menu(tx: &mut Tx, slot: &EnabledSlot, ring: bool, focus_last: bool) {
    if focus_last && let Some(last) = &slot.last_item_key {
        tx.focus_when_shown(last.clone(), ring);
    } else if slot.has_focusable_item {
        tx.focus_when_shown(slot.menu_key.clone(), ring);
    } else if ring || !tx.keyboard_focus_only() {
        tx.focus(slot.anchor_key.clone(), ring);
    } else {
        tx.blur();
    }
}

fn dismiss_scrim(s: &mut AnyState, tx: &mut Tx, closers: &Closers, set: &OpenChangeFn) {
    close_submenus(closers, s);
    set(s, None, tx);
    tx.set_keyboard_cues(false);
    tx.clear_menu_return_focus();
    if tx.keyboard_focus_only() {
        tx.blur();
    }
}

fn dismiss_escape(
    s: &mut AnyState,
    tx: &mut Tx,
    closers: &Closers,
    set: &OpenChangeFn,
    active_anchor: &str,
) {
    // Close the innermost open controlled submenu first; otherwise close the menu and return
    // focus to its menubar trigger with a keyboard ring.
    if let Some(innermost) = closers.last() {
        innermost(s, false);
    } else {
        set(s, None, tx);
        tx.return_focus(active_anchor.to_owned(), true);
    }
}

fn path_has_segment(path: &str, segment: &str) -> bool {
    path.split('/').any(|part| part == segment)
}

/// Keeps clicks on menu padding, separators, group labels and disabled items inside the surface
/// instead of letting them fall through to a non-modal dismiss scrim beneath.
fn shield_surface(e: El) -> El {
    e.hit().on_press(TxHandler::any(|tx| tx.live_only())).preserve_focus_on_press(true)
}

/// One slot in a [`Menubar`]: a trigger label (or custom [`El`]) paired with a [`Menu`], or a
/// disabled placeholder slot ([`Self::placeholder`] / [`Self::disabled`]).
pub struct MenubarMenu {
    label: String,
    access_key: Option<char>,
    a11y_label: Option<String>,
    menu: Menu,
    trigger: Option<El>,
    disabled: bool,
    help: Option<String>,
}

impl MenubarMenu {
    /// Creates a menubar slot identified by `menu`'s key (`Menu::new(key)`). The visible trigger
    /// button displays `label`, which also serves as the open menu's default accessible name when
    /// [`Menu::label`] is unset.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::{Menu, MenuItem, MenubarMenu};
    ///
    /// let _slot = MenubarMenu::new("File", Menu::new("file").item(MenuItem::new("New")));
    /// ```
    pub fn new(label: impl Into<String>, menu: Menu) -> Self {
        Self {
            label: label.into(),
            access_key: None,
            a11y_label: None,
            menu,
            trigger: None,
            disabled: false,
            help: None,
        }
    }

    /// Creates a disabled placeholder slot (such as `Format`, `Tools`, or `Help`) in the menubar
    /// row without requiring a separate [`Menu`] builder. Pair with [`Self::help`] to show a
    /// hover tooltip explaining why it is unavailable.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::MenubarMenu;
    ///
    /// let _slot = MenubarMenu::placeholder("format", "Format").help("Coming soon");
    /// ```
    pub fn placeholder(key: impl Into<String>, label: impl Into<String>) -> Self {
        Self::new(label, Menu::new(key)).disabled(true)
    }

    /// Replaces the default kit-styled ghost trigger button with a custom element.
    ///
    /// [`Menubar`] preserves the custom element's key and attaches WAI-ARIA `menuitem` metadata,
    /// hover-switching, press toggling, and keyboard handlers (when enabled).
    pub fn trigger(mut self, trigger: El) -> Self {
        self.trigger = Some(trigger);
        self
    }

    /// Disables this slot so it cannot be opened, is skipped by Left/Right stepping, and does not
    /// steal open state on hover.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Tooltip text shown after the hover delay ([`El::help`](rune::El::help)), supported on both
    /// enabled and disabled slots (and on default or custom triggers). Blank values leave no
    /// tooltip.
    pub fn help(mut self, text: impl Into<String>) -> Self {
        self.help = crate::nonblank(text);
        self
    }

    /// Accessible name for the trigger (and default accessible name for the open menu) distinct
    /// from the visible label. Blank values fall back to the visible label.
    pub fn a11y_label(mut self, label: impl Into<String>) -> Self {
        self.a11y_label = crate::nonblank(label);
        self
    }

    /// Explicit mnemonic access key (case-insensitive) for `Alt+<key>` and armed single-key
    /// activation, underlined on the default trigger while keyboard cues are active. Keeps literal
    /// `&` characters in `label` intact. Control characters, whitespace, and `&` are ignored.
    pub fn access_key(mut self, key: char) -> Self {
        self.access_key = normalize_access_key(key);
        self
    }
}

/// Standalone controlled menu bar (`role="menubar"`) coordinating a contiguous row of non-modal
/// hover-switching [`Menu`]s.
///
/// Clicking any enabled trigger opens or toggles its menu; hovering any enabled sibling trigger
/// while a menu is open switches immediately; `Left`/`Right` step between enabled menus (skipping
/// disabled slots, respecting open controlled submenus and right-to-left direction); `Escape`
/// closes the innermost open controlled submenu or dismisses the open menu and returns focus to
/// its trigger.
///
/// By default, clicking outside both the open menu and the menubar dismisses the open menu and
/// **swallows** the click (matching native Win32, GTK and macOS menu bars) while keeping sibling
/// menubar triggers hoverable and clickable. Call [`Self::non_blocking_dismiss`] with `true` to
/// let outside clicks pass through to what lies underneath.
///
/// As with [`Menu`], [`MenuItem::on_select`](crate::MenuItem::on_select) does not automatically
/// close the menu so checkbox and radio items can stay open; clear your controlled open key in
/// item callbacks that should dismiss the bar.
///
/// ```
/// # extern crate rune_kit_core as rune_kit;
/// use rune::El;
/// use rune_kit::{Kit, Menu, MenuItem, Menubar, MenubarMenu};
///
/// #[derive(Default)]
/// struct App { open_menu: Option<String> }
///
/// fn bar(s: &App, k: &Kit, layer: &mut Vec<El>) -> El {
///     Menubar::new("app-menubar")
///         .label("Application menu")
///         .open(s.open_menu.as_deref())
///         .on_open_change(|s: &mut App, open| s.open_menu = open.map(str::to_owned))
///         .menu(MenubarMenu::new("File", Menu::new("file").item(MenuItem::new("New"))))
///         .menu(MenubarMenu::new("Edit", Menu::new("edit").item(MenuItem::new("Undo"))))
///         .menu(MenubarMenu::placeholder("help", "Help").help("Coming soon"))
///         .build(k, layer)
/// }
/// # drop(bar(&App::default(), &Kit::neutral(true), &mut Vec::new()));
/// ```
pub struct Menubar {
    key: String,
    label: Option<String>,
    slots: Vec<MenubarMenu>,
    open: Option<String>,
    change: Option<ChangeBind>,
    gap: f32,
    control_size: ControlSize,
    non_blocking_dismiss: bool,
    wheel_dismiss_outside: bool,
    alt_activation: bool,
    show_access_keys: Option<bool>,
}

impl Menubar {
    /// Creates an empty menu bar identified by `key`.
    ///
    /// Sub-elements use keys `{key}-scrim` (when open with blocking dismissal), `{key}-layer`
    /// (the active menu overlay group), `{menu_key}-trigger` (each slot's anchor wrapper), and
    /// `{menu_key}-menu` (the open menu surface).
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            label: None,
            slots: Vec::new(),
            open: None,
            change: None,
            gap: DEFAULT_GAP,
            control_size: ControlSize::Regular,
            non_blocking_dismiss: false,
            wheel_dismiss_outside: false,
            alt_activation: default_alt_activation(),
            show_access_keys: None,
        }
    }

    /// Accessible name for the `role="menubar"` container (`aria-label`). Blank values leave the
    /// container unnamed.
    pub fn label(mut self, l: impl Into<String>) -> Self {
        self.label = crate::nonblank(l);
        self
    }

    /// Appends one [`MenubarMenu`] slot to the row.
    pub fn menu(mut self, slot: MenubarMenu) -> Self {
        self.slots.push(slot);
        self
    }

    /// Appends multiple [`MenubarMenu`] slots to the row.
    pub fn menus(mut self, slots: impl IntoIterator<Item = MenubarMenu>) -> Self {
        self.slots.extend(slots);
        self
    }

    /// Sets the currently open menu key (`None` closes all menus). Keys matching no slot or a
    /// disabled slot leave all menus closed.
    pub fn open(mut self, key: Option<&str>) -> Self {
        self.open = key.map(str::to_owned);
        self
    }

    /// Callback invoked when the user opens a menu (`Some(key)`), switches menus (`Some(key)`),
    /// toggles the open menu off (`None`), or dismisses it (`None`).
    pub fn on_open_change<S: 'static>(self, f: impl Fn(&mut S, Option<&str>) + 'static) -> Self {
        self.on_open_change_tx(move |s: &mut S, open: Option<&str>, _: &mut Tx| f(s, open))
    }

    /// Like [`Self::on_open_change`], also passing the transaction [`Tx`] so callers can adjust
    /// focus, announce, or commit instantaneously in the same turn.
    pub fn on_open_change_tx<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<&str>, &mut Tx) + 'static,
    ) -> Self {
        self.change = Some(ChangeBind::new(f));
        self
    }

    /// Horizontal spacing between trigger slots in points (default `2.0`). Negative or non-finite
    /// values clamp to `0.0`.
    pub fn gap(mut self, points: f32) -> Self {
        self.gap = crate::tokens::metrics::non_neg(points);
        self
    }

    /// Control size applied to default kit-styled trigger buttons (default
    /// [`ControlSize::Regular`]). Ignored for slots with a custom [`MenubarMenu::trigger`].
    pub fn control_size(mut self, size: ControlSize) -> Self {
        self.control_size = size;
        self
    }

    /// Controls whether an outside click passes through to what lies underneath (`true`) or is
    /// swallowed after dismissing the open menu (`false`, the default).
    pub fn non_blocking_dismiss(mut self, enabled: bool) -> Self {
        self.non_blocking_dismiss = enabled;
        self
    }

    /// Dismisses the open menu on a non-momentum wheel event outside its surface (and open
    /// submenus) and forwards that wheel to what lies beneath
    /// ([`El::wheel_dismiss_below`](rune::El::wheel_dismiss_below)).
    ///
    /// Off by default (`false`). Applies to blocking dismissal (`non_blocking_dismiss(false)`).
    pub fn wheel_dismiss_outside(mut self, enabled: bool) -> Self {
        self.wheel_dismiss_outside = enabled;
        self
    }

    /// Enables lone-Alt tap, plain `F10`, and `Alt+<key>` activation (default: on for Windows,
    /// Linux and web; off for macOS, iOS and Android).
    pub fn alt_activation(mut self, enabled: bool) -> Self { self.alt_activation = enabled; self }

    /// Overrides access-key underline cues (`None` follows runtime keyboard cues / `SPI_GETKEYBOARDCUES`).
    pub fn show_access_keys(mut self, show: bool) -> Self { self.show_access_keys = Some(show); self }

    /// Builds the `role="menubar"` row and pushes the active dismiss layer and open menu surface
    /// (plus any open submenus) into `layer`.
    pub fn build(self, k: &Kit, layer: &mut Vec<El>) -> El {
        let active_idx = self.open.as_deref().and_then(|open| {
            self.slots.iter().position(|slot| !slot.disabled && slot.menu.key == open)
        });
        let show_cues = self.show_access_keys.unwrap_or_else(rune::runtime::keyboard_cues_visible);
        let enabled_slots: Rc<[EnabledSlot]> = self.slots.iter().enumerate()
            .filter(|(_, s)| !s.disabled).map(|(i, s)| EnabledSlot::from_menu(i, &s.menu, s.access_key)).collect();
        let mut open_subs = Vec::new();
        if let Some(idx) = active_idx {
            open_submenus(&self.slots[idx].menu.entries, &mut open_subs);
        }
        let active_closers: Closers = open_subs.into();

        let mut h_bar = headless::Listbox::new(self.key.clone())
            .as_menubar()
            .container(row().center_y().gap(self.gap));
        if let Some(label) = self.label {
            h_bar = h_bar.label(label);
        }
        let mut bar = h_bar.build();

        let live_open = Rc::new(Cell::new(active_idx));
        let mut active_menu: Option<(Menu, String, String)> = None;
        let mut active_enabled_pos: Option<usize> = None;
        let mut enabled_cursor = 0usize;

        for (idx, mut slot) in self.slots.into_iter().enumerate() {
            let is_open = active_idx == Some(idx);
            let slot_info = if slot.disabled {
                None
            } else {
                let info = enabled_slots[enabled_cursor].clone();
                if is_open {
                    active_enabled_pos = Some(enabled_cursor);
                }
                enabled_cursor += 1;
                Some(info)
            };
            let anchor_key = slot_info.as_ref().map_or_else(|| trigger_key(&slot.menu.key), |i| i.anchor_key.clone());
            let menu_key = slot_info.as_ref().map(|i| i.menu_key.clone());
            let a11y_name = slot.a11y_label.take().unwrap_or_else(|| slot.label.clone());
            let help = slot.help.take();
            let custom_trigger = slot.trigger.take().or_else(|| slot.menu.trigger.take());
            let trigger = match custom_trigger {
                Some(mut custom) => {
                    if let Some(help) = help { custom = custom.help(help); }
                    custom
                }
                None => {
                    let cue_lbl = (show_cues && slot.access_key.is_some()).then(|| slot.label.clone());
                    let mut btn = Button::new(slot.label).variant(ButtonVariant::Ghost)
                        .control_size(self.control_size).expanded(is_open).disabled(slot.disabled);
                    if let (Some(lbl), Some(ak)) = (cue_lbl, slot.access_key) {
                        btn = btn.label_with(move |f, ink| access_key_text(lbl, Some(ak), true, f, ink, false));
                    }
                    if let Some(help) = help { btn = btn.help(help); }
                    btn.build(k).key(format!("{}-button", slot.menu.key))
                }
            };
            let mut h_trigger = headless::MenuItem::new(&slot.menu.key, a11y_name.as_str())
                .expanded(is_open)
                .has_popup(HasPopup::Menu)
                .disabled(slot.disabled)
                .visual(trigger);
            if let Some(menu_key) = menu_key {
                h_trigger = h_trigger.controls(menu_key);
            }
            let mut trigger = h_trigger.build_menu_item_unkeyed(false);

            if let (Some(info), Some(bind)) = (slot_info, self.change.as_ref()) {
                trigger = wire_trigger(trigger, info, idx, &live_open, &active_closers, bind);
            }

            // Use `role("none")` on the anchor wrapper so `role="menuitem"` triggers appear as
            // direct accessible children of `role="menubar"` while keeping `{menu_key}-trigger`
            // available for anchoring, hit-testing, and focus return.
            bar = bar.child(row().key(anchor_key.clone()).role("none").child(trigger));

            if is_open {
                active_menu = Some((slot.menu, anchor_key, a11y_name));
            }
        }

        if self.alt_activation && let Some(bind) = &self.change && !enabled_slots.is_empty() {
            let (mk, sl, lo, cl, st) = (self.key.clone(), enabled_slots.clone(), live_open.clone(), active_closers.clone(), bind.set.clone());
            bar = (bind.menu_bar_key)(bar, Rc::new(move |s, ev, tx| handle_menubar_activation_key(s, ev, tx, &mk, &sl, &lo, &cl, &st, true)));
            let (sl, lo, st) = (enabled_slots.clone(), live_open.clone(), bind.set.clone());
            bar = (bind.key)(bar, Rc::new(move |s, ev, tx| handle_closed_menubar_key(s, ev, tx, &sl, &lo, &st)));
            let lo = live_open.clone();
            bar = bar.on_focus_within_change_any(move |within, tx| if !within && lo.get().is_none() { tx.set_keyboard_cues(false); tx.clear_menu_return_focus(); });
        }

        if let (Some((mut menu, anchor_key, a11y_name)), Some(enabled_pos)) = (active_menu, active_enabled_pos) {
            if menu.label.is_none() { menu.label = crate::nonblank(a11y_name); }
            if menu.show_access_keys.is_none() { menu.show_access_keys = self.show_access_keys; }
            let placement = menu.placement;
            let gutter = menu.gutter;
            let mut subs = Vec::new();
            let surface = shield_surface(menu.surface(k, &active_closers, &mut subs));
            let layer_key = format!("{}-layer", self.key);

            if let Some(bind) = &self.change
                && !self.non_blocking_dismiss
            {
                let scrim = build_scrim(
                    scrim_key(&self.key),
                    self.key.clone(),
                    anchor_key.clone(),
                    enabled_slots.clone(),
                    active_closers.clone(),
                    self.wheel_dismiss_outside,
                    bind,
                );
                layer.push(scrim);
            }

            // Attach focus_return to the popup layer so selecting or dismissing from an open
            // controlled submenu (mounted as a sibling of the root menu surface) shares the same
            // return-to-trigger / keyboard_focus_only drop semantics instead of falling back to a
            // random background control.
            let mut popup_group = el()
                .key(layer_key.clone())
                .role("none")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .focus_return(anchor_key.clone())
                .child(anchored(k, surface, &anchor_key, placement, gutter))
                .children(subs.into_iter().map(shield_surface));

            if let Some(bind) = &self.change {
                popup_group = wire_popup_layer(
                    popup_group, self.key, layer_key, anchor_key, enabled_slots,
                    enabled_pos, live_open, active_closers, self.non_blocking_dismiss, self.alt_activation, bind,
                );
            }

            layer.push(popup_group);
        }

        bar
    }
}

fn wire_trigger(
    mut trigger: El,
    info: EnabledSlot,
    idx: usize,
    live_open: &Rc<Cell<Option<usize>>>,
    active_closers: &Closers,
    bind: &ChangeBind,
) -> El {
    let is_open = live_open.get() == Some(idx);
    let press_info = info.clone();
    let press_open = live_open.clone();
    let press_closers = active_closers.clone();
    let press_set = bind.set.clone();
    trigger = (bind.press)(
        trigger.press_on_down(),
        Rc::new(move |s: &mut AnyState, tx: &mut Tx| {
            close_submenus(&press_closers, s);
            let ring = tx.by_keys();
            if !ring { tx.set_keyboard_cues(false); tx.clear_menu_return_focus(); }
            if is_open {
                if press_open.replace(None).is_some() {
                    press_set(s, None, tx);
                    tx.return_focus(press_info.anchor_key.clone(), ring);
                } else {
                    tx.live_only();
                }
            } else if press_open.replace(Some(idx)) != Some(idx) {
                press_set(s, Some(&press_info.key), tx);
                focus_slot_menu(tx, &press_info, ring, false);
            } else {
                tx.live_only();
            }
        }),
    );

    // Always attach `on_hover_change` so a trigger the pointer already rests on when another menu
    // opens programmatically does not fire a spurious enter transition and hijack focus.
    // Checking `live_open` prevents a duplicate `on_open_change` when press and hover-enter drain
    // in the same frame before `Menubar::build` runs again.
    let hover_info = info.clone();
    let hover_open = live_open.clone();
    let hover_closers = active_closers.clone();
    let hover_set = bind.set.clone();
    trigger = (bind.hover)(
        trigger,
        Rc::new(move |s: &mut AnyState, inside: bool, tx: &mut Tx| {
            if inside && hover_open.get().is_some() && hover_open.get() != Some(idx) {
                hover_open.set(Some(idx));
                close_submenus(&hover_closers, s);
                hover_set(s, Some(&hover_info.key), tx);
                focus_slot_menu(tx, &hover_info, false, false);
            } else {
                tx.live_only();
            }
        }),
    );

    let key_info = info;
    let key_open = live_open.clone();
    let key_set = bind.set.clone();
    (bind.key)(
        trigger,
        Rc::new(move |s: &mut AnyState, ev: &KeyEvent, tx: &mut Tx| {
            if !plain(ev) || key_open.get() == Some(idx) {
                return false;
            }
            let open_last = match &ev.key {
                Key::Enter | Key::Down => false,
                Key::Text(t) if t == " " => false,
                Key::Up => true,
                _ => return false,
            };
            key_open.set(Some(idx));
            key_set(s, Some(&key_info.key), tx);
            focus_slot_menu(tx, &key_info, true, open_last);
            true
        }),
    )
}

fn build_scrim(
    key: String,
    menubar_key: String,
    active_anchor: String,
    enabled_slots: Rc<[EnabledSlot]>,
    active_closers: Closers,
    wheel_dismiss_outside: bool,
    bind: &ChangeBind,
) -> El {
    let mut scrim = el()
        .key(key)
        .role("none")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .hover_passes_below()
        .press_on_down();
    if wheel_dismiss_outside {
        scrim = scrim.wheel_dismiss_below(true);
    }

    let pick = bind.elements_at_in.clone();
    let set = bind.set.clone();
    let closers = active_closers.clone();
    scrim = (bind.press)(
        scrim,
        Rc::new(move |s: &mut AnyState, tx: &mut Tx| {
            let Some(point) = tx.press_point() else {
                dismiss_scrim(s, tx, &closers, &set);
                return;
            };
            let slots = enabled_slots.clone();
            let active = active_anchor.clone();
            let closers = closers.clone();
            let set = set.clone();
            pick(
                tx,
                menubar_key.clone(),
                point.window_x,
                point.window_y,
                Rc::new(move |s: &mut AnyState, stack: Vec<Picked>, tx: &mut Tx| {
                    let hit = stack.iter().find_map(|picked| {
                        let key = picked.key()?;
                        slots.iter().find(|slot| slot.anchor_key == key)
                    });
                    match hit {
                        Some(slot) if slot.anchor_key == active => {
                            close_submenus(&closers, s);
                            set(s, None, tx);
                            tx.return_focus(active.clone(), false);
                        }
                        Some(slot) => {
                            close_submenus(&closers, s);
                            set(s, Some(&slot.key), tx);
                            focus_slot_menu(tx, slot, false, false);
                        }
                        None => dismiss_scrim(s, tx, &closers, &set),
                    }
                }),
            );
        }),
    );

    let sec_set = bind.set.clone();
    let sec_closers = active_closers.clone();
    scrim = (bind.secondary)(
        scrim,
        Rc::new(move |s: &mut AnyState, _, tx: &mut Tx| dismiss_scrim(s, tx, &sec_closers, &sec_set)),
    );

    let mid_set = bind.set.clone();
    (bind.middle)(
        scrim,
        Rc::new(move |s: &mut AnyState, tx: &mut Tx| dismiss_scrim(s, tx, &active_closers, &mid_set)),
    )
}

#[allow(clippy::too_many_arguments)]
fn wire_popup_layer(
    mut popup_group: El, menubar_key: String, layer_key: String, active_anchor: String,
    enabled_slots: Rc<[EnabledSlot]>, enabled_pos: usize, live_open: Rc<Cell<Option<usize>>>,
    active_closers: Closers, non_blocking_dismiss: bool, alt_activation: bool, bind: &ChangeBind,
) -> El {
    let esc_closers = active_closers.clone();
    let esc_set = bind.set.clone();
    let esc_anchor = active_anchor.clone();
    popup_group = (bind.escape)(
        popup_group,
        Rc::new(move |s: &mut AnyState, tx: &mut Tx| {
            dismiss_escape(s, tx, &esc_closers, &esc_set, &esc_anchor);
        }),
    );

    let key_slots = enabled_slots.clone();
    let key_closers = active_closers.clone();
    let key_set = bind.set.clone();
    let key_anchor = active_anchor;
    let key_layer_id = layer_key.clone();
    popup_group = (bind.key_layer)(
        popup_group,
        Rc::new(move |s: &mut AnyState, ev: &KeyEvent, tx: &mut Tx| {
            if alt_activation && handle_menubar_activation_key(s, ev, tx, &menubar_key, &key_slots, &live_open, &key_closers, &key_set, false) {
                return true;
            }
            if !plain(ev) {
                return false;
            }
            if ev.key == Key::Escape {
                if !tx.key_repeat() {
                    dismiss_escape(s, tx, &key_closers, &key_set, &key_anchor);
                }
                return true;
            }
            let (forward, backward) = submenu_arrows(tx);
            if ev.key == forward || ev.key == backward {
                if let Some(next) = step_enabled(key_slots.len(), enabled_pos, ev.key == forward) {
                    close_submenus(&key_closers, s);
                    let target = &key_slots[next];
                    key_set(s, Some(&target.key), tx);
                    focus_slot_menu(tx, target, true, false);
                }
                return true;
            }
            if matches!(ev.key, Key::Down | Key::Up) && !tx.focus_within(&key_layer_id) {
                focus_slot_menu(tx, &key_slots[enabled_pos], true, ev.key == Key::Up);
                return true;
            }
            false
        }),
    );

    if non_blocking_dismiss {
        let pick = bind.elements_at.clone();
        let anchors: Rc<[String]> =
            enabled_slots.iter().map(|slot| slot.anchor_key.clone()).collect();
        let any_set = bind.set.clone();
        popup_group = (bind.any_press)(
            popup_group,
            Rc::new(move |_: &mut AnyState, _, p: PointerEvent, tx: &mut Tx| {
                let layer_id = layer_key.clone();
                let anchors = anchors.clone();
                let closers = active_closers.clone();
                let set = any_set.clone();
                pick(
                    tx,
                    p.window_x,
                    p.window_y,
                    Rc::new(move |s: &mut AnyState, stack: Vec<Picked>, tx: &mut Tx| {
                        let hit_popup = stack.iter().any(|picked| {
                            picked.key() != Some(layer_id.as_str())
                                && path_has_segment(picked.path(), &layer_id)
                        });
                        let hit_trigger = stack.iter().any(|picked| {
                            picked.key().is_some_and(|k| anchors.iter().any(|a| a == k))
                        });
                        if !hit_popup && !hit_trigger {
                            close_submenus(&closers, s);
                            set(s, None, tx);
                            tx.set_keyboard_cues(false);
                            tx.clear_menu_return_focus();
                        }
                    }),
                );
            }),
        );
    }

    popup_group
}