//! Composable headless [`Menu`], [`MenuEntry`], [`MenuState`], context-menu anchoring, and
//! RTL-aware submenu keyboard helpers with zero default visual chrome.

use std::rc::Rc;

use rune::{Direction, El, HasPopup, Key, KeyEvent, Mods, PointerPress, Tx, TxHandler};

use super::dismiss::Dismiss;
use super::floating::FloatingPlacement;
use super::listbox::{Listbox, ListboxItemState, MenuItem};
use super::popover::{
    Popover, apply_opt, builder_setters, delegate_builder_methods, floating_builder_setters,
    handler_pair_setters, resolve_trigger_anchor, tx_handler_setters,
};
use crate::{
    ItemHandler, Lens, Notify, Placement, StrHandler, content_key, pin_lens, scrim_key, trigger_key,
};

/// Phase of a [`MenuState`] open/close machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MenuPhase {
    #[default]
    Closed,
    Open,
}

/// Events accepted by [`MenuState::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MenuEvent {
    /// Open the menu if closed.
    Open,
    /// Flip between closed and open (trigger press).
    Toggle,
    /// Close the menu (Escape, press outside, or picking an item).
    Close,
}

/// App-owned open and nested-submenu state for a [`Menu`] (`MenuState::default()`), following
/// [`crate::SelectState`] and [`crate::ComboboxState`].
///
/// Tracks whether the root menu is open and the currently open nested submenu path (resolved row
/// keys from outermost to innermost). Closing the menu, or transitioning from
/// [`MenuPhase::Closed`] to [`MenuPhase::Open`], clears any open submenu path so the menu always
/// reopens cleanly.
///
/// ```
/// use rune_headless::{MenuEvent, MenuPhase, MenuState};
///
/// let mut state = MenuState::new();
/// assert!(!state.is_open());
/// state.toggle();
/// assert_eq!(state.phase(), MenuPhase::Open);
/// state.open_submenu(&["export".into()]);
/// assert_eq!(state.open_submenu_path(), ["export"]);
/// state.step(MenuEvent::Close);
/// assert!(!state.is_open());
/// assert!(state.open_submenu_path().is_empty());
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct MenuState {
    phase: MenuPhase,
    open_submenu: Vec<String>,
}

impl MenuState {
    /// Creates a menu state starting closed.
    pub const fn new() -> Self {
        Self { phase: MenuPhase::Closed, open_submenu: Vec::new() }
    }

    /// Creates a menu state starting in `open`.
    pub const fn with_open(open: bool) -> Self {
        Self {
            phase: if open { MenuPhase::Open } else { MenuPhase::Closed },
            open_submenu: Vec::new(),
        }
    }

    /// Returns whether the menu is currently open.
    pub const fn is_open(&self) -> bool {
        matches!(self.phase, MenuPhase::Open)
    }

    /// Returns the current [`MenuPhase`].
    pub const fn phase(&self) -> MenuPhase {
        self.phase
    }

    /// Returns the currently open nested submenu path (resolved row keys from outermost to
    /// innermost). Empty while closed or when no submenu is open.
    pub fn open_submenu_path(&self) -> &[String] {
        &self.open_submenu
    }

    /// Returns whether the menu is open and the submenu at `full_path` (outermost to leaf) is
    /// currently open (including when a deeper descendant submenu is also open).
    pub fn is_submenu_open(&self, full_path: &[String]) -> bool {
        self.is_open() && !full_path.is_empty() && self.open_submenu.starts_with(full_path)
    }

    /// Transitions to [`MenuPhase::Open`].
    pub fn open(&mut self) {
        self.step(MenuEvent::Open);
    }

    /// Transitions to [`MenuPhase::Closed`] and clears any open submenu path.
    pub fn close(&mut self) {
        self.step(MenuEvent::Close);
    }

    /// Flips between [`MenuPhase::Closed`] and [`MenuPhase::Open`], clearing any open submenu path.
    pub fn toggle(&mut self) {
        self.step(MenuEvent::Toggle);
    }

