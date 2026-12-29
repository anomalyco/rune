//! Menu item builder and metadata helpers for [`super::Menu`].

mod render;

use std::rc::Rc;

use rune::{BoolHandler, El, Icon, Tx, TxHandler};

use super::super::overlay::Placement;
use super::MenuEntry;
use super::access_key::{MnemonicAction, MnemonicTarget, normalize_access_key};
use super::state::MenuCloser;
use super::wiring::{Closers, SetOpen};
use crate::{Keybind, State};

pub struct MenuItem {
    key: Option<String>,
    label: String,
    access_key: Option<char>,
    a11y_label: Option<String>,
    a11y_description: Option<String>,
    icon: Option<&'static Icon>,
    lead: Option<El>,
    shortcut: Option<String>,
    display_shortcut: Option<String>,
    shortcut_keybind: Option<Keybind>,
    auto_keycaps: Option<Vec<String>>,
    badge: Option<String>,
    description: Option<String>,
    help: Option<String>,
    danger: bool,
    /// Checkbox and radio items: whether the indicator shows.
    checked: Option<bool>,
    /// True when [`Self::checked`] represents a `menuitemradio` rather than `menuitemcheckbox`.
    radio: bool,
    /// Persistent selected row fill distinct from hover highlight and `checked`.
    selected: bool,
    /// Marks `aria-disabled="true"` while keeping the row focusable in arrow roving.
    aria_disabled: bool,
    /// Wrap long labels onto multiple lines instead of truncating.
    wrap: bool,
    pub(super) sub: Option<(Vec<MenuEntry>, bool)>,
    pub(super) auto_sub: bool,
    pub(super) close_on_pick: bool,
    sub_placement: Placement,
    sub_gutter: f32,
    sub_min_width: f32,
    pub(super) sub_toggle: Option<SetOpen>,
    state: State,
    pub(super) selects: Vec<TxHandler>,
    hovers: Vec<BoolHandler>,
}

impl MenuItem {
    #[inline]
    pub fn new(label: impl Into<String>) -> MenuItem {
        Self::new_inner(label.into())
    }

