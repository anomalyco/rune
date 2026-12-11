//! Coordinated horizontal menu bar (`role="menubar"`) for non-modal hover-switching [`Menu`]s.
//!
//! Unlike a standalone [`Menu::on_close`], which mounts a blocking modal trap over the window,
//! [`Menubar`] coordinates a contiguous row of menu triggers so hovering or clicking any enabled
//! sibling trigger immediately switches menus while an outside click still dismisses and swallows
//! by default (matching native Win32, GTK and macOS menu bars).

#[cfg(test)]
mod compact_tests;
mod input;
mod native;
#[cfg(test)]
mod split_tests;

pub use native::{MenubarState, native_menu_bar};

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use rune::{El, HasPopup, Tx, TxHandler, el, row};

use self::input::{ChangeBind, build_scrim, wire_compact_trigger, wire_popup_layer, wire_trigger};
use super::super::overlay::{scrim_key, trigger_key};
use super::super::popover::anchored;
use super::access_key::{
    EnabledSlot, access_key_text, default_alt_activation, handle_closed_menubar_key,
    handle_menubar_activation_key, normalize_access_key,
};
use super::{AnyState, Closers, Menu, close_submenus, open_submenus};
use crate::{Button, ButtonVariant, ControlSize, Kit, headless};

/// Default horizontal spacing between menubar triggers, in points.
const DEFAULT_GAP: f32 = 2.0;

/// Minimum tracked-entry count before sweeping dead menubars on insertion.
const MAX_TRACKED_MENUBARS: usize = 64;

pub(super) type OpenChangeFn = Rc<dyn Fn(&mut AnyState, Option<&str>, &mut Tx)>;

/// Live per-runtime menubar state shared across [`Menubar::build_triggers`] and
/// [`Menubar::build_overlay`] so trigger handlers inside a `rune::memo` subtree always see the
/// open menu's active controlled submenus and resolved `focus_return` target.
#[derive(Default)]
pub(super) struct MenubarShared {
    pub(super) live_open: Cell<Option<usize>>,
    active_closers: RefCell<Option<Closers>>,
    active_return_to: RefCell<Option<String>>,
    overlay_commit: Cell<Option<u64>>,
}

impl MenubarShared {
    fn sync_overlay(
        &self,
        active_idx: Option<usize>,
        closers: &Closers,
        return_to: Option<String>,
        commit: u64,
    ) {
        self.live_open.set(active_idx);
        *self.active_closers.borrow_mut() = (!closers.is_empty()).then(|| closers.clone());
        *self.active_return_to.borrow_mut() = return_to;
        self.overlay_commit.set(Some(commit));
    }

    fn sync_triggers(
        &self,
        active_idx: Option<usize>,
        closers: &Closers,
        return_to: Option<String>,
        commit: u64,
    ) {
        if self.overlay_commit.get() == Some(commit) {
            return;
        }
        let switched = self.live_open.replace(active_idx) != active_idx;
        if active_idx.is_none() || switched || !closers.is_empty() {
            *self.active_closers.borrow_mut() = (!closers.is_empty()).then(|| closers.clone());
        }
        if active_idx.is_none() || switched || return_to.is_some() {
            *self.active_return_to.borrow_mut() = return_to;
        }
    }

    fn clear_overlay(&self, commit: u64) {
        self.live_open.set(None);
        *self.active_closers.borrow_mut() = None;
        *self.active_return_to.borrow_mut() = None;
        self.overlay_commit.set(Some(commit));
    }

    pub(super) fn active_return_to(&self) -> Option<String> {
        self.active_return_to.borrow().clone()
    }

    pub(super) fn close_submenus(&self, s: &mut AnyState, tx: &mut Tx) {
        let closers = self.active_closers.borrow_mut().take();
        if let Some(closers) = closers {
            close_submenus(&closers, s, tx);
        }
    }

    pub(super) fn close_innermost_submenu(&self, s: &mut AnyState, tx: &mut Tx) -> bool {
        let innermost = {
            let mut slot = self.active_closers.borrow_mut();
            let Some(closers) = slot.as_ref() else {
                return false;
            };
            let Some((last, rest)) = closers.split_last() else {
                *slot = None;
                return false;
            };
            let last = last.clone();
            let next = (!rest.is_empty()).then(|| Closers::from(rest));
            *slot = next;
            last
        };
        innermost(s, false, tx);
        true
    }
}

