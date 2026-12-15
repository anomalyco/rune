//! Menu item builder and row rendering for [`super::Menu`].

use std::rc::Rc;
use std::time::Duration;

use rune::{
    BoolHandler, Direction, El, Icon, Key, KeyHandler, Spring, TextStyle, Tx, TxHandler, col, el,
    icon, row, spacer, text,
};

use super::super::overlay::Placement;
use super::super::popover::anchored;
use super::access_key::{MnemonicAction, MnemonicTarget, access_key_text, normalize_access_key};
use super::wiring::{
    Closers, MenuStyle, RowHover, SUBMENU_HOVER_DELAY, SUBMENU_SWITCH_DELAY, SetOpen,
    close_other_submenus, close_submenus, plain, submenu_arrows,
};
use super::{Menu, MenuEntry};
use crate::{Kit, State, headless};

/// Width and height of each trailing accessory column (check indicator or submenu chevron).
const TRAILING_SLOT: f32 = 16.0;

pub struct MenuItem {
    key: Option<String>,
    label: String,
    access_key: Option<char>,
    a11y_label: Option<String>,
    icon: Option<&'static Icon>,
    lead: Option<El>,
    shortcut: Option<String>,
    badge: Option<String>,
    description: Option<String>,
    help: Option<String>,
    danger: bool,
    /// Checkbox and radio items: whether the indicator shows.
    checked: Option<bool>,
    /// Persistent selected row fill distinct from hover highlight and `checked`.
    selected: bool,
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
    selects: Vec<TxHandler>,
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
            icon: None,
            lead: None,
            shortcut: None,
            badge: None,
            description: None,
            help: None,
            danger: false,
            checked: None,
            selected: false,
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
    /// when neither [`Self::description`] nor [`Self::badge`] is set (unless it repeats the
    /// item's label). Blank values leave no tooltip.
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
    /// A checkbox or radio item, showing the check when `on`.
    pub fn checked(mut self, on: bool) -> Self {
        self.checked = Some(on);
        self
    }
    /// Marks this item as currently selected with a persistent row fill (configurable via
    /// [`MenuMetrics::selected_fill`](crate::MenuMetrics::selected_fill) or
    /// [`Menu::selected_fill`]), distinct from transient hover/keyboard highlight (`State::Hover`)
    /// and checkbox/radio [`Self::checked`] marks.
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
    /// ([`Self::checked`]) also closes the menu's open [`Self::on_submenu`] submenus first.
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
    /// submenu hover timing on the same menu. Dropped while the item is disabled.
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
        menu_closer: Option<&TxHandler>,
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

    pub(super) fn is_enabled(&self) -> bool {
        self.state != State::Disabled
    }

    pub(super) fn resolved_key(&self, menu_key: &str, index: usize) -> String {
        self.key.clone().unwrap_or_else(|| format!("{menu_key}-item{index}"))
    }

    pub(super) fn has_checked(&self) -> bool {
        self.checked.is_some()
    }

