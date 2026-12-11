//! Menu, context menu and their items (`@opencode/ui` navigation/menu, components/context-menu).
//! Compact (default) and standard appearances.
//!
//! Whether a menu is open is the app's (`open`, `on_close`); how it opens and closes is Rune's
//! modal stack (`runtime/input/modal_focus.rs`), which follows Desktop's menu machine
//! (`ui/src/navigation/menu/machine.ts`): focus returns to the trigger as the menu closes,
//! without a ring when the pointer opened it.

use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

mod access_key;
#[cfg(test)]
mod access_key_tests;
mod aim;
#[cfg(test)]
mod aim_tests;
#[cfg(test)]
mod focus_return_tests;
#[cfg(test)]
mod hover_tests;
mod item;
mod menubar;
#[cfg(test)]
mod menubar_tests;
#[cfg(test)]
mod press_tests;
#[cfg(test)]
mod tests;

pub use item::MenuItem;
pub use menubar::{Menubar, MenubarMenu, MenubarState, native_menu_bar};

use rune::{Color, El, Key, KeyEvent, PointerPress, Tx, col, el, row, text};

use super::overlay::{Modal, Placement, anchor_trigger, dismissal_tx, push_anchored_modal, scrim_key, trigger_key};
use super::popover::fit_scroll_bar;
use crate::{Kit, headless};

/// A menu at a secondary-press position. Store the point from `El::on_secondary_press`
/// in app state; clear it in `on_close` and item callbacks. Uses Menu's flipping anchor.
pub fn context_menu(key: impl Into<String>, trigger: El, point: Option<PointerPress>) -> Menu {
    let mut menu = Menu::new(key).trigger(trigger).open(point.is_some());
    menu.context = true;
    match point {
        Some(p) => menu.at(p.x, p.y),
        None => menu,
    }
}

/// How long the pointer rests on a row before its submenu opens.
const SUBMENU_HOVER_DELAY: Duration = Duration::from_millis(200);
/// How long the pointer rests on a sibling row (outside an open submenu's safe triangle) before
/// closing the open submenu or switching to the sibling's submenu.
const SUBMENU_SWITCH_DELAY: Duration = Duration::from_millis(100);

type AnyState = dyn Any + 'static;
type SetOpen = Rc<dyn Fn(&mut AnyState, bool)>;
type HoverFn = Rc<dyn Fn(&mut AnyState, bool, &mut Tx)>;
type KeyFn = Rc<dyn Fn(&mut AnyState, &KeyEvent, &mut Tx) -> bool>;
type PressFn = Rc<dyn Fn(&mut AnyState, &mut Tx)>;
type Bind<F> = Rc<dyn Fn(El, F) -> El>;
/// Closers of every controlled submenu open in a menu, its nested submenus' included.
type Closers = Rc<[SetOpen]>;
/// `Menu::on_close`'s dismissal, built once the menu knows which submenus to close with it.
type Dismiss = Box<dyn FnOnce(Closers) -> (El, Modal)>;

/// Closes the menu's open controlled submenus, so the next time it opens they start closed.
fn close_submenus(closers: &[SetOpen], s: &mut AnyState) {
    for close in closers {
        close(&mut *s, false);
    }
}

/// Closes every open controlled sibling submenu whose entry index differs from `keep`.
/// Returns whether at least one sibling closer ran.
fn close_other_submenus(closers: &[(usize, String, SetOpen)], keep: usize, s: &mut AnyState) -> bool {
    let mut changed = false;
    for (i, _, close) in closers {
        if *i != keep {
            close(&mut *s, false);
            changed = true;
        }
    }
    changed
}

/// Collects the closers of `entries`' open controlled submenus and of submenus open inside them.
fn open_submenus(entries: &[MenuEntry], out: &mut Vec<SetOpen>) {
    for entry in entries {
        if let MenuEntry::Item(item) = entry
            && let Some((sub, true)) = &item.sub
        {
            if let Some(t) = &item.sub_toggle {
                out.push(t.set.clone());
            }
            open_submenus(sub, out);
        }
    }
}