struct MenubarStore {
    bars: HashMap<String, Weak<MenubarShared>>,
    prune_at: usize,
}

impl Default for MenubarStore {
    fn default() -> Self {
        Self { bars: HashMap::new(), prune_at: MAX_TRACKED_MENUBARS }
    }
}

impl MenubarStore {
    fn sweep_dead(&mut self) {
        self.bars.retain(|_, shared| shared.strong_count() > 0);
        self.prune_at = self.bars.len().saturating_mul(2).max(MAX_TRACKED_MENUBARS);
    }
}

fn rest_menubar_store(store: &mut MenubarStore, _commit_gen: u64) {
    store.sweep_dead();
}

fn menubar_store() -> Rc<RefCell<MenubarStore>> {
    rune::runtime_slot(MenubarStore::default, Some(rest_menubar_store))
}

fn menubar_shared(key: &str) -> Rc<MenubarShared> {
    let store = menubar_store();
    let mut store = store.borrow_mut();
    if let Some(existing) = store.bars.get(key).and_then(Weak::upgrade) {
        return existing;
    }
    if store.bars.len() >= store.prune_at {
        store.sweep_dead();
    }
    let created = Rc::new(MenubarShared::default());
    store.bars.insert(key.to_owned(), Rc::downgrade(&created));
    created
}

fn clear_menubar_shared(key: &str, commit: u64) {
    let store = menubar_store();
    let store = store.borrow();
    if let Some(shared) = store.bars.get(key).and_then(Weak::upgrade) {
        shared.clear_overlay(commit);
    }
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
    compact_trigger: Option<El>,
    open: Option<String>,
    change: Option<ChangeBind>,
    gap: f32,
    control_size: ControlSize,
    non_blocking_dismiss: bool,
    wheel_dismiss_outside: bool,
    alt_activation: bool,
    show_access_keys: Option<bool>,
    focus_return: Option<String>,
    pub(super) shortcut_eager: Option<rune::KeyHandler>,
    pub(super) shortcut_fallback: Option<rune::KeyHandler>,
}

impl Menubar {
    /// Creates an empty menu bar identified by `key`.
    ///
    /// Sub-elements use keys `{key}-scrim` (when open with blocking dismissal), `{key}-layer`
    /// (the active menu overlay group), `{menu_key}-trigger` (each slot's anchor wrapper, or
    /// `{key}-trigger` when [`Self::compact_trigger`] is set), and `{menu_key}-menu` (the open
    /// menu surface).
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            label: None,
            slots: Vec::new(),
            compact_trigger: None,
            open: None,
            change: None,
            gap: DEFAULT_GAP,
            control_size: ControlSize::Regular,
            non_blocking_dismiss: false,
            wheel_dismiss_outside: false,
            alt_activation: default_alt_activation(),
            show_access_keys: None,
            focus_return: None,
            shortcut_eager: None,
            shortcut_fallback: None,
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