    /// Number of 16 pt trailing accessory columns this item occupies (trailing check indicator
    /// and/or submenu chevron).
    pub(super) fn trailing_slots(&self, check_leading: bool) -> u8 {
        u8::from(!check_leading && self.checked.is_some()) + u8::from(self.sub.is_some())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn build(
        self,
        k: &Kit,
        style: MenuStyle,
        menu_key: &str,
        index: usize,
        row_hover: Option<RowHover>,
        tree: &Closers,
        menu_closer: Option<&TxHandler>,
        layer: &mut Vec<El>,
    ) -> El {
        let MenuStyle { standard, look, leading_check, trailing_slots, show_cues } = style;
        let key = self.key.unwrap_or_else(|| format!("{menu_key}-item{index}"));
        let a11y_name = self.a11y_label.unwrap_or_else(|| self.label.clone());
        let c = &k.c;
        let mm = k.menu_metrics();
        let row_m = k.popup_row_metrics();
        let check_ink = look
            .check_color
            .or(mm.check_color)
            .unwrap_or(if standard { c.std_icon } else { c.icon_base });
        let selected_fill = look.selected_fill.or(mm.selected_fill).unwrap_or(c.pressed);
        let disabled = self.state == State::Disabled;
        let highlighted = self.state == State::Hover || self.sub.as_ref().is_some_and(|s| s.1);
        let hover = if standard { c.surface_raised_hover } else { c.hover };
        let (font, ink) = if standard {
            (k.ty.text_small_medium, if disabled { c.text_weak } else { c.text_strong })
        } else {
            (k.ty.ui_compact, c.text_base)
        };
        let danger = self.danger && !disabled;
        let ink = if danger { c.danger.fg } else { ink };
        // The item's label, shortcut, badge and check say what this row shows. Content sizes to
        // its intrinsic width (no `grow(1.0)`, whose zero flex-basis would leave the menu at its
        // minimum width) while still shrinking when the surface clamps to a narrow window.
        let mut content = row().key("content").shrink().min_w(0.0).gap(8.0).center_y().a11y_hidden();
        if let Some(l) = self.lead {
            content = content.child(l);
        }
        if let Some(i) = self.icon {
            content = content.child(icon(i, k.text_size(14.0)).key("icon").color(if danger {
                c.danger.fg
            } else if standard {
                c.std_icon
            } else {
                c.icon_base
            }));
        }
        let base = row()
            .radius(if standard { k.radius.sm } else { row_m.radius })
            .gap(8.0)
            .center_y();
        let mut h_item = headless::MenuItem::new(&key, a11y_name.as_str()).disabled(disabled).visual(base);
        if let Some(on) = self.checked {
            h_item = h_item.checked(on);
        }
        if let Some(s) = self.shortcut.as_deref() {
            h_item = h_item.shortcut(s);
        }
        if let Some(h) = self.help {
            h_item = h_item.help(h);
        }
        match (&self.description, &self.badge) {
            (Some(d), Some(b)) => h_item = h_item.description([d.as_str(), ", ", b.as_str()].concat()),
            (Some(d), None) | (None, Some(d)) => h_item = h_item.description(d.as_str()),
            (None, None) => {}
        }
        if let Some((_, open)) = &self.sub {
            h_item = h_item.expanded(*open);
        }
        let has_description = self.description.is_some();
        let mut label = access_key_text(self.label, self.access_key, show_cues, font, ink, !self.wrap);
        if self.wrap {
            label = label.wrap().shrink().min_w(0.0);
        }
        content = match self.description {
            Some(d) => {
                let (font, ink) = if standard { (k.ty.text_xsmall, c.text_weak) } else { (k.ty.small, c.text_faint) };
                let desc = text(d).key("description").font(font).color(ink);
                let desc = if self.wrap { desc.wrap().shrink().min_w(0.0) } else { desc.truncate() };
                content.child(col().key("text").shrink().min_w(0.0).gap(2.0).child(label).child(desc))
            }
            None => content.child(label),
        };
        // A popup opens on its checked item (NSPopUpButton).
        let mut e = h_item.build_menu_item(key.clone(), self.checked == Some(true));
        let multiline = has_description || self.wrap;
        e = match (standard, multiline) {
            (true, _) => e.px(8.0).py(4.0),
            (false, false) => e.h(row_m.height).pl(12.0).pr(6.0),
            (false, true) => e.min_h(row_m.height).py(6.0).pl(12.0).pr(6.0),
        };
        if highlighted {
            // Lands at once, as the pointer's highlight it takes over from when a submenu opens
            // under the pointer: a spring would start it from transparent, and the row would
            // blink off and fade back in.
            let fill = if self.selected { crate::over(hover, selected_fill) } else { hover };
            e = e.fill(fill).motion(Spring::NONE);
        } else {
            if self.selected {
                e = e.fill(selected_fill);
            }
            if !disabled {
                // One highlight for pointer and keys, landing at once like NSMenu's.
                e = e.focus_highlight(hover);
            }
        }
        let has_trailing_check = !leading_check && self.checked.is_some();
        let has_sub = self.sub.is_some();
        let slot = k.text_size(TRAILING_SLOT);
        if leading_check {
            if let Some(on) = self.checked {
                let mark = icon(k.glyph.check_small, k.text_size(14.0))
                    .color(check_ink)
                    .opacity(if on { 1.0 } else { 0.0 });
                e = e.child(el().key("indicator").size(slot, slot).center().child(mark).a11y_hidden());
            } else {
                e = e.child(el().key("indicator-slot").size(slot, slot).a11y_hidden());
            }
        }
        e = e.child(content);
        if self.shortcut.is_some() || self.badge.is_some() || has_trailing_check || has_sub || trailing_slots > 0 {
            e = e.child(spacer().a11y_hidden());
        }
        if let Some(s) = self.shortcut {
            let st = TextStyle { line_height: k.text_size(11.0), ..k.ty.small_medium };
            e = e.child(text(s).key("shortcut").font(st).color(c.text_faint).dir(Direction::Ltr).a11y_hidden());
        }
        if let Some(b) = self.badge {
            e = e.child(
                row()
                    .a11y_hidden()
                    .key("badge")
                    .h(k.text_size(16.0))
                    .px(4.0)
                    .center()
                    .radius(2.0)
                    .fill(c.layer_02)
                    .border(0.5, c.border_base)
                    .child(text(b).font(TextStyle { line_height: k.text_size(11.0), ..k.ty.small_medium }).color(c.text_muted)),
            );
        }
        if !leading_check {
            if let Some(on) = self.checked {
                let mark = icon(k.glyph.check_small, k.text_size(14.0))
                    .color(check_ink)
                    .opacity(if on { 1.0 } else { 0.0 });
                e = e.child(el().key("indicator").size(slot, slot).center().child(mark).a11y_hidden());
            } else if trailing_slots >= 2 {
                e = e.child(el().key("indicator-slot").size(slot, slot).a11y_hidden());
            }
        }
        let sub_open = self.sub.as_ref().is_some_and(|s| s.1);
        let toggle = self.sub.as_ref().and(self.sub_toggle.clone()).filter(|_| !disabled);
        let siblings = toggle.as_ref().and_then(|_| row_hover.as_ref().map(|h| (h.index, h.close.clone())));
        if let Some(set) = &toggle {
            let set = set.clone();
            let sub_menu = [key.as_str(), "-sub-menu"].concat();
            let siblings = siblings.clone();
            e = e.chain_on_key_handler(KeyHandler::from_erased(move |mut s, ev, tx| {
                if !plain(ev)
                    || !(ev.key == submenu_arrows(tx).0
                        || ev.key == Key::Enter
                        || matches!(&ev.key, Key::Text(t) if t == " "))
                {
                    return false;
                }
                if let Some((index, closers)) = &siblings {
                    close_other_submenus(closers, *index, s.reborrow(), tx);
                }
                // Its first focusable item (APG menu: the submenu opens with focus inside).
                // Request default focus first so `on_submenu_tx` can override it if desired.
                tx.focus_when_shown(sub_menu.clone(), true);
                if !sub_open {
                    set.call(s, true, tx);
                }
                true
            }));
        }
        let has_row_hover = row_hover.is_some();
        if let Some(h) = row_hover {
            // A disabled row still closes an open sibling submenu; it just opens nothing.
            // Keep the handler attached on every row (matching Menubar) so opening a submenu via
            // keyboard while the pointer rests on a sibling does not fire a spurious enter, and
            // skip full-view commits whenever no submenu opens or closes.
            let own = toggle.as_ref().filter(|_| !sub_open).cloned();
            let RowHover { index, close: closers, menu_key: aim_menu_key, aim } = h;
            let has_other_open = closers.iter().any(|(i, _, _)| *i != index);
            let enter_delay = if has_other_open { SUBMENU_SWITCH_DELAY } else { SUBMENU_HOVER_DELAY };
            e = e
                .hover_delays(enter_delay, Duration::ZERO)
                .on_hover_change_handler(BoolHandler::from_erased(move |mut s, inside, tx| {
                    if !inside {
                        tx.live_only();
                        return;
                    }
                    let now = tx.clock();
                    let defer = closers
                        .iter()
                        .filter(|(i, _, _)| *i != index)
                        .filter_map(|(_, sub_key, _)| {
                            aim.borrow_mut().remaining_grace(&aim_menu_key, sub_key, now)
                        })
                        .max();
                    if let Some(delay) = defer {
                        tx.defer_hover_enter(delay);
                        tx.live_only();
                        return;
                    }
                    let mut changed = close_other_submenus(&closers, index, s.reborrow(), tx);
                    if let Some(open) = &own {
                        open.call(s, true, tx);
                        changed = true;
                    }
                    if !changed {
                        tx.live_only();
                    }
                }));
        }
        if let Some((entries, open)) = self.sub {
            // It points where the submenu opens: left, right to left (`menu.css`).
            let chevron = icon(k.glyph.caret_right, k.text_size(TRAILING_SLOT)).key("chevron").a11y_hidden().mirror_in_rtl().color(if standard {
                c.std_icon
            } else {
                c.text_faint
            });
            e = e.child(el().size(k.text_size(TRAILING_SLOT), k.text_size(TRAILING_SLOT)).center().child(chevron).a11y_hidden());
            if open {
                let min_width = if self.sub_min_width.is_finite() { self.sub_min_width.max(0.0) } else { 0.0 };
                let label = (!a11y_name.trim().is_empty()).then_some(a11y_name);
                let sub = Menu { key: [key.as_str(), "-sub"].concat(), label, entries, standard, min_width: Some(min_width), look, show_access_keys: Some(show_cues), ..Menu::new("") };
                let mut deeper = Vec::new();
                let mut surface = sub.surface_inner(k, tree, &mut deeper, Some(menu_key), menu_closer);
                if let Some(set) = &toggle {
                    let (set, row_key) = (set.clone(), key.clone());
                    surface = surface.chain_on_key_handler(KeyHandler::from_erased(move |s, ev, tx| {
                        if !plain(ev) || !(ev.key == submenu_arrows(tx).1 || ev.key == Key::Escape) {
                            return false;
                        }
                        tx.focus(row_key.clone(), true);
                        set.call(s, false, tx);
                        true
                    }));
                }
                layer.push(anchored(k, surface, &key, self.sub_placement, self.sub_gutter));
                layer.extend(deeper);
            }
        } else if trailing_slots >= 2 {
            e = e.child(el().key("chevron-slot").size(slot, slot).a11y_hidden());
        } else if trailing_slots == 1 && !has_trailing_check {
            e = e.child(el().key("trailing-slot").size(slot, slot).a11y_hidden());
        }
        let user_hover: Option<Rc<[BoolHandler]>> =
            (!disabled && !self.hovers.is_empty()).then(|| self.hovers.into());
        let hover_wrap_key = user_hover
            .as_ref()
            .filter(|_| has_row_hover)
            .map(|_| [key.as_str(), "-hover"].concat());
        let mut e = k.disabled_dim(e, disabled && !standard);
        if user_hover.is_some() {
            e = e.hit();
        }
        let auto_close = !has_sub && self.close_on_pick;
        let closer = auto_close.then_some(menu_closer).flatten().cloned();
        if !disabled && (!self.selects.is_empty() || closer.is_some()) {
            let closes_subs_and_cues =
                self.close_on_pick && (closer.is_some() || self.checked.is_none());
            let closers: Closers = if closes_subs_and_cues { tree.clone() } else { Rc::new([]) };
            let calls: Rc<[TxHandler]> = self.selects.into();
            e = e.on_press(TxHandler::from_erased(move |mut s, tx| {
                close_submenus(&closers, s.reborrow(), tx);
                if let Some(close_menu) = &closer {
                    close_menu.call(s.reborrow(), tx);
                }
                if closes_subs_and_cues {
                    tx.set_keyboard_cues(false);
                }
                for call in calls.iter() {
                    call.call(s.reborrow(), tx);
                }
            }));
        } else if let Some(set) = toggle {
            let row_key = key;
            let sub_menu = [row_key.as_str(), "-sub-menu"].concat();
            e = e.on_press(TxHandler::from_erased(move |mut s, tx| {
                if tx.press_point().is_some() {
                    // Pointer click or touch tap: open immediately without moving focus off
                    // the row; pressing an already-open submenu row keeps it open.
                    let mut changed = match &siblings {
                        Some((index, closers)) => {
                            close_other_submenus(closers, *index, s.reborrow(), tx)
                        }
                        None => false,
                    };
                    if !sub_open {
                        set.call(s, true, tx);
                        changed = true;
                    }
                    if !changed {
                        tx.live_only();
                    }
                } else if sub_open {
                    // Assistive Collapse (or re-activating an open submenu row from assistive
                    // technology): close and return focus to the row.
                    tx.focus(row_key.clone(), true);
                    set.call(s, false, tx);
                } else {
                    // Assistive Click (`AXPress`) / Expand (or non-pointer activation
                    // fallback): open immediately and move focus to the submenu's first item.
                    if let Some((index, closers)) = &siblings {
                        close_other_submenus(closers, *index, s.reborrow(), tx);
                    }
                    tx.focus_when_shown(sub_menu.clone(), true);
                    set.call(s, true, tx);
                }
            }));
        }
        if let Some(calls) = user_hover {
            let cb = BoolHandler::from_erased(move |mut s, inside, tx| {
                for call in calls.iter() {
                    call.call(s.reborrow(), inside, tx);
                }
            });
            e = match hover_wrap_key {
                Some(wrap_key) => {
                    col().key(wrap_key).items_stretch().child(e).on_hover_change_handler(cb)
                }
                None => e.on_hover_change_handler(cb),
            };
        }
        e
    }
}