/// A submenu's open callback ([`MenuItem::on_submenu`]) with the app's state type erased, and
/// binders that attach state-typed hover, key and press handlers, so a menu can wire its rows
/// without being generic over the app.
#[derive(Clone)]
struct SubToggle {
    set: SetOpen,
    hover: Bind<HoverFn>,
    key: Bind<KeyFn>,
    press: Bind<PressFn>,
}

impl SubToggle {
    fn new<S: 'static>(f: impl Fn(&mut S, bool) + 'static) -> SubToggle {
        SubToggle {
            set: Rc::new(move |s: &mut AnyState, open: bool| {
                if let Some(s) = s.downcast_mut::<S>() {
                    f(s, open);
                }
            }),
            hover: Rc::new(|e: El, h: HoverFn| e.on_hover_change(move |s: &mut S, inside: bool, tx: &mut Tx| h(s as &mut AnyState, inside, tx))),
            key: Rc::new(|e: El, h: KeyFn| e.chain_on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| h(s as &mut AnyState, ev, tx))),
            press: Rc::new(|e: El, h: PressFn| e.on_press(move |s: &mut S, tx: &mut Tx| h(s as &mut AnyState, tx))),
        }
    }
}

fn plain(ev: &KeyEvent) -> bool {
    ev.mods == rune::Mods::default()
}

/// The arrows that enter and leave a submenu where the key arrived: Right and Left, swapped
/// right to left, as the submenu's chevron and Rune's focus navigation swap.
fn submenu_arrows(tx: &Tx) -> (Key, Key) {
    match tx.key_direction() {
        rune::Direction::Rtl => (Key::Left, Key::Right),
        _ => (Key::Right, Key::Left),
    }
}

pub enum MenuEntry {
    Item(Box<MenuItem>),
    Separator,
    Label(String),
    /// Arbitrary row content rendered directly inside the menu's row column (for example a live
    /// progress indicator or read-only status prompt).
    Custom(El),
}

impl MenuEntry {
    pub fn item(i: MenuItem) -> MenuEntry {
        MenuEntry::Item(Box::new(i))
    }
}

/// What a row of a menu with controlled submenus does when the pointer rests on it.
struct RowHover {
    bind: Bind<HoverFn>,
    /// This row's entry index, so it doesn't close its own submenu.
    index: usize,
    /// The menu's open submenus: entry index, submenu key, and closer, shared by every row.
    close: Rc<[(usize, String, SetOpen)]>,
    /// Key of the enclosing menu surface, for safe-triangle aim-cone lookups.
    menu_key: String,
    /// Per-runtime safe-triangle state shared across this menu and its open submenu.
    aim: Rc<RefCell<aim::MenuAimStore>>,
}

/// A dropdown menu: `Menu::new("file").trigger(button).item(..).open(s.open).build(&kit, &mut layer)`.
pub struct Menu {
    pub(super) key: String,
    pub(super) label: Option<String>,
    pub(super) trigger: Option<El>,
    pub(super) entries: Vec<MenuEntry>,
    open: bool,
    standard: bool,
    pub(super) placement: Placement,
    pub(super) gutter: f32,
    min_width: Option<f32>,
    max_width: Option<f32>,
    at: Option<(f32, f32)>,
    /// Explicit anchor rectangle `[x, y, w, h]` in view points (e.g. from `PopupMenuRequest`).
    anchor_rect: Option<[f32; 4]>,
    /// Explicit focus-return target key when closing (defaults to `{key}-trigger`).
    pub(super) focus_return: Option<String>,
    /// A context menu: its trigger is the area it opens over, not a button that opens it.
    context: bool,
    modal_wheel_outside: bool,
    dismiss: Option<Dismiss>,
    /// Override for `El::modal_secondary_repost` when the menu's modal closes on an outside
    /// secondary press (`None` keeps Rune's per-OS policy).
    secondary_repost: Option<bool>,
    /// Overrides of the appearance's padding, separator spacing and inner border.
    look: Look,
    /// Keys given to separators, by entry index; the rest are keyed `sep{index}`.
    sep_keys: Vec<(usize, String)>,
    /// Element keyed here bounds where the open menu may go (`El::anchored_in`).
    boundary: Option<String>,
    /// Explicit override for access-key underline cues (`None` follows runtime keyboard cues).
    pub(super) show_access_keys: Option<bool>,
}