    /// Collapses top-level [`MenubarMenu`] slots behind a single compact trigger element anchored
    /// at `{key}-trigger` instead of rendering one trigger per slot.
    ///
    /// Preserves the custom element's key and accessible label while attaching `role="menuitem"`,
    /// `aria-haspopup="menu"`, `aria-expanded`, `aria-controls`, press toggling, and keyboard
    /// activation (`Enter`/`Space`/`Down`/`Up`, plus `Alt`/`F10`/`Alt+<key>` when
    /// [`Self::alt_activation`] is enabled). Once opened, `Left`/`Right` cycle across enabled
    /// top-level menus (wrapping, skipping disabled slots, and honoring open submenus and RTL)
    /// while anchoring each open menu to `{key}-trigger`.
    ///
    /// When pairing [`Self::build_triggers`] and [`Self::build_overlay`], call `compact_trigger`
    /// on both builders so the overlay anchors to `{key}-trigger`.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::{Button, Kit, Menu, MenuItem, Menubar, MenubarMenu};
    ///
    /// let k = Kit::neutral(true);
    /// let btn = Button::new("Menu").build(&k).key("compact-menu-btn");
    /// let _bar = Menubar::new("app-menubar")
    ///     .compact_trigger(btn)
    ///     .menu(MenubarMenu::new("File", Menu::new("file").item(MenuItem::new("New"))));
    /// ```
    pub fn compact_trigger(mut self, trigger: El) -> Self {
        self.compact_trigger = Some(trigger);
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

    /// Element key to receive focus when an open menu closes ([`El::focus_return`](rune::El::focus_return)),
    /// such as a text editor that was active before the user opened a menubar menu.
    ///
    /// When unset or blank, falls back to the active menu's [`Menu::focus_return`] (if set) and
    /// otherwise to that menu's trigger anchor key (`{menu_key}-trigger`, or `{key}-trigger` in
    /// [`Self::compact_trigger`] mode).
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::Menubar;
    ///
    /// let _bar = Menubar::new("app-menubar").focus_return("editor");
    /// ```
    pub fn focus_return(mut self, key: impl Into<String>) -> Self {
        self.focus_return = crate::nonblank(key);
        self
    }

    fn plan(&self, sync: PlanSync) -> MenubarPlan {
        let active_idx = self.open.as_deref().and_then(|open| {
            self.slots.iter().position(|slot| !slot.disabled && slot.menu.key == open)
        });
        let compact_anchor = self.compact_trigger.is_some().then(|| trigger_key(&self.key));
        let enabled_slots: Rc<[EnabledSlot]> = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.disabled)
            .map(|(i, s)| {
                let mut slot = EnabledSlot::from_menu(i, &s.menu, s.access_key);
                if let Some(anchor) = &compact_anchor {
                    slot.anchor_key = anchor.clone();
                }
                slot
            })
            .collect();
        let mut open_subs = Vec::new();
        if let Some(idx) = active_idx {
            open_submenus(&self.slots[idx].menu.entries, &mut open_subs);
        }
        let active_closers: Closers = open_subs.into();
        let active_return_to = active_idx.map(|idx| {
            let slot = &self.slots[idx];
            slot.menu
                .focus_return
                .as_deref()
                .or(self.focus_return.as_deref())
                .map_or_else(
                    || compact_anchor.clone().unwrap_or_else(|| trigger_key(&slot.menu.key)),
                    str::to_owned,
                )
        });
        let shared = menubar_shared(&self.key);
        let commit = rune::runtime_commit_generation();
        match sync {
            PlanSync::Full | PlanSync::Overlay => {
                shared.sync_overlay(active_idx, &active_closers, active_return_to, commit);
            }
            PlanSync::Triggers => {
                shared.sync_triggers(active_idx, &active_closers, active_return_to, commit);
            }
        }
        MenubarPlan {
            active_idx,
            enabled_slots,
            active_closers,
            shared,
        }
    }