    /// Advances the menu state machine. Closing or transitioning from [`MenuPhase::Closed`] to
    /// [`MenuPhase::Open`] clears any open submenu path so the menu always reopens cleanly.
    pub fn step(&mut self, event: MenuEvent) {
        let next = match (self.phase, event) {
            (_, MenuEvent::Open) | (MenuPhase::Closed, MenuEvent::Toggle) => MenuPhase::Open,
            (_, MenuEvent::Close) | (MenuPhase::Open, MenuEvent::Toggle) => MenuPhase::Closed,
        };
        let clear_subs = matches!(next, MenuPhase::Closed)
            || (matches!(self.phase, MenuPhase::Closed) && matches!(next, MenuPhase::Open));
        self.phase = next;
        if clear_subs {
            self.open_submenu.clear();
        }
    }

    /// Opens or closes the submenu at `full_path` (resolved row keys from outermost to leaf),
    /// returning whether the open submenu path changed.
    pub fn set_submenu_open(&mut self, full_path: &[String], open: bool) -> bool {
        let Some((leaf, parents)) = full_path.split_last() else {
            return false;
        };
        if open {
            if self.open_submenu.as_slice() == full_path {
                return false;
            }
            self.open_submenu.clear();
            self.open_submenu.extend(parents.iter().cloned());
            self.open_submenu.push(leaf.clone());
            true
        } else if self.open_submenu.len() > parents.len()
            && self.open_submenu[..parents.len()] == *parents
            && self.open_submenu[parents.len()] == *leaf
        {
            self.open_submenu.truncate(parents.len());
            true
        } else {
            false
        }
    }

    /// Opens the submenu at `full_path` (replacing any open sibling or deeper branch), returning
    /// whether the open submenu path changed.
    pub fn open_submenu(&mut self, full_path: &[String]) -> bool {
        self.set_submenu_open(full_path, true)
    }

    /// Closes the submenu at `full_path` (and any deeper descendants), returning whether the open
    /// submenu path changed.
    pub fn close_submenu(&mut self, full_path: &[String]) -> bool {
        self.set_submenu_open(full_path, false)
    }

    /// Closes the innermost open submenu (stepping back one level) and returns its key, if any.
    pub fn close_innermost_submenu(&mut self) -> Option<String> {
        self.open_submenu.pop()
    }

    /// Closes all open submenus while leaving the root menu's [`MenuPhase`] unchanged, returning
    /// whether any submenu was open.
    pub fn clear_submenus(&mut self) -> bool {
        let had = !self.open_submenu.is_empty();
        self.open_submenu.clear();
        had
    }
}

/// Submenu navigation action decoded from a plain (unmodified) [`KeyEvent`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SubmenuKeyAction {
    /// Enter the focused item's submenu (`Right` in LTR, `Left` in RTL).
    Open,
    /// Step back one submenu level (`Left` in LTR, `Right` in RTL, or `Escape`).
    Close,
}

/// Returns the `(enter, leave)` arrow keys for a submenu in text direction `dir`:
/// `(Right, Left)` in LTR and `(Left, Right)` in [`Direction::Rtl`].
pub const fn submenu_arrows(dir: Direction) -> (Key, Key) {
    match dir {
        Direction::Rtl => (Key::Left, Key::Right),
        _ => (Key::Right, Key::Left),
    }
}

/// Decodes an unmodified submenu navigation key (`Right`/`Left` mirrored in RTL, plus `Escape` to
/// step back one level).
pub fn decode_submenu_key(ev: &KeyEvent, dir: Direction) -> Option<SubmenuKeyAction> {
    if ev.mods != Mods::default() {
        return None;
    }
    let (enter, leave) = submenu_arrows(dir);
    if ev.key == enter {
        Some(SubmenuKeyAction::Open)
    } else if ev.key == leave || ev.key == Key::Escape {
        Some(SubmenuKeyAction::Close)
    } else {
        None
    }
}

/// Returns whether `ev` is an unmodified key that opens a focused submenu trigger row: the enter
/// arrow (`Right` in LTR, `Left` in RTL), `Enter`, or `Space`.
pub fn is_submenu_open_key(ev: &KeyEvent, dir: Direction) -> bool {
    ev.mods == Mods::default()
        && (ev.key == submenu_arrows(dir).0
            || ev.key == Key::Enter
            || matches!(&ev.key, Key::Text(t) if t == " "))
}