/// A menu's own padding, separator spacing, inner border and backdrop; `None` keeps the theme's.
#[derive(Clone, Copy, Default)]
struct Look {
    padding: Option<f32>,
    separator_spacing: Option<(f32, f32)>,
    border: Option<f32>,
    border_color: Option<Color>,
    backdrop_blur: Option<f32>,
    surface_fill: Option<Color>,
}

#[derive(Clone, Copy)]
struct MenuStyle {
    standard: bool,
    look: Look,
    trailing_slots: u8,
    show_cues: bool,
}

impl Menu {
    pub fn new(key: impl Into<String>) -> Menu {
        Menu::with_key(key.into())
    }
    /// Non-generic body of [`Menu::new`].
    fn with_key(key: String) -> Menu {
        Menu {
            key,
            label: None,
            trigger: None,
            entries: Vec::new(),
            open: false,
            standard: false,
            placement: Placement::BottomStart,
            gutter: 6.0,
            min_width: None,
            max_width: None,
            at: None,
            anchor_rect: None,
            focus_return: None,
            context: false,
            modal_wheel_outside: false,
            dismiss: None,
            secondary_repost: None,
            look: Look::default(),
            sep_keys: Vec::new(),
            boundary: None,
            show_access_keys: None,
        }
    }
    /// Accessible name for the open menu (`role="menu"`, ARIA `aria-label`), matching
    /// [`PopupList::label`](crate::PopupList::label). Blank values leave the menu unnamed.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::Menu;
    ///
    /// let _menu = Menu::new("file").label("File actions");
    /// ```
    pub fn label(mut self, l: impl Into<String>) -> Self {
        self.label = crate::nonblank(l);
        self
    }
    pub fn trigger(mut self, t: El) -> Self {
        self.trigger = Some(t);
        self
    }
    pub fn item(mut self, i: MenuItem) -> Self {
        self.entries.push(MenuEntry::Item(Box::new(i)));
        self
    }
    pub fn separator(mut self) -> Self {
        self.entries.push(MenuEntry::Separator);
        self
    }
    /// A separator with its own key, which stays put when entries are added above it
    /// (a plain [`Self::separator`], or a blank key, is keyed by its position, `sep{index}`).
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::{Menu, MenuItem};
    ///
    /// let _menu = Menu::new("m").item(MenuItem::new("Add").key("add")).separator_keyed("edit-sep");
    /// ```
    pub fn separator_keyed(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        if !key.trim().is_empty() {
            self.sep_keys.push((self.entries.len(), key));
        }
        self.entries.push(MenuEntry::Separator);
        self
    }
    /// The padding around the rows, in points: defaults to [`Kit::metrics`](crate::Kit::metrics)'s
    /// `menu` (4 for [`Self::standard`] menus and 2 otherwise). Propagates to open submenus;
    /// negative or non-finite values clamp to `0.0`.
    ///
    /// ```
    /// # use rune_kit_core::Menu;
    /// let _menu = Menu::new("file").padding(6.0);
    /// ```
    pub fn padding(mut self, p: f32) -> Self {
        self.look.padding = Some(crate::tokens::metrics::non_neg(p));
        self
    }
    /// The space above and below each separator, in points: defaults to this menu's padding when
    /// [`Self::padding`] is set, otherwise [`Kit::metrics`](crate::Kit::metrics)'s `menu`. The
    /// separator line still runs out to the padding's edges. Propagates to open submenus;
    /// negative or non-finite values clamp to `0.0`.
    ///
    /// ```
    /// # use rune_kit_core::Menu;
    /// let _menu = Menu::new("file").separator_spacing(3.0, 6.0);
    /// ```
    pub fn separator_spacing(mut self, above: f32, below: f32) -> Self {
        let nonneg = crate::tokens::metrics::non_neg;
        self.look.separator_spacing = Some((nonneg(above), nonneg(below)));
        self
    }
    /// The width of a [`Self::standard`] menu's inner border, in points (defaults to
    /// [`Kit::metrics`](crate::Kit::metrics)'s `menu.standard_inner_border`, 1 by default; 0
    /// draws none). Other menus have no border unless this sets one. Propagates to open
    /// submenus; negative or non-finite values clamp to `0.0`.
    ///
    /// ```
    /// # use rune_kit_core::Menu;
    /// let _menu = Menu::new("file").standard().inner_border(0.0);
    /// ```
    pub fn inner_border(mut self, width: f32) -> Self {
        self.look.border = Some(crate::tokens::metrics::non_neg(width));
        self
    }
    /// Overrides the menu surface border colour (defaults to `Kit::metrics.menu.border_color` or
    /// `k.alpha(k.c.std_border, 0.5)`). Propagates to open submenus.
    pub fn border_color(mut self, color: Color) -> Self {
        self.look.border_color = Some(color);
        self
    }
    /// Blurs what the window draws behind the menu surface ([`El::backdrop_blur`](rune::El::backdrop_blur)),
    /// overriding [`Kit::metrics`](crate::Kit::metrics)'s `popup_backdrop` for this menu and its
    /// open submenus. Pair with a translucent [`Self::surface_fill`] (or a translucent theme fill)
    /// so the blur shows through. `0.0` turns blur off; negative or non-finite values clamp to `0.0`.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, Menu};
    /// # let k = Kit::neutral(true);
    /// let _menu = Menu::new("ctx")
    ///     .backdrop_blur(20.0)
    ///     .surface_fill(k.c.layer_01.alpha(0.78));
    /// ```
    pub fn backdrop_blur(mut self, sigma: f32) -> Self {
        self.look.backdrop_blur = Some(crate::tokens::metrics::non_neg(sigma));
        self
    }
    /// Replaces the menu surface's background fill colour (for example a translucent tint over
    /// [`Self::backdrop_blur`]), overriding the theme fill and `Kit::metrics.popup_backdrop` for
    /// this menu and its open submenus.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, Menu};
    /// # let k = Kit::neutral(true);
    /// let _menu = Menu::new("ctx").surface_fill(k.c.layer_01.alpha(0.78));
    /// ```
    pub fn surface_fill(mut self, fill: Color) -> Self {
        self.look.surface_fill = Some(fill);
        self
    }
    pub fn group_label(mut self, l: impl Into<String>) -> Self {
        self.entries.push(MenuEntry::Label(l.into()));
        self
    }
    /// Appends arbitrary row content directly inside the menu's row column (for example a live
    /// progress indicator or read-only status prompt).
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune::text;
    /// use rune_kit::Menu;
    ///
    /// let _menu = Menu::new("overflow").custom(text("Syncing…"));
    /// ```
    pub fn custom(mut self, row: El) -> Self {
        self.entries.push(MenuEntry::Custom(row));
        self
    }
    pub fn open(mut self, o: bool) -> Self {
        self.open = o;
        self
    }
    /// The older bordered look (`appearance="standard"`).
    pub fn standard(mut self) -> Self {
        self.standard = true;
        self
    }
    pub fn placement(mut self, p: Placement) -> Self {
        self.placement = p;
        self
    }
    pub fn gutter(mut self, g: f32) -> Self {
        self.gutter = g;
        self
    }
    pub fn min_width(mut self, w: f32) -> Self {
        self.min_width = Some(crate::tokens::metrics::non_neg(w));
        self
    }
    /// Maximum width of the menu surface in points (unbounded by default, aside from window
    /// clamping). Negative or non-finite values clamp to `0.0`.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::Menu;
    ///
    /// let _menu = Menu::new("file").max_width(280.0);
    /// ```
    pub fn max_width(mut self, w: f32) -> Self {
        self.max_width = Some(crate::tokens::metrics::non_neg(w));
        self
    }
    /// A context menu: open at a window point (where the secondary press landed).
    pub fn at(mut self, x: f32, y: f32) -> Self {
        self.at = Some((x, y));
        self
    }
    /// Keeps the open menu inside the element keyed `key` (intersected with the window) when it
    /// flips, aligns, clamps, and fits ([`El::anchored_in`](rune::El::anchored_in)) — for example
    /// the safe area left free by system bars and an on-screen keyboard. Submenus are unchanged.
    ///
    /// Passing an empty string clears any previously configured boundary and returns to clamping
    /// against the full window (matching [`PopupList::boundary`](crate::PopupList::boundary)).
    /// Falls back to the window when no element with `key` is mounted.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::Menu;
    ///
    /// let _menu = Menu::new("actions").boundary("safe-area");
    /// ```
    pub fn boundary(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        self.boundary = (!key.is_empty()).then_some(key);
        self
    }
    /// Presses outside and Escape close the menu. While open it holds keyboard focus.
    pub fn on_close<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_close_tx(move |s: &mut S, _: &mut Tx| f(s))
    }
    /// Like [`Self::on_close`], also passing the transaction [`Tx`] so the close handler can
    /// resolve a pop-up menu ([`Tx::resolve_popup_menu`]) or move focus in the same commit.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune::Tx;
    /// use rune_kit::Menu;
    ///
    /// struct App { open: bool }
    /// let _menu = Menu::new("file").on_close_tx(|s: &mut App, tx: &mut Tx| {
    ///     s.open = false;
    ///     tx.resolve_popup_menu(None);
    /// });
    /// ```
    pub fn on_close_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        let key = scrim_key(&self.key);
        // Escape and an outside press also close the open controlled submenus, so the menu
        // reopens with them closed.
        self.dismiss = Some(Box::new(move |closers: Closers| {
            dismissal_tx(key, move |s: &mut S, tx: &mut Tx| {
                close_submenus(&closers, s);
                f(s, tx)
            })
        }));
        self
    }
    /// Override whether a secondary press (right-click) outside this open menu reposts to what
    /// lies beneath once the menu closes ([`El::modal_secondary_repost`](rune::El::modal_secondary_repost)).
    ///
    /// When unset (the default), Rune follows the host platform's policy (dismiss and repost on
    /// Windows; dismiss and swallow on macOS, Linux and web). Pass `true` for single-click
    /// context-menu retargeting on Linux, macOS and web, or `false` to suppress reposting even on
    /// Windows. Requires [`Self::on_close`] or [`Self::on_close_tx`].
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::Menu;
    ///
    /// struct App { open: bool }
    /// let _menu = Menu::new("ctx")
    ///     .on_close(|s: &mut App| s.open = false)
    ///     .modal_secondary_repost(true);
    /// ```
    pub fn modal_secondary_repost(mut self, repost: bool) -> Self {
        self.secondary_repost = Some(repost);
        self
    }
    /// Dismisses the menu on a non-momentum wheel event outside its surface (and open submenus)
    /// and forwards that wheel to what lies beneath ([`El::modal_wheel_outside`](rune::El::modal_wheel_outside)).
    ///
    /// Off by default (`false`). Requires [`Self::on_close`] or [`Self::on_close_tx`] (in any order).
    ///
    /// ```
    /// # use rune_kit_core::Menu;
    /// # struct App { open: bool }
    /// let _menu = Menu::new("ctx")
    ///     .on_close(|s: &mut App| s.open = false)
    ///     .modal_wheel_outside(true);
    /// ```
    pub fn modal_wheel_outside(mut self, enabled: bool) -> Self {
        self.modal_wheel_outside = enabled;
        self
    }
    /// Overrides whether items with [`MenuItem::access_key`] draw underlined mnemonic cues.
    /// When unset (the default), follows the window's keyboard-cue state (active while Alt is
    /// held, after Alt / F10 / `Alt+<key>` activation, or under Windows' `SPI_GETKEYBOARDCUES`).
    /// Propagates to open submenus.
    pub fn show_access_keys(mut self, show: bool) -> Self {
        self.show_access_keys = Some(show);
        self
    }
    pub(super) fn with_anchor_rect(mut self, rect: [f32; 4]) -> Self {
        self.anchor_rect = Some(rect);
        self
    }
    /// Element key to receive focus when the open menu closes ([`El::focus_return`](rune::El::focus_return)).
    ///
    /// Defaults to `{key}-trigger` when unset or blank.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::Menu;
    ///
    /// let _menu = Menu::new("edit").focus_return("editor");
    /// ```
    pub fn focus_return(mut self, key: impl Into<String>) -> Self {
        self.focus_return = crate::nonblank(key);
        self
    }

    pub(super) fn surface(self, k: &Kit, tree: &Closers, layer: &mut Vec<El>) -> El {
        self.surface_inner(k, tree, layer, None)
    }

    pub(super) fn surface_inner(
        self,
        k: &Kit,
        tree: &Closers,
        layer: &mut Vec<El>,
        parent_menu_key: Option<&str>,
    ) -> El {
        let c = &k.c;
        let standard = self.standard;
        let default_min: f32 = if standard { 128.0 } else { 160.0 };
        let (min_w, max_w) = match (self.min_width, self.max_width) {
            (Some(min), Some(max)) => (min, Some(max.max(min))),
            (Some(min), None) => (min, None),
            (None, Some(max)) => (default_min.min(max), Some(max)),
            (None, None) => (default_min, None),
        };
        let mut frame = col().min_w(min_w).items_stretch();
        if let Some(max_w) = max_w {
            frame = frame.max_w(max_w);
        }
        let mut h_menu = headless::Menu::new(&self.key).container(frame).emit_orientation(false);
        if let Some(label) = self.label {
            h_menu = h_menu.label(label);
        }
        let frame = h_menu.build();
        let look = self.look;
        let mm = k.menu_metrics();
        let row_m = k.popup_row_metrics();
        let border = look.border.unwrap_or(if standard { mm.standard_inner_border } else { mm.border_width });
        let frame_radius = k.radius_md();
        let base_fill = mm.fill.unwrap_or(if standard { c.surface_raised } else { c.layer_01 });
        let frame = k.apply_popup_surface(frame.radius(frame_radius), base_fill, look.backdrop_blur, look.surface_fill);
        let border_color = look.border_color.or(mm.border_color).unwrap_or_else(|| k.alpha(c.std_border, 0.5));
        let frame = if border > 0.0 && border_color.a > 0.0 { frame.border(border, border_color) } else { frame };
        let frame = k.elevate(frame, if standard { &k.elevation.md } else { &k.elevation.floating });
        let pad = look.padding.unwrap_or(if standard { mm.standard_padding } else { mm.padding });
        let (sep_above, sep_below) = look.separator_spacing.unwrap_or_else(|| {
            if look.padding.is_some() {
                (pad, pad)
            } else if standard {
                (mm.standard_separator_above, mm.standard_separator_below)
            } else {
                (mm.separator_above, mm.separator_below)
            }
        });
        let mut list = col().key("rows").items_stretch().padding(pad);
        // Rows hear a resting pointer only when some row here has a submenu the menu controls:
        // that row opens on it, and every other row closes the open one. Also reserve a trailing
        // 16 pt accessory column on every row whenever any item in this menu has a check indicator
        // or submenu chevron, so shortcuts end on one vertical edge across rows.
        let mut bind: Option<Bind<HoverFn>> = None;
        let mut open_closers_vec: Vec<(usize, String, SetOpen)> = Vec::new();
        let mut trailing_slots = 0u8;
        for (i, e) in self.entries.iter().enumerate() {
            if let MenuEntry::Item(item) = e {
                trailing_slots = trailing_slots.max(item.trailing_slots());
                if let Some((_, open)) = &item.sub
                    && let Some(t) = &item.sub_toggle
                {
                    if bind.is_none() {
                        bind = Some(t.hover.clone());
                    }
                    if *open {
                        let sub_key = [item.resolved_key(&self.key, i).as_str(), "-sub"].concat();
                        open_closers_vec.push((i, sub_key, t.set.clone()));
                    }
                }
            }
        }
        let aim = (bind.is_some() || parent_menu_key.is_some()).then(aim::aim_store);
        if let Some(aim) = &aim
            && bind.is_some()
        {
            let active_sub = open_closers_vec.first().map(|(_, sub_key, _)| sub_key.as_str());
            aim.borrow_mut().sync_open_sub(&self.key, active_sub);
        }
        let open_closers: Rc<[(usize, String, SetOpen)]> = open_closers_vec.into();
        let show_cues = self.show_access_keys.unwrap_or_else(rune::runtime::keyboard_cues_visible);
        let mut mnemonics = Vec::new();
        let mut mnemonic_bind: Option<Bind<KeyFn>> = None;
        for (i, entry) in self.entries.into_iter().enumerate() {
            list = list.child(match entry {
                MenuEntry::Item(item) => {
                    if let Some((target, key_bind)) = item.mnemonic_target(&self.key, i, tree) {
                        if mnemonic_bind.is_none() {
                            mnemonic_bind = key_bind;
                        }
                        mnemonics.push(target);
                    }
                    let hover = match (&bind, &aim) {
                        (Some(bind), Some(aim)) => Some(RowHover {
                            bind: bind.clone(),
                            index: i,
                            close: open_closers.clone(),
                            menu_key: self.key.clone(),
                            aim: aim.clone(),
                        }),
                        _ => None,
                    };
                    item.build(k, MenuStyle { standard, look, trailing_slots, show_cues }, &self.key, i, hover, tree, layer)
                }
                MenuEntry::Separator => {
                    let color = if standard { c.border_weak } else { c.border_muted };
                    let key = match self.sep_keys.iter().find(|(at, _)| *at == i) {
                        Some((_, key)) => key.clone(),
                        None => format!("sep{i}"),
                    };
                    el().key(key).h(1.0).mt(sep_above).mb(sep_below).ml(-pad).mr(-pad).fill(color).a11y_hidden()
                }
                MenuEntry::Label(l) => {
                    let e = row().key(format!("label{i}")).center_y();
                    if standard {
                        e.px(8.0).py(4.0).child(text(l).font(k.ty.text_xsmall_medium).color(c.text_weak))
                    } else {
                        e.h(row_m.height).px(12.0).child(text(l).font(k.ty.small_medium).color(c.text_faint))
                    }
                }
                MenuEntry::Custom(e) => e,
            });
        }
        let mut frame = frame.child(fit_scroll_bar(k, &self.key, list));
        if let Some(aim) = aim {
            let layout_aim = aim.clone();
            let layout_key = self.key.clone();
            let move_key = self.key.clone();
            let parent_key = parent_menu_key.map(str::to_owned);
            frame = frame
                .on_layout_any(move |rect, tx| {
                    layout_aim.borrow_mut().record_layout(&layout_key, rect);
                    tx.live_only();
                })
                .on_pointer_move_any(move |p, tx| {
                    aim.borrow_mut().record_pointer_move(
                        &move_key,
                        parent_key.as_deref(),
                        [p.window_x, p.window_y],
                        tx.clock(),
                    );
                    tx.live_only();
                });
        }
        access_key::wire_menu_mnemonics(frame, mnemonics, mnemonic_bind)
    }

    fn trigger_el(&mut self) -> El {
        let anchor_key = trigger_key(&self.key);
        // A dropdown's trigger reads as open or closed; a context menu's is just where it opened.
        let open = self.open;
        let pointer = self.context || self.at.is_some();
        let h_menu = headless::Menu::new(&self.key).open(open);
        anchor_trigger(
            anchor_key,
            self.trigger.take().map(|t| if pointer { t } else { h_menu.wire_trigger(t) }),
        )
    }

    /// Builds only the keyed trigger anchor (`{key}-trigger`) without mounting the menu surface or
    /// any open submenus, for pairing with [`Self::build_overlay`] using the same `key` when the
    /// trigger sits inside a clipped or `rune::memo` subtree and overlays mount at the window root
    /// (matching [`crate::Combobox::build_trigger`]).
    pub fn build_trigger(mut self, _k: &Kit) -> El {
        self.trigger_el()
    }

    /// Pushes only the open menu's dismiss scrim, anchored surface (`{key}-menu`, anchored to
    /// `{key}-trigger` unless positioned via [`Self::at`], with focus return), and any open
    /// submenus into `layer`. Does nothing while closed. Pair with [`Self::build_trigger`] using
    /// the same `key` (matching [`crate::Combobox::build_overlay`]).
    pub fn build_overlay(mut self, k: &Kit, layer: &mut Vec<El>) {
        if !self.open {
            return;
        }
        let anchor_key = trigger_key(&self.key);
        let (placement, gutter, key) = match (self.anchor_rect, self.at) {
            (Some([x, y, w, h]), _) => {
                let rect_key = [self.key.as_str(), "-anchor"].concat();
                layer.push(el().key(rect_key.clone()).absolute(x, y).size(w, h).unmirrored().a11y_hidden());
                (self.placement, self.gutter, rect_key)
            }
            (None, Some((x, y))) => {
                let point = [self.key.as_str(), "-point"].concat();
                layer.push(el().key(point.clone()).absolute(x, y).size(0.0, 0.0).unmirrored().a11y_hidden());
                (Placement::BottomStart, 0.0, point)
            }
            (None, None) => (self.placement, self.gutter, anchor_key.clone()),
        };
        // Submenus anchor to items inside this surface, so they mount after it.
        let mut subs = Vec::new();
        let mut open_subs = Vec::new();
        open_submenus(&self.entries, &mut open_subs);
        let tree: Closers = open_subs.into();
        let secondary_repost = self.secondary_repost;
        let dismiss = self.dismiss.take().map(|d| {
            let (scrim, modal) = d(tree.clone());
            let modal: Modal = match secondary_repost {
                Some(repost) => Box::new(move |e| modal(e).modal_secondary_repost(repost)),
                None => modal,
            };
            (scrim, modal)
        });
        let return_to = self.focus_return.take().unwrap_or(anchor_key);
        let wheel_outside = self.modal_wheel_outside;
        let boundary = self.boundary.take();
        let surface = self.surface(k, &tree, &mut subs).focus_return(return_to.as_str());
        push_anchored_modal(k, layer, dismiss, surface, &key, placement, gutter, wheel_outside);
        if let Some(boundary) = boundary
            && let Some(surface) = layer.pop()
        {
            layer.push(surface.anchored_in(boundary));
        }
        // Sibling submenu surfaces inherit the same focus_return so closing the menu while a
        // submenu item holds focus still restores the configured target.
        layer.extend(subs.into_iter().map(|sub| sub.focus_return(return_to.as_str())));
    }

    pub fn build(mut self, k: &Kit, layer: &mut Vec<El>) -> El {
        let trigger = self.trigger_el();
        self.build_overlay(k, layer);
        trigger
    }
}