    fn triggers_el(&mut self, k: &Kit, plan: &MenubarPlan) -> El {
        let mut h_bar = headless::Listbox::new(self.key.clone())
            .as_menubar()
            .container(row().center_y().gap(self.gap));
        if let Some(label) = self.label.take() {
            h_bar = h_bar.label(label);
        }
        let mut bar = h_bar.build();

        if let Some(compact) = self.compact_trigger.take() {
            let is_open = plan.active_idx.is_some();
            let first_slot = plan.enabled_slots.first().cloned();
            let active_menu_key = plan
                .active_idx
                .and_then(|idx| plan.enabled_slots.iter().find(|s| s.slot_idx == idx))
                .or(first_slot.as_ref())
                .map(|s| s.menu_key.clone());
            let anchor_key = trigger_key(&self.key);
            let mut h_trigger = headless::MenuItem::new(&self.key, "")
                .expanded(is_open)
                .has_popup(HasPopup::Menu)
                .disabled(first_slot.is_none())
                .visual(compact);
            if let Some(menu_key) = active_menu_key {
                h_trigger = h_trigger.controls(menu_key);
            }
            let mut trigger = h_trigger.build_menu_item_unkeyed(false);

            if let (Some(info), Some(bind)) = (first_slot, self.change.as_ref()) {
                let return_to = self.slots[info.slot_idx]
                    .menu
                    .focus_return
                    .as_deref()
                    .or(self.focus_return.as_deref())
                    .map_or_else(|| anchor_key.clone(), str::to_owned);
                trigger = wire_compact_trigger(trigger, info, return_to, &plan.shared, bind);
            }

            // Use `role("none")` on the anchor wrapper so the compact `role="menuitem"` trigger
            // appears as a direct accessible child of `role="menubar"` while keeping
            // `{key}-trigger` available for anchoring, hit-testing, and focus return.
            bar = bar.child(row().key(anchor_key).role("none").child(trigger));
        } else {
            let show_cues = self.show_access_keys.unwrap_or_else(rune::runtime::keyboard_cues_visible);
            let mut enabled_cursor = 0usize;
            for (idx, slot) in self.slots.iter_mut().enumerate() {
                let is_open = plan.active_idx == Some(idx);
                let slot_info = if slot.disabled {
                    None
                } else {
                    let info = plan.enabled_slots[enabled_cursor].clone();
                    enabled_cursor += 1;
                    Some(info)
                };
                let anchor_key = slot_info.as_ref().map_or_else(|| trigger_key(&slot.menu.key), |i| i.anchor_key.clone());
                let menu_key = slot_info.as_ref().map(|i| i.menu_key.clone());
                let a11y_name = slot.a11y_label.as_deref().unwrap_or(&slot.label);
                let help = slot.help.take();
                let custom_trigger = slot.trigger.take().or_else(|| slot.menu.trigger.take());
                let trigger = match custom_trigger {
                    Some(mut custom) => {
                        if let Some(help) = help { custom = custom.help(help); }
                        custom
                    }
                    None => {
                        let cue_lbl = (show_cues && slot.access_key.is_some()).then(|| slot.label.clone());
                        let mut btn = Button::new(slot.label.clone()).variant(ButtonVariant::Ghost)
                            .control_size(self.control_size).expanded(is_open).disabled(slot.disabled);
                        if let (Some(lbl), Some(ak)) = (cue_lbl, slot.access_key) {
                            btn = btn.label_with(move |f, ink| access_key_text(lbl, Some(ak), true, f, ink, false));
                        }
                        if let Some(help) = help { btn = btn.help(help); }
                        btn.build(k).key(format!("{}-button", slot.menu.key))
                    }
                };
                let mut h_trigger = headless::MenuItem::new(&slot.menu.key, a11y_name)
                    .expanded(is_open)
                    .has_popup(HasPopup::Menu)
                    .disabled(slot.disabled)
                    .visual(trigger);
                if let Some(menu_key) = menu_key {
                    h_trigger = h_trigger.controls(menu_key);
                }
                let mut trigger = h_trigger.build_menu_item_unkeyed(false);

                if let (Some(info), Some(bind)) = (slot_info, self.change.as_ref()) {
                    let slot_return = slot
                        .menu
                        .focus_return
                        .as_deref()
                        .or(self.focus_return.as_deref())
                        .map_or_else(|| anchor_key.clone(), str::to_owned);
                    trigger = wire_trigger(trigger, info, slot_return, idx, &plan.shared, bind);
                }

                // Use `role("none")` on the anchor wrapper so `role="menuitem"` triggers appear as
                // direct accessible children of `role="menubar"` while keeping `{menu_key}-trigger`
                // available for anchoring, hit-testing, and focus return.
                bar = bar.child(row().key(anchor_key).role("none").child(trigger));
            }
        }

        if self.alt_activation && let Some(bind) = &self.change && !plan.enabled_slots.is_empty() {
            let (mk, sl, sh, st) = (
                self.key.clone(),
                plan.enabled_slots.clone(),
                plan.shared.clone(),
                bind.set.clone(),
            );
            bar = (bind.menu_bar_key)(bar, Rc::new(move |s, ev, tx| handle_menubar_activation_key(s, ev, tx, &mk, &sl, &sh, &st, true)));
            let (sl, sh, st) = (plan.enabled_slots.clone(), plan.shared.clone(), bind.set.clone());
            bar = (bind.key)(bar, Rc::new(move |s, ev, tx| handle_closed_menubar_key(s, ev, tx, &sl, &sh.live_open, &st)));
            let sh = plan.shared.clone();
            bar = bar.on_focus_within_change_any(move |within, tx| if !within && sh.live_open.get().is_none() { tx.set_keyboard_cues(false); tx.clear_menu_return_focus(); });
        }
        if let Some(eager) = self.shortcut_eager.take() {
            bar = bar.on_menu_shortcut_handler(eager);
        }
        if let Some(fallback) = self.shortcut_fallback.take() {
            bar = bar.on_menu_shortcut_fallback_handler(fallback);
        }

        bar
    }