    fn new_inner(label: String) -> MenuItem {
        MenuItem {
            key: None,
            label,
            access_key: None,
            a11y_label: None,
            a11y_description: None,
            icon: None,
            lead: None,
            shortcut: None,
            display_shortcut: None,
            shortcut_keybind: None,
            auto_keycaps: None,
            badge: None,
            description: None,
            help: None,
            danger: false,
            checked: None,
            radio: false,
            selected: false,
            aria_disabled: false,
            wrap: false,
            sub: None,
            auto_sub: false,
            close_on_pick: true,
            sub_placement: Placement::RightStart,
            sub_gutter: 0.0,
            sub_min_width: 160.0,
            sub_toggle: None,
            state: State::Rest,
            selects: Vec::new(),
            hovers: Vec::new(),
        }
    }
    /// Explicit element key for this item row instead of the default positional
    /// `{menu_key}-item{i}`, so inserting or removing rows above it preserves focus and its
    /// submenu anchors to `k`. Blank values fall back to the positional key.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::MenuItem;
    ///
    /// let _item = MenuItem::new("Save").key("save");
    /// ```
    pub fn key(mut self, k: impl Into<String>) -> Self {
        let k = k.into();
        self.key = (!k.trim().is_empty()).then_some(k);
        self
    }
    /// Accessible name for this item (ARIA `aria-label`) distinct from the drawn text passed to
    /// [`Self::new`], for example when the visible label is truncated or abbreviated. Also used
    /// for menu typeahead and as the default accessible name of an open submenu. Blank values
    /// fall back to the drawn label.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::MenuItem;
    ///
    /// let _item = MenuItem::new("…/menu.rs").a11y_label("crates/rune-kit/src/overlays/menu.rs");
    /// ```
    pub fn a11y_label(mut self, l: impl Into<String>) -> Self {
        self.a11y_label = crate::nonblank(l);
        self
    }
    /// Accessible description (ARIA description) exposed to assistive technology without rendering
    /// a visible second line of text under the label. Overrides [`Self::description`] in the
    /// accessibility tree when both are set; blank values clear it.
    pub fn a11y_description(mut self, d: impl Into<String>) -> Self {
        self.a11y_description = crate::nonblank(d);
        self
    }
    /// A 14 point icon before the label.
    pub fn icon(mut self, i: &'static Icon) -> Self {
        self.icon = Some(i);
        self
    }
    /// Anything before the label (an avatar, …).
    pub fn lead(mut self, e: El) -> Self {
        self.lead = Some(e);
        self
    }
    pub fn shortcut(mut self, s: impl Into<String>) -> Self {
        self.shortcut = Some(s.into());
        self
    }
    /// Renders a styled [`Keybind`] chip in the trailing shortcut slot (hidden from assistive
    /// technology so no nested `role="group"` appears inside `role="menuitem"`, while exposing the
    /// joined keycap text via `aria-keyshortcuts` unless [`Self::shortcut`] is also set).
    pub fn shortcut_keybind(mut self, keybind: Keybind) -> Self {
        self.shortcut_keybind = Some(keybind);
        self
    }
    pub(crate) fn with_shortcut_hint(mut self, hint: &str) -> Self {
        self.display_shortcut = (!hint.is_empty()).then(|| hint.to_owned());
        self
    }
    pub(super) fn with_auto_keycaps(mut self, keycaps: Vec<String>) -> Self {
        self.auto_keycaps = (!keycaps.is_empty()).then_some(keycaps);
        self
    }
    pub fn badge(mut self, b: impl Into<String>) -> Self {
        self.badge = Some(b.into());
        self
    }
    /// A faint second line under the label, such as what a choice does. The item grows to fit it.
    pub fn description(mut self, d: impl Into<String>) -> Self {
        self.description = Some(d.into());
        self
    }
    /// Tooltip text shown after the hover delay ([`El::help`](rune::El::help)), for example to
    /// show a truncated label in full or an extra hint. Also supplies the accessible description
    /// when neither [`Self::a11y_description`], [`Self::description`], nor [`Self::badge`] is set
    /// (unless it repeats the item's label). Blank values leave no tooltip.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::MenuItem;
    ///
    /// let _item = MenuItem::new("…/menu.rs").help("crates/rune-kit/src/overlays/menu.rs");
    /// ```
    pub fn help(mut self, text: impl Into<String>) -> Self {
        self.help = crate::nonblank(text);
        self
    }
    /// A destructive choice: the label and icon take the danger ink.
    pub fn danger(mut self, on: bool) -> Self {
        self.danger = on;
        self
    }
    /// A checkbox item (`role="menuitemcheckbox"`), showing the check when `on`.
    pub fn checked(mut self, on: bool) -> Self {
        self.checked = Some(on);
        self.radio = false;
        self
    }
    /// A mutually exclusive radio item (`role="menuitemradio"`), showing a centred 6 pt dot inside
    /// the 16 pt indicator slot when `on`.
    pub fn radio(mut self, on: bool) -> Self {
        self.checked = Some(on);
        self.radio = true;
        self
    }
    /// Marks this item as currently selected with a persistent row fill (configurable via
    /// [`MenuMetrics::selected_fill`](crate::MenuMetrics::selected_fill) or
    /// [`Menu::selected_fill`]), distinct from transient hover/keyboard highlight (`State::Hover`)
    /// and checkbox/radio [`Self::checked`] / [`Self::radio`] marks.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::MenuItem;
    ///
    /// let _item = MenuItem::new("Solarized").selected(true);
    /// ```
    pub fn selected(mut self, on: bool) -> Self {
        self.selected = on;
        self
    }
    /// Marks this item `aria-disabled="true"` while keeping it keyboard-focusable in arrow roving
    /// so users can still discover it and read its [`Self::help`] tooltip or
    /// [`Self::a11y_description`]. Visually dimmed while blocking [`Self::on_select`], submenus,
    /// and [`Self::access_key`] mnemonics.
    pub fn aria_disabled(mut self, disabled: bool) -> Self {
        self.aria_disabled = disabled;
        self
    }
    /// Wraps long labels onto multiple lines instead of truncating with an ellipsis (default
    /// `false`). When enabled, compact items grow past their single-line height with vertical
    /// padding to fit wrapped lines inside [`Menu::max_width`].
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::MenuItem;
    ///
    /// let _item = MenuItem::new("A long localized menu label").wrap(true);
    /// ```
    pub fn wrap(mut self, on: bool) -> Self {
        self.wrap = on;
        self
    }
    /// A submenu trigger; `open` shows its entries at [`Self::submenu_placement`] (right-start
    /// by default).
    pub fn submenu(mut self, entries: Vec<MenuEntry>, open: bool) -> Self {
        self.sub = Some((entries, open));
        self.auto_sub = false;
        self
    }
    /// Lets the menu open and close this item's submenu: `f(state, open)` should store `open`
    /// for the next [`Self::submenu`]. With it, Right, Return and Space on the row open the
    /// submenu and move focus into it, and Left or Escape inside it closes only the submenu and
    /// returns focus to the row (the WAI-ARIA menu pattern). Right to left ([`El::dir`]), Left
    /// opens and Right closes, as the row's chevron points. The keys don't change when the
    /// submenu flips to the other side for lack of room. Resting the pointer on the row opens
    /// it, and resting on another row of the same menu (disabled rows included) closes it, after
    /// a short delay. Unless [`Self::on_select`] is also attached, clicking or tapping the row
    /// opens the submenu immediately without waiting for the hover delay (closing any open
    /// sibling submenu and leaving focus on the row, and keeping it open when already open),
    /// assistive `Click` (`AXPress`) and `Expand` open it immediately with focus on its first
    /// item, and assistive `Collapse` closes it and returns focus to the row.
    ///
    /// The menu also closes its open submenus through `f` when it is dismissed
    /// ([`Menu::on_close`]: Escape, a press outside) and when an item other than a checkbox or
    /// radio is picked ([`Self::on_select`]). An app that closes the menu any other way (setting
    /// its `open` flag itself) clears the submenu flags too, or the menu reopens with them open.
    ///
    /// All `on_submenu` callbacks in one menu must take the same state type: the menu wires its
    /// rows' hover with the first one's, and a callback for another type does nothing on hover.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune::El;
    /// use rune_kit::{Button, Kit, Menu, MenuEntry, MenuItem};
    ///
    /// #[derive(Default)]
    /// struct App { menu_open: bool, share_open: bool }
    ///
    /// fn file_menu(s: &App, k: &Kit, layer: &mut Vec<El>) -> El {
    ///     Menu::new("file")
    ///         .trigger(Button::new("File").build(k))
    ///         .item(
    ///             MenuItem::new("Share")
    ///                 .submenu(vec![MenuEntry::item(MenuItem::new("Mail"))], s.share_open)
    ///                 .on_submenu(|s: &mut App, open| s.share_open = open),
    ///         )
    ///         .open(s.menu_open)
    ///         // The menu clears `share_open` itself before this runs.
    ///         .on_close(|s: &mut App| s.menu_open = false)
    ///         .build(k, layer)
    /// }
    /// # let _ = file_menu(&App::default(), &Kit::neutral(true), &mut Vec::new());
    /// ```
    pub fn on_submenu<S: 'static>(self, f: impl Fn(&mut S, bool) + 'static) -> Self {
        self.on_submenu_tx(move |s: &mut S, open: bool, _: &mut Tx| f(s, open))
    }
    /// Like [`Self::on_submenu`], also passing the transaction [`Tx`] so opening or closing a
    /// submenu can schedule focus updates, announcements, or async work in the same transaction
    /// (matching [`Self::on_select_tx`] and [`Menu::on_close_tx`]).
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune::{LiveRegion, Tx};
    /// use rune_kit::{MenuEntry, MenuItem};
    ///
    /// struct App { share_open: bool }
    /// let _item = MenuItem::new("Share")
    ///     .submenu(vec![MenuEntry::item(MenuItem::new("Mail"))], false)
    ///     .on_submenu_tx(|s: &mut App, open: bool, tx: &mut Tx| {
    ///         s.share_open = open;
    ///         if open {
    ///             tx.announce("Share submenu opened", LiveRegion::Polite);
    ///         }
    ///     });
    /// ```
    pub fn on_submenu_tx<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.sub_toggle = Some(BoolHandler::from_erased(move |s, open, tx| {
            if let Some(s) = s.cast::<S>() {
                f(s, open, tx);
            }
        }));
        self
    }
    /// Where an open submenu anchors relative to this item row (default
    /// [`Placement::RightStart`]). For example, [`Placement::LeftStart`] places the submenu's
    /// right edge against the item row's left edge.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::{MenuEntry, MenuItem, Placement};
    ///
    /// let _item = MenuItem::new("HTTP version")
    ///     .submenu(vec![MenuEntry::item(MenuItem::new("HTTP/2"))], true)
    ///     .submenu_placement(Placement::LeftStart);
    /// ```
    pub fn submenu_placement(mut self, placement: Placement) -> Self {
        self.sub_placement = placement;
        self
    }
    /// Gap in points between this item row and its open submenu surface (default `0.0`).
    /// Positive values add visual separation; negative values overlap the parent menu. Non-finite
    /// values fall back to `0.0`.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::{MenuEntry, MenuItem};
    ///
    /// let _item = MenuItem::new("Export")
    ///     .submenu(vec![MenuEntry::item(MenuItem::new("PDF"))], true)
    ///     .submenu_gutter(4.0);
    /// ```
    pub fn submenu_gutter(mut self, gutter: f32) -> Self {
        self.sub_gutter = if gutter.is_finite() { gutter } else { 0.0 };
        self
    }
    /// Minimum width of an open submenu in points (default `160.0`). Pass `0.0` to let the
    /// submenu size to its content. Negative or non-finite values clamp to `0.0`.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::{MenuEntry, MenuItem};
    ///
    /// let _item = MenuItem::new("HTTP version")
    ///     .submenu(vec![MenuEntry::item(MenuItem::new("HTTP/2"))], true)
    ///     .submenu_min_width(0.0);
    /// ```
    pub fn submenu_min_width(mut self, width: f32) -> Self {
        self.sub_min_width = width;
        self
    }
    crate::controls::state_setters!(
        /// `Hover` paints the highlighted (keyboard-focused) row.
    );
    /// Runs `f` when the item is picked. Picking an item that isn't a checkbox or radio
    /// ([`Self::checked`] / [`Self::radio`]) also closes the menu's open [`Self::on_submenu`]
    /// submenus first.
    pub fn on_select<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_select_tx(move |s: &mut S, _: &mut Tx| f(s))
    }
    /// Explicit mnemonic access key for this item (case-insensitive). Underlines the first
    /// matching character (or appends `(X)` when absent) while keyboard cues are active, and
    /// activates the item (or opens its submenu) when pressed in an open menu. Keeps literal `&`
    /// characters in the label intact (such as `"Save & Close"`). Control characters, whitespace,
    /// and `&` are ignored.
    pub fn access_key(mut self, key: char) -> Self {
        self.access_key = normalize_access_key(key);
        self
    }
    pub fn on_select_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.selects.push(TxHandler::try_new(f));
        self
    }
    /// Runs `f(state, inside, tx)` when the pointer enters (`true`) or leaves (`false`) this
    /// menu item row, for example to drive live hover previews. Composes cleanly with internal
    /// submenu hover timing on the same menu. Dropped while the item is disabled or
    /// [`Self::aria_disabled`].
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune::Tx;
    /// use rune_kit::MenuItem;
    ///
    /// struct App { preview: Option<&'static str> }
    /// let _item = MenuItem::new("Ocean").on_hover(|s: &mut App, inside: bool, _: &mut Tx| {
    ///     s.preview = inside.then_some("ocean");
    /// });
    /// ```
    pub fn on_hover<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.hovers.push(BoolHandler::from_erased(move |s, inside, tx| {
            if let Some(s) = s.cast::<S>() {
                f(s, inside, tx);
            }
        }));
        self
    }

    pub(super) fn mnemonic_target(
        &self,
        menu_key: &str,
        index: usize,
        tree: &Closers,
        menu_closer: Option<&MenuCloser>,
    ) -> Option<MnemonicTarget> {
        if !self.is_enabled() {
            return None;
        }
        let key = self.access_key?;
        let row_key = self.resolved_key(menu_key, index);
        if let Some((_, open)) = &self.sub
            && let Some(toggle) = &self.sub_toggle
        {
            return Some(MnemonicTarget {
                key,
                row_key: row_key.clone(),
                action: MnemonicAction::Submenu {
                    toggle: toggle.clone(),
                    sub_menu_key: [row_key.as_str(), "-sub-menu"].concat(),
                    already_open: *open,
                },
            });
        }
        let auto_close = self.sub.is_none() && self.close_on_pick;
        let closer = auto_close.then_some(menu_closer).flatten().cloned();
        if !self.selects.is_empty() || closer.is_some() {
            let calls: Rc<[TxHandler]> = self.selects.iter().cloned().collect();
            let clear_cues = self.close_on_pick && (closer.is_some() || self.checked.is_none());
            let closers: Closers = if clear_cues { tree.clone() } else { Rc::new([]) };
            return Some(MnemonicTarget {
                key,
                row_key,
                action: MnemonicAction::Select { calls, closers, menu_closer: closer, clear_cues },
            });
        }
        Some(MnemonicTarget { key, row_key, action: MnemonicAction::FocusOnly })
    }

    /// True when this item can be activated (neither hard-disabled nor `aria_disabled`).
    pub(super) fn is_enabled(&self) -> bool {
        self.state != State::Disabled && !self.aria_disabled
    }

    /// True when this item participates in keyboard focus roving (includes `aria_disabled` items
    /// whose `state != State::Disabled`).
    pub(super) fn is_focusable(&self) -> bool {
        self.state != State::Disabled
    }

    pub(super) fn resolved_key(&self, menu_key: &str, index: usize) -> String {
        self.key.clone().unwrap_or_else(|| format!("{menu_key}-item{index}"))
    }

    pub(super) fn has_checked(&self) -> bool {
        self.checked.is_some()
    }

    /// True when this item renders a trailing shortcut or badge before any trailing accessory.
    pub(super) fn has_trailing_meta(&self) -> bool {
        self.display_shortcut.is_some()
            || self.shortcut.is_some()
            || self.shortcut_keybind.is_some()
            || self.badge.is_some()
    }
}

impl Drop for MenuItem {
    fn drop(&mut self) {
        let Some((entries, _)) = self.sub.take() else {
            return;
        };
        let mut stack = Vec::new();
        for entry in entries {
            if let MenuEntry::Item(mut item) = entry
                && let Some((sub, _)) = item.sub.take()
            {
                stack.push(sub);
            }
        }
        while let Some(entries) = stack.pop() {
            for entry in entries {
                if let MenuEntry::Item(mut item) = entry
                    && let Some((sub, _)) = item.sub.take()
                {
                    stack.push(sub);
                }
            }
        }
    }
}