/// Returns whether `ev` is an unmodified key that closes an open submenu and returns one level:
/// the leave arrow (`Left` in LTR, `Right` in RTL) or `Escape`.
pub fn is_submenu_close_key(ev: &KeyEvent, dir: Direction) -> bool {
    ev.mods == Mods::default() && (ev.key == submenu_arrows(dir).1 || ev.key == Key::Escape)
}

/// One row entry inside a menu: an interactive item, a separator, a group label, or arbitrary
/// custom content.
///
/// Generic over the item payload `I` (defaulting to headless [`MenuItem`]) so styled component
/// libraries such as `rune-kit-core` share the same entry enum.
pub enum MenuEntry<I = MenuItem> {
    /// An interactive menu item participating in roving focus and type-ahead.
    Item(Box<I>),
    /// A non-interactive visual divider (`role="separator"`), skipped by keyboard navigation.
    Separator,
    /// A non-interactive section heading that groups following items under `role="group"`, skipped
    /// by keyboard navigation.
    Label(String),
    /// Arbitrary row content rendered directly inside the menu's row container (for example a live
    /// progress indicator or read-only status prompt), skipped by keyboard navigation.
    Custom(El),
}

impl<I> MenuEntry<I> {
    /// Wraps an item in [`MenuEntry::Item`].
    pub fn item(i: I) -> Self {
        Self::Item(Box::new(i))
    }
}

/// Creates a headless context [`Menu`] anchored at a secondary-press position.
///
/// Store the point from `El::on_secondary_press` in app state and clear it in `on_close` and item
/// callbacks. The `trigger` is treated as the target area rather than a popup button, so it is not
/// stamped with `aria-expanded`, `aria-haspopup`, or `aria-controls`.
pub fn context_menu(key: impl Into<String>, trigger: El, point: Option<PointerPress>) -> Menu {
    let mut menu = Menu::new(key).trigger(trigger).open(point.is_some());
    menu.context = true;
    match point {
        Some(p) => menu.at(p.x, p.y),
        None => menu,
    }
}

/// Composable headless menu (`role="menu"` / `role="menuitem"`) that can be rendered inline via
/// [`Menu::build`], mounted as an anchored dropdown or context menu via [`Menu::build_anchored`],
/// or pushed straight into an overlay layer via [`Menu::build_overlay`].
pub struct Menu {
    key: String,
    listbox: Listbox,
    trigger: Option<El>,
    open: bool,
    state_lens: Option<Lens<MenuState>>,
    floating: FloatingPlacement,
    anchor_rect: Option<[f32; 4]>,
    context: bool,
    wrap_trigger: bool,
    close: Option<TxHandler>,
}

impl Menu {
    /// Creates a headless menu keyed `key`.
    ///
    /// Inline menus key options as `{key}-menu-item-{id}` and anchored menus as
    /// `{key}-content-item-{id}`; item ids must be unique within the menu.
    #[inline]
    pub fn new(key: impl Into<String>) -> Self {
        Self::new_inner(key.into())
    }

    fn new_inner(key: String) -> Self {
        Self {
            listbox: Listbox::new_inner([key.as_str(), "-menu"].concat()).as_menu(),
            key,
            trigger: None,
            open: false,
            state_lens: None,
            floating: FloatingPlacement::new(Placement::BottomStart),
            anchor_rect: None,
            context: false,
            wrap_trigger: true,
            close: None,
        }
    }