    fn overlay_el(mut self, k: &Kit, layer: &mut Vec<El>, plan: MenubarPlan) {
        let Some(active_idx) = plan.active_idx else {
            return;
        };
        let Some(enabled_pos) = plan.enabled_slots.iter().position(|slot| slot.slot_idx == active_idx) else {
            return;
        };
        let anchor_key = plan.enabled_slots[enabled_pos].anchor_key.clone();
        let mut slot = self.slots.swap_remove(active_idx);
        let a11y_name = slot.a11y_label.take().unwrap_or(slot.label);
        let mut menu = slot.menu;
        if menu.label.is_none() { menu.label = crate::nonblank(a11y_name); }
        if menu.show_access_keys.is_none() { menu.show_access_keys = self.show_access_keys; }
        let (return_to, explicit_focus_return) = match menu.focus_return.take().or(self.focus_return) {
            Some(key) => (key, true),
            None => (anchor_key.clone(), false),
        };
        let placement = menu.placement;
        let gutter = menu.gutter;
        let mut subs = Vec::new();
        let surface = shield_surface(menu.surface(k, &plan.active_closers, &mut subs));
        let layer_key = format!("{}-layer", self.key);

        if let Some(bind) = &self.change
            && !self.non_blocking_dismiss
        {
            let scrim = build_scrim(
                scrim_key(&self.key),
                self.key.clone(),
                anchor_key.clone(),
                return_to.clone(),
                explicit_focus_return,
                plan.enabled_slots.clone(),
                plan.shared.clone(),
                self.wheel_dismiss_outside,
                bind,
            );
            layer.push(scrim);
        }

        // Attach focus_return to the popup layer so selecting or dismissing from an open
        // controlled submenu (mounted as a sibling of the root menu surface) shares the same
        // return target / keyboard_focus_only drop semantics instead of falling back to a
        // random background control.
        let mut popup_group = el()
            .key(layer_key.clone())
            .role("none")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .focus_return(return_to.clone())
            .child(anchored(k, surface, &anchor_key, placement, gutter))
            .children(subs.into_iter().map(shield_surface));

        if let Some(bind) = &self.change {
            popup_group = wire_popup_layer(
                popup_group, self.key, layer_key, return_to, plan.enabled_slots,
                enabled_pos, plan.shared, self.non_blocking_dismiss, self.alt_activation, bind,
            );
        }

        layer.push(popup_group);
    }

    /// Builds only the `role="menubar"` trigger row without mounting the dismiss scrim or open
    /// menu overlay, for pairing with [`Self::build_overlay`] using the same `key`, slots, `open`,
    /// and `on_open_change` / `on_open_change_tx` when triggers sit inside a clipped or
    /// `rune::memo` subtree (such as a custom window titlebar) and overlays mount at the window
    /// root (matching [`Menu::build_trigger`], [`crate::Select::build_trigger`],
    /// [`crate::Popover::build_trigger`], and [`crate::Combobox::build_trigger`]).
    pub fn build_triggers(mut self, k: &Kit) -> El {
        let plan = self.plan(PlanSync::Triggers);
        self.triggers_el(k, &plan)
    }

    /// Pushes only the active dismiss scrim (`{key}-scrim`, unless [`Self::non_blocking_dismiss`]
    /// is `true`) and open menu overlay group (`{key}-layer`, anchoring `{menu_key}-menu` to
    /// `{menu_key}-trigger`, or `{key}-trigger` in [`Self::compact_trigger`] mode, plus any open
    /// submenus) into `layer`. Does nothing while closed or
    /// when `open` matches no enabled slot. Pair with [`Self::build_triggers`] using the same
    /// `key`, slots, `open`, and `on_open_change` / `on_open_change_tx` (matching
    /// [`Menu::build_overlay`], [`crate::Select::build_overlay`],
    /// [`crate::Popover::build_overlay`], and [`crate::Combobox::build_overlay`]).
    pub fn build_overlay(self, k: &Kit, layer: &mut Vec<El>) {
        if self.open.is_none() {
            clear_menubar_shared(&self.key, rune::runtime_commit_generation());
            return;
        }
        let plan = self.plan(PlanSync::Overlay);
        self.overlay_el(k, layer, plan);
    }

    /// Builds the `role="menubar"` row and pushes the active dismiss layer and open menu surface
    /// (plus any open submenus) into `layer`.
    pub fn build(mut self, k: &Kit, layer: &mut Vec<El>) -> El {
        let plan = self.plan(PlanSync::Full);
        let bar = self.triggers_el(k, &plan);
        self.overlay_el(k, layer, plan);
        bar
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlanSync {
    Triggers,
    Overlay,
    Full,
}

struct MenubarPlan {
    active_idx: Option<usize>,
    enabled_slots: Rc<[EnabledSlot]>,
    active_closers: Closers,
    shared: Rc<MenubarShared>,
}