    delegate_builder_methods!(
        listbox => "Listbox";
        ((bool): wrap, emit_orientation, emit_position_in_set, require_active)
        (label(label: impl Into<String>))
        (active(index: Option<usize>))
        (active_id(id: Option<&str>))
        (item(item: MenuItem))
        (items(items: impl IntoIterator<Item = MenuItem>))
        (container(container: El))
        (render_item(render: impl Fn(ListboxItemState<'_>) -> El + 'static))
        (on_active<S: 'static>(f: impl Fn(&mut S, usize) + 'static))
        (on_active_tx<S: 'static>(f: impl Fn(&mut S, usize, &mut Tx) + 'static))
        (on_active_handler(handler: Notify<usize>))
        (on_active_id<S: 'static>(f: impl Fn(&mut S, &str) + 'static))
        (on_active_id_tx<S: 'static>(f: impl Fn(&mut S, &str, &mut Tx) + 'static))
        (on_active_id_handler(handler: StrHandler))
        (on_choose<S: 'static>(f: impl Fn(&mut S, usize, &str) + 'static))
        (on_choose_tx<S: 'static>(f: impl Fn(&mut S, usize, &str, &mut Tx) + 'static))
        (on_choose_handler(handler: ItemHandler))
        (on_escape_handler(handler: TxHandler))
        (build() -> El)
    );

    /// Enables passive / hover-opened ("glanced") mode (`false` by default).
    ///
    /// Delegates to [`Listbox::passive`] and mounts anchored/overlay menus non-modally without
    /// stealing focus, using a hover-passing outside-press scrim ([`El::hover_passes_below`]) when
    /// a close handler is set. While no item is active, only unmodified axis arrow keys engage
    /// selection; once engaged, normal navigation and `Escape` dismissal apply.
    pub fn passive(mut self, passive: bool) -> Self {
        self.listbox = self.listbox.passive(passive);
        self
    }

    /// Whether [`Self::build_anchored`] wraps the trigger in a keyed `row()` anchor (`true` by
    /// default). Delegates to [`Popover::wrap_trigger`].
    pub fn wrap_trigger(mut self, wrap: bool) -> Self {
        self.wrap_trigger = wrap;
        self
    }

    /// Appends one [`MenuEntry`] (item, separator, group label, or custom row).
    ///
    /// Non-item entries are skipped by arrow keys, `Home`/`End`, `PageUp`/`PageDown`, type-ahead,
    /// item indices, and `aria-posinset`/`aria-setsize`.
    pub fn entry(mut self, entry: MenuEntry) -> Self {
        self.listbox = self.listbox.push_entry(entry);
        self
    }

    /// Appends multiple [`MenuEntry`] rows.
    pub fn entries(mut self, entries: impl IntoIterator<Item = MenuEntry>) -> Self {
        self.listbox = self.listbox.extend_entries(entries);
        self
    }

    /// Appends a non-interactive separator (`role="separator"`), skipped by keyboard navigation.
    ///
    /// Draws nothing by default; supply a custom element with [`Self::render_separator`].
    pub fn separator(self) -> Self {
        self.entry(MenuEntry::Separator)
    }

    /// Appends a non-interactive group label that wraps following items in `role="group"` with
    /// this accessible name (empty trailing labels emit no group). Skipped by keyboard navigation.
    ///
    /// Draws nothing by default; supply a custom element with [`Self::render_label`].
    pub fn group_label(self, label: impl Into<String>) -> Self {
        self.entry(MenuEntry::Label(label.into()))
    }

    /// Appends arbitrary row content directly inside the menu container, skipped by keyboard
    /// navigation and type-ahead.
    pub fn custom(self, row: El) -> Self {
        self.entry(MenuEntry::Custom(row))
    }

    /// Supplies a custom visual for each [`MenuEntry::Separator`] row (`role="separator"` is
    /// stamped automatically).
    pub fn render_separator(mut self, render: impl Fn() -> El + 'static) -> Self {
        self.listbox.render_separator = Some(Box::new(render));
        self
    }

    /// Supplies a custom visual for each [`MenuEntry::Label`] row (marked `a11y_hidden` while the
    /// enclosing `role="group"` carries the label text).
    pub fn render_label(mut self, render: impl Fn(&str) -> El + 'static) -> Self {
        self.listbox.render_label = Some(Box::new(render));
        self
    }

    /// Installs a pre-erased [`ItemHandler`] called when an enabled item with
    /// `has_popup(HasPopup::Menu)` is opened via the enter arrow (`Right` in LTR, `Left` in RTL),
    /// `Enter`, idle `Space`, or press.
    pub fn on_open_submenu_handler(mut self, handler: ItemHandler) -> Self {
        self.listbox.on_open_submenu = Some(handler);
        self
    }

    /// Installs a pre-erased [`TxHandler`] called when the leave arrow (`Left` in LTR, `Right` in
    /// RTL) or `Escape` is pressed to close this submenu and step back one level.
    pub fn on_close_submenu_handler(mut self, handler: TxHandler) -> Self {
        self.listbox.on_close_submenu = Some(handler);
        self
    }

    handler_pair_setters!(cast:
        on_open_submenu, on_open_submenu_tx => on_open_submenu_handler(i: usize, id: &str);
    );

    tx_handler_setters!(
        on_close_submenu,
        on_close_submenu_tx,
        on_close_submenu_handler,
        "Called when the leave arrow (Left in LTR, Right in RTL) or Escape closes this submenu."
    );

    floating_builder_setters!(trigger: trigger);
    floating_builder_setters!(placement: floating);
    builder_setters!((some: on_close_handler => close: TxHandler));
    tx_handler_setters!(
        on_close,
        on_close_tx,
        on_close_handler,
        "Called when the anchored menu is dismissed via Escape or outside press."
    );

    /// Controls whether the menu overlay is mounted manually (clears any prior
    /// [`Self::open_state`] / [`Self::open_state_lens`] binding; last call wins).
    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self.state_lens = None;
        self
    }

    /// Binds this menu's open/close lifecycle to an app-owned [`MenuState`].
    ///
    /// Pressing a non-context trigger toggles the state, and dismissing via `Escape` or outside
    /// press closes it (clearing any open submenu path) before invoking any explicit
    /// [`Self::on_close`] observer.
    pub fn open_state<S: 'static>(
        self,
        state: &MenuState,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut MenuState + 'static,
    ) -> Self {
        let lens = Rc::new(pin_lens(move |s| access(s.downcast::<S>())));
        self.open_state_lens(state, lens)
    }

    /// Like [`Self::open_state`], accepting a pre-erased [`Lens<MenuState>`].
    pub fn open_state_lens(mut self, state: &MenuState, lens: Lens<MenuState>) -> Self {
        self.open = state.is_open();
        self.state_lens = Some(lens);
        self
    }

    /// Anchors the menu at window point `(x, y)` (for context menus) via
    /// [`FloatingPlacement::apply_rect`] with a `0.0` pt gap, treating any trigger as the target
    /// area rather than a popup button.
    pub fn at(mut self, x: f32, y: f32) -> Self {
        self.anchor_rect = Some([x, y, 0.0, 0.0]);
        self.context = true;
        self.floating = self.floating.gap(0.0);
        self
    }

    /// Anchors the menu to an explicit window-point rectangle `[x, y, w, h]` via
    /// [`FloatingPlacement::apply_rect`], preserving the configured placement and gap.
    pub fn anchor_rect(mut self, rect: [f32; 4]) -> Self {
        self.anchor_rect = Some(rect);
        self
    }

    /// Wires `expanded`, `has_popup(Menu)`, and (while `open` is `true`) `controls` onto a menu
    /// trigger element.
    ///
    /// Keeps `self.listbox.key` (`{key}-menu` by default) for inline menus and split-overlay
    /// callers such as `rune-kit-core`. When passed to [`Self::build_anchored`], `Popover`
    /// replaces `controls` (single `Option<Box<str>>`) with `{key}-content` while open.
    pub fn wire_trigger(&self, trigger: El) -> El {
        let t = trigger
            .expanded(self.open)
            .has_popup(HasPopup::Menu)
            .press_on_return();
        if self.open { t.controls(self.listbox.key.clone()) } else { t }
    }

    fn compose_close(lens: Option<Lens<MenuState>>, user: Option<TxHandler>) -> Option<TxHandler> {
        let Some(lens) = lens else {
            return user;
        };
        Some(TxHandler::from_erased(move |mut s, tx| {
            let changed = {
                let st = lens(s.reborrow());
                let had = st.is_open() || !st.open_submenu_path().is_empty();
                st.close();
                had
            };
            if let Some(cb) = &user {
                if changed {
                    tx.chain_step(|tx| cb.call(s, tx));
                } else {
                    cb.call(s, tx);
                }
            }
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn mount_overlay(
        key: &str,
        mut listbox: Listbox,
        floating: FloatingPlacement,
        anchor_rect: Option<[f32; 4]>,
        anchor_key: &str,
        return_focus: bool,
        close: Option<TxHandler>,
        layer: &mut Vec<El>,
    ) {
        let panel_key = content_key(key);
        let passive = listbox.passive;
        if passive && listbox.on_escape.is_none() {
            listbox.on_escape = close.clone();
        }
        listbox.key = panel_key.clone();
        let mut surface = listbox.build().key(panel_key).role("menu");
        if return_focus {
            surface = surface.focus_return(anchor_key);
        }
        if let Some(handler) = close {
            let dismiss = if passive {
                Dismiss::outside_only_handler(scrim_key(key), handler).hover_passes_below(true)
            } else {
                Dismiss::modal_handler(scrim_key(key), handler)
            };
            surface = dismiss.mount_anchored(surface, anchor_key, layer);
        }
        let anchored = match anchor_rect {
            Some(rect) => floating.apply_rect(surface, rect),
            None => floating.apply(surface, anchor_key),
        };
        layer.push(anchored);
    }

    /// Pushes only the open menu's anchored modal overlay (and optional dismiss scrim) into
    /// `layer`, without returning a trigger wrapper. Does nothing while closed.
    ///
    /// Anchors to [`Self::at`] / [`Self::anchor_rect`] when set, otherwise to `{key}-trigger`.
    pub fn build_overlay(self, layer: &mut Vec<El>) {
        if !self.open {
            return;
        }
        let anchor_key = trigger_key(&self.key);
        let close = Self::compose_close(self.state_lens, self.close);
        let return_focus = self.anchor_rect.is_none() || self.trigger.is_some();
        Self::mount_overlay(
            &self.key,
            self.listbox,
            self.floating,
            self.anchor_rect,
            &anchor_key,
            return_focus,
            close,
            layer,
        );
    }

    /// Builds the trigger in place and mounts the menu as an anchored modal overlay in `layer`
    /// while `open` is true.
    pub fn build_anchored(mut self, layer: &mut Vec<El>) -> El {
        let close = Self::compose_close(self.state_lens.clone(), self.close.take());
        let trigger = if !self.context
            && let Some(lens) = self.state_lens.take()
        {
            self.trigger.take().map(|t| {
                t.chain_on_press(TxHandler::from_erased(move |s, _| {
                    lens(s).toggle();
                }))
            })
        } else {
            self.trigger.take()
        };

        if self.context || self.anchor_rect.is_some() {
            let panel_key = content_key(&self.key);
            let has_trigger = trigger.is_some();
            let trigger = trigger.map(|mut t| {
                if !self.context {
                    t = t.expanded(self.open).has_popup(HasPopup::Menu);
                    if self.open {
                        t = t.controls(panel_key);
                    }
                }
                t
            });
            let (anchor_key, anchor) =
                resolve_trigger_anchor(&self.key, self.wrap_trigger, trigger);
            if self.open {
                Self::mount_overlay(
                    &self.key,
                    self.listbox,
                    self.floating,
                    self.anchor_rect,
                    &anchor_key,
                    has_trigger,
                    close,
                    layer,
                );
            }
            return anchor;
        }

        let passive = self.listbox.passive;
        if passive && self.listbox.on_escape.is_none() {
            self.listbox.on_escape = close.clone();
        }
        self.listbox.key = content_key(&self.key);
        let mut pop = Popover::new(self.key.clone())
            .open(self.open)
            .floating(self.floating)
            .role("menu")
            .has_popup(Some(HasPopup::Menu))
            .wrap_trigger(self.wrap_trigger)
            .modal(!passive);
        apply_opt!(pop; trigger => trigger);
        if let Some(handler) = close {
            pop = if passive {
                pop.dismiss(
                    Dismiss::outside_only_handler(scrim_key(&self.key), handler)
                        .hover_passes_below(true),
                )
            } else {
                pop.on_close_handler(handler)
            };
        }
        if self.open {
            pop = pop.content(self.listbox.build());
        }
        pop.build(layer)
    }
}

#[cfg(test)]
#[path = "menu_tests.rs"]
mod tests;
