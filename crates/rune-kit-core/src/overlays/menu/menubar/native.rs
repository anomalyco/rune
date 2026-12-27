//! Bridge from native [`rune::MenuItem`] trees to an in-window [`Menubar`] fallback.
//!
//! Apps declare one [`rune::MenuItem`] tree for [`rune::App::menu_item`] /
//! [`rune::AppHandle::set_menu`], and render that same tree as an interactive in-window
//! [`Menubar`] whenever [`rune::Cx::has_native_menubar`] is `false` (Linux desktop, web, and
//! Windows custom-titlebar or borderless windows).

use std::collections::HashSet;
use std::rc::Rc;

use rune::{
    BoolHandler, Chord, Cx, El, ErasedMenuItem, KeyEvent, KeyHandler, Label, MenuLocation,
    Shortcut, StateAccess, Tx, TxHandler,
};

use super::super::{Menu, MenuEntry, MenuItem as KitMenuItem};
use super::{Menubar, MenubarMenu};
use crate::Kit;

type OptLens = Rc<dyn for<'a> Fn(StateAccess<'a>) -> Option<&'a mut MenubarState>>;
type TryAction = Rc<dyn Fn(StateAccess<'_>, &mut Tx) -> bool>;

fn pin_opt_lens<F: for<'a> Fn(StateAccess<'a>) -> Option<&'a mut MenubarState> + 'static>(
    f: F,
) -> F {
    f
}

/// Controlled open-menu and nested-submenu state for an in-window [`Menubar`] built from native
/// [`rune::MenuItem`] entries via [`Menubar::from_menu_items`] or [`native_menu_bar`].
///
/// Store one `MenubarState` in app state to track the active top-level menu and any open nested
/// submenu paths without maintaining per-submenu booleans.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenubarState {
    open_menu: Option<String>,
    open_submenu: Vec<usize>,
}

impl MenubarState {
    /// Creates a closed menubar state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Currently open top-level menu key, or `None` when all menus are closed.
    pub fn open_menu(&self) -> Option<&str> {
        self.open_menu.as_deref()
    }

    /// Whether any top-level menu is currently open.
    pub fn is_open(&self) -> bool {
        self.open_menu.is_some()
    }

    /// Updates the open top-level menu key, clearing any open nested submenu path when the menu
    /// changes or closes.
    pub fn set_open_menu(&mut self, menu: Option<&str>) {
        if self.open_menu.as_deref() != menu {
            self.open_menu = menu.map(str::to_owned);
            self.open_submenu.clear();
        }
    }

    /// Closes the open top-level menu and all open nested submenus.
    pub fn close(&mut self) {
        self.open_menu = None;
        self.open_submenu.clear();
    }
}

struct MenuNodeInfo<'a> {
    location: &'a MenuLocation,
    after_anchor: Option<&'a str>,
    item_id: &'a str,
    title: &'a str,
    is_separator: bool,
    is_enabled: bool,
    access_key: Option<char>,
    menu_access_key: Option<char>,
    checked: Option<bool>,
    shortcut: Option<&'a Shortcut>,
    shortcut_hint: Option<&'a str>,
    badge: Option<&'a str>,
    is_keys_first: bool,
}

trait MenuNode {
    fn info(&self) -> MenuNodeInfo<'_>;
    fn child_count(&self) -> Option<usize>;
    fn child(&self, idx: usize) -> Option<&dyn MenuNode>;
    fn action_erased(&self) -> Option<TryAction>;
}

const _: Option<&dyn MenuNode> = None;

impl<S: 'static> MenuNode for rune::MenuItem<S> {
    fn info(&self) -> MenuNodeInfo<'_> {
        MenuNodeInfo {
            location: rune::MenuItem::location(self),
            after_anchor: rune::MenuItem::after_anchor(self),
            item_id: rune::MenuItem::item_id(self),
            title: rune::MenuItem::title(self),
            is_separator: rune::MenuItem::is_separator(self),
            is_enabled: rune::MenuItem::is_enabled(self),
            access_key: rune::MenuItem::access_key_char(self),
            menu_access_key: rune::MenuItem::menu_access_key_char(self),
            checked: rune::MenuItem::checked_state(self),
            shortcut: rune::MenuItem::key_equivalent_shortcut(self),
            shortcut_hint: rune::MenuItem::shortcut_hint_text(self),
            badge: rune::MenuItem::badge_text(self),
            is_keys_first: rune::MenuItem::is_keys_first(self),
        }
    }

    fn child_count(&self) -> Option<usize> {
        rune::MenuItem::children(self).map(<[rune::MenuItem<S>]>::len)
    }

    fn child(&self, idx: usize) -> Option<&dyn MenuNode> {
        rune::MenuItem::children(self)
            .and_then(|children| children.get(idx))
            .map(|child| child as &dyn MenuNode)
    }

    fn action_erased(&self) -> Option<TryAction> {
        let action = rune::MenuItem::action(self)?;
        Some(Rc::new(move |s: StateAccess<'_>, tx: &mut Tx| action.try_call_erased(s, tx)))
    }
}

struct BoundShortcut {
    chord: Chord,
    action: TryAction,
}

#[derive(Default)]
struct CollectedShortcuts {
    eager: Vec<BoundShortcut>,
    fallback: Vec<BoundShortcut>,
}

struct BuildCtx<'a> {
    bar_key: &'a str,
    access: &'a OptLens,
}

/// Standard desktop menu bar ordering matching `rune`'s Win32 native menu planner:
/// `File`, `Edit`, app menus in first-seen order, `Window`, `Help`.
fn top_rank(name: &str) -> u8 {
    match name {
        "File" => 1,
        "Edit" => 2,
        "Window" => 4,
        "Help" => 5,
        _ => 3,
    }
}

/// Replaces Rune's `/` key-path separator and control characters so arbitrary menu names and item
/// IDs stay valid element keys.
fn sanitize_key(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch == '/' || ch.is_control() {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    out
}

fn top_menu_key(bar_key: &str, name: &str) -> String {
    let clean = sanitize_key(name);
    if clean.trim().is_empty() {
        format!("{bar_key}-menu")
    } else {
        format!("{bar_key}-menu-{clean}")
    }
}

fn sub_menu_key(bar_key: &str, path: &[usize]) -> String {
    let mut out = String::with_capacity(bar_key.len() + 5 + path.len() * 3);
    out.push_str(bar_key);
    out.push_str("-sub-");
    for (i, idx) in path.iter().enumerate() {
        if i > 0 {
            out.push('-');
        }
        out.push_str(&idx.to_string());
    }
    out
}

/// Orders entries within a single menu according to [`rune::MenuItem::after`], matching native
/// macOS and Win32 semantics: items naming the same anchor chain in the order given, and an
/// anchor not present in this menu appends at the end.
#[inline(never)]
fn order_entries<'a>(entries: &[&'a dyn MenuNode]) -> Vec<&'a dyn MenuNode> {
    let mut ordered: Vec<(usize, &'a dyn MenuNode)> = Vec::with_capacity(entries.len());
    let mut chained: Vec<(&'a str, usize)> = Vec::new();
    for (src_idx, &entry) in entries.iter().enumerate() {
        let insert_at = entry.info().after_anchor.and_then(|anchor| {
            let pos = chained
                .iter()
                .find(|(a, _)| *a == anchor)
                .and_then(|(_, id)| ordered.iter().position(|(i, _)| *i == *id))
                .or_else(|| {
                    ordered.iter().position(|(_, d)| {
                        let d = d.info();
                        !d.is_separator && d.item_id == anchor
                    })
                });
            pos.map(|i| (anchor, i + 1))
        });
        if let Some((anchor, index)) = insert_at {
            ordered.insert(index, (src_idx, entry));
            chained.retain(|(a, _)| *a != anchor);
            chained.push((anchor, src_idx));
        } else {
            ordered.push((src_idx, entry));
        }
    }
    ordered.into_iter().map(|(_, entry)| entry).collect()
}

#[inline(never)]
fn map_entries<'a>(
    ctx: &BuildCtx<'_>,
    entries: &[&'a dyn MenuNode],
    ancestors_enabled: bool,
    menu_open: bool,
    prefix: &[usize],
    current_submenu: &[usize],
    shortcuts: &mut CollectedShortcuts,
) -> Vec<MenuEntry> {
    struct PendingSub<'a> {
        title: &'a str,
        access_key: Option<char>,
        badge: Option<&'a str>,
        checked: Option<bool>,
        effective_enabled: bool,
        is_open: bool,
    }
    struct Frame<'a> {
        iter: std::iter::Enumerate<std::vec::IntoIter<&'a dyn MenuNode>>,
        ancestors_enabled: bool,
        prefix: Vec<usize>,
        used_keys: HashSet<String>,
        out: Vec<MenuEntry>,
        pending: Option<PendingSub<'a>>,
    }

    let root_ordered = order_entries(entries);
    let root_len = root_ordered.len();
    let mut stack = vec![Frame {
        iter: root_ordered.into_iter().enumerate(),
        ancestors_enabled,
        prefix: prefix.to_vec(),
        used_keys: HashSet::with_capacity(root_len),
        out: Vec::with_capacity(root_len),
        pending: None,
    }];

    loop {
        let step = stack.last_mut().and_then(|frame| {
            frame.iter.next().map(|(idx, item)| (idx, item, frame.ancestors_enabled))
        });
        let Some((idx, item, parent_enabled)) = step else {
            let Some(frame) = stack.pop() else {
                return Vec::new();
            };
            let Some(sub) = frame.pending else {
                return frame.out;
            };
            let path = frame.prefix;
            let mut row = KitMenuItem::new(sub.title)
                .key(sub_menu_key(ctx.bar_key, &path))
                .disabled(!sub.effective_enabled);
            if let Some(ch) = sub.access_key {
                row = row.access_key(ch);
            }
            if let Some(badge) = sub.badge {
                row = row.badge(badge);
            }
            if let Some(on) = sub.checked {
                row = row.checked(on);
            }
            row = row.submenu(frame.out, sub.is_open);
            if sub.effective_enabled {
                let toggle_access = Rc::clone(ctx.access);
                let toggle_path: Rc<[usize]> = Rc::from(path);
                row.sub_toggle = Some(BoolHandler::from_erased(move |s, open, _| {
                    let Some(st) = toggle_access(s) else {
                        return;
                    };
                    if open {
                        st.open_submenu.clear();
                        st.open_submenu.extend_from_slice(&toggle_path);
                    } else if st.open_submenu.starts_with(&toggle_path) {
                        if toggle_path.len() <= 2 {
                            st.open_submenu.clear();
                        } else {
                            st.open_submenu.truncate(toggle_path.len() - 1);
                        }
                    }
                }));
            }
            if let Some(parent) = stack.last_mut() {
                parent.out.push(MenuEntry::item(row));
            }
            continue;
        };

        let info = item.info();
        if info.is_separator {
            if let Some(frame) = stack.last_mut() {
                frame.out.push(MenuEntry::Separator);
            }
            continue;
        }
        let effective_enabled = parent_enabled && info.is_enabled;
        if let Some(count) = item.child_count() {
            let mut path = match stack.last() {
                Some(frame) => {
                    let mut p = Vec::with_capacity(frame.prefix.len() + 1);
                    p.extend_from_slice(&frame.prefix);
                    p
                }
                None => Vec::with_capacity(1),
            };
            path.push(idx);
            let is_open = menu_open && effective_enabled && current_submenu.starts_with(&path);
            let child_refs: Vec<&'a dyn MenuNode> = (0..count).filter_map(|i| item.child(i)).collect();
            let child_ordered = order_entries(&child_refs);
            let child_len = child_ordered.len();
            stack.push(Frame {
                iter: child_ordered.into_iter().enumerate(),
                ancestors_enabled: effective_enabled,
                prefix: path,
                used_keys: HashSet::with_capacity(child_len),
                out: Vec::with_capacity(child_len),
                pending: Some(PendingSub {
                    title: info.title,
                    access_key: info.access_key,
                    badge: info.badge,
                    checked: info.checked,
                    effective_enabled,
                    is_open,
                }),
            });
            continue;
        }

        let clean_id = sanitize_key(info.item_id);
        let base_key = if clean_id.trim().is_empty() {
            format!("{}-item-{idx}", ctx.bar_key)
        } else {
            format!("{}-item-{clean_id}", ctx.bar_key)
        };
        let row_key = if let Some(frame) = stack.last_mut() {
            if frame.used_keys.insert(base_key.clone()) {
                base_key
            } else {
                let disambiguated = format!("{base_key}-{idx}");
                frame.used_keys.insert(disambiguated.clone());
                disambiguated
            }
        } else {
            base_key
        };

        let mut row = KitMenuItem::new(info.title)
            .key(row_key)
            .disabled(!effective_enabled);
        if let Some(ch) = info.access_key {
            row = row.access_key(ch);
        }
        if let Some(on) = info.checked {
            row = row.checked(on);
        }
        if let Some(shortcut) = info.shortcut {
            row = row.shortcut(shortcut.menu_display()).with_auto_keycaps(shortcut.menu_keycaps());
        }
        if let Some(hint) = info.shortcut_hint {
            row = row.with_shortcut_hint(hint);
        }
        if let Some(badge) = info.badge {
            row = row.badge(badge);
        }
        if effective_enabled
            && let Some(action) = item.action_erased()
        {
            if let Some(shortcut) = info.shortcut {
                let bound = BoundShortcut {
                    chord: shortcut.to_chord(),
                    action: Rc::clone(&action),
                };
                if info.is_keys_first {
                    shortcuts.fallback.push(bound);
                } else {
                    shortcuts.eager.push(bound);
                }
            }
            let select_access = Rc::clone(ctx.access);
            row.selects.push(TxHandler::from_erased(move |mut s, tx| {
                if let Some(st) = select_access(s.reborrow()) {
                    st.close();
                }
                tx.set_keyboard_cues(false);
                action(s, tx);
            }));
        }
        if let Some(frame) = stack.last_mut() {
            frame.out.push(MenuEntry::item(row));
        }
    }
}

#[inline(never)]
fn build_shortcut_handler(entries: Vec<BoundShortcut>, access: OptLens) -> Option<KeyHandler> {
    if entries.is_empty() {
        return None;
    }
    Some(KeyHandler::from_erased(move |mut s: StateAccess<'_>, ev: &KeyEvent, tx: &mut Tx| {
        for entry in &entries {
            if entry.chord.matches_tx(ev, tx) {
                if let Some(st) = access(s.reborrow()) {
                    st.close();
                }
                tx.set_keyboard_cues(false);
                return (entry.action)(s, tx);
            }
        }
        false
    }))
}

impl Menubar {
    /// Builds an in-window [`Menubar`] directly from the same [`rune::MenuItem`] slice installed
    /// via [`rune::App::menu_item`] or [`rune::AppHandle::set_menu`].
    ///
    /// - Groups named top-level menus ([`rune::MenuItem::menu`]) in standard desktop order
    ///   (`File`, `Edit`, app menus in first-seen order, `Window`, `Help`), omitting macOS-only
    ///   [`MenuLocation::App`] and [`MenuLocation::Dock`] entries to match Windows' native bar.
    /// - Localizes each top-level menu title through [`rune::Label::Menu`].
    /// - Resolves [`rune::MenuItem::after`] anchors within each menu and submenu.
    /// - Preserves enabled/disabled state (including disabled submenus), checkmarks, separators,
    ///   explicit access keys (`access_key` / `menu_access_key`), formatted shortcut hints
    ///   ([`rune::Shortcut::menu_display`]), and arbitrarily nested submenus.
    /// - Picking an item closes the menu bar and invokes its original [`rune::MenuItem`] callback
    ///   with `(&mut S, &mut Tx)`.
    /// - Routes enabled items' [`rune::MenuItem::key_equivalent`] shortcuts while the bar is
    ///   mounted and reachable, honoring [`rune::MenuItem::keys_first`].
    ///
    /// Chain any [`Menubar`] styling or behavior setter (such as [`Self::control_size`],
    /// [`Self::label`], [`Self::gap`], or [`Self::alt_activation`]) before calling
    /// [`Self::build`].
    pub fn from_menu_items<S: 'static>(
        key: impl Into<String>,
        items: &[rune::MenuItem<S>],
        state: &MenubarState,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut MenubarState + 'static,
    ) -> Menubar {
        Self::from_menu_items_with_app_title(key, items, None, state, access)
    }

    /// Like [`Self::from_menu_items`], with an optional leftmost app-menu title (slot 0, ahead of
    /// `File` and `Edit`) for [`MenuLocation::App`] items.
    ///
    /// When `app_title` is `Some` (non-empty after trimming), all [`MenuLocation::App`] entries
    /// (including [`rune::MenuItem::about`]) are collected into slot 0 under that title, matching
    /// Rune's Win32 and Linux (`com.canonical.dbusmenu`) menu planners. Passing `None` or an
    /// empty/whitespace-only string omits [`MenuLocation::App`] entries identically to
    /// [`Self::from_menu_items`]. [`MenuLocation::Dock`] entries are always omitted.
    pub fn from_menu_items_with_app_title<S: 'static>(
        key: impl Into<String>,
        items: &[rune::MenuItem<S>],
        app_title: Option<&str>,
        state: &MenubarState,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut MenubarState + 'static,
    ) -> Menubar {
        let access: OptLens = Rc::new(pin_opt_lens(move |s| match s.cast::<S>() {
            Some(s) => Some(access(s)),
            None => None,
        }));
        Self::from_menu_items_inner(key.into(), items, app_title, state, access)
    }

    /// Like [`Self::from_menu_items`], accepting non-generic [`rune::ErasedMenuItem`] entries
    /// and a type-erased [`MenubarState`] lens over [`rune::StateAccess`].
    ///
    /// Shares the exact menu grouping, ordering, localization, shortcut routing, and submenu
    /// behavior of [`Self::from_menu_items`] without monomorphizing over an application state
    /// type `S`. Returning `None` from `access` safely skips state updates.
    pub fn from_erased_menu_items(
        key: impl Into<String>,
        items: &[ErasedMenuItem],
        state: &MenubarState,
        access: impl for<'a> Fn(StateAccess<'a>) -> Option<&'a mut MenubarState> + 'static,
    ) -> Menubar {
        Self::from_erased_menu_items_with_app_title(key, items, None, state, access)
    }

    /// Like [`Self::from_menu_items_with_app_title`], accepting non-generic
    /// [`rune::ErasedMenuItem`] entries and a type-erased [`MenubarState`] lens over
    /// [`rune::StateAccess`].
    pub fn from_erased_menu_items_with_app_title(
        key: impl Into<String>,
        items: &[ErasedMenuItem],
        app_title: Option<&str>,
        state: &MenubarState,
        access: impl for<'a> Fn(StateAccess<'a>) -> Option<&'a mut MenubarState> + 'static,
    ) -> Menubar {
        let access: OptLens = Rc::new(access);
        Self::from_menu_items_inner(key.into(), items, app_title, state, access)
    }

    fn from_menu_items_inner<S: 'static>(
        bar_key: String,
        items: &[rune::MenuItem<S>],
        app_title: Option<&str>,
        state: &MenubarState,
        access: OptLens,
    ) -> Menubar {
        let nodes: Vec<&dyn MenuNode> = items.iter().map(|item| item as &dyn MenuNode).collect();
        build_menubar_from_nodes(bar_key, &nodes, app_title, state, access)
    }
}

#[inline(never)]
fn build_menubar_from_nodes(
    bar_key: String,
    items: &[&dyn MenuNode],
    app_title: Option<&str>,
    state: &MenubarState,
    access: OptLens,
) -> Menubar {
    let app_title = app_title.map(str::trim).filter(|s| !s.is_empty());
    let mut app_items: Vec<&dyn MenuNode> = Vec::new();
    let mut groups: Vec<(&str, Vec<&dyn MenuNode>)> = Vec::new();
    for &item in items {
        match item.info().location {
            MenuLocation::App => {
                if app_title.is_some() {
                    app_items.push(item);
                }
            }
            MenuLocation::Named(name) => {
                if let Some((_, list)) = groups.iter_mut().find(|(n, _)| *n == name.as_str()) {
                    list.push(item);
                } else {
                    let pos = groups
                        .iter()
                        .position(|(n, _)| top_rank(n) > top_rank(name))
                        .unwrap_or(groups.len());
                    groups.insert(pos, (name.as_str(), vec![item]));
                }
            }
            _ => {}
        }
    }
    if let Some(title) = app_title
        && !app_items.is_empty()
    {
        if let Some(idx) = groups.iter().position(|(n, _)| *n == title) {
            let (_, mut named_items) = groups.remove(idx);
            app_items.append(&mut named_items);
        }
        groups.insert(0, (title, app_items));
    }

    let ctx = BuildCtx { bar_key: &bar_key, access: &access };
    let mut shortcuts = CollectedShortcuts::default();
    let mut slots = Vec::with_capacity(groups.len());
    let mut used_menu_keys: HashSet<String> = HashSet::with_capacity(groups.len());

    for (top_idx, (name, group_items)) in groups.into_iter().enumerate() {
        let base_menu_key = top_menu_key(&bar_key, name);
        let menu_key = if used_menu_keys.insert(base_menu_key.clone()) {
            base_menu_key
        } else {
            let disambiguated = format!("{base_menu_key}-{top_idx}");
            used_menu_keys.insert(disambiguated.clone());
            disambiguated
        };
        let menu_open = state.open_menu() == Some(menu_key.as_str());
        let top_access_key = group_items.iter().find_map(|d| d.info().menu_access_key);
        let entries = map_entries(
            &ctx,
            &group_items,
            true,
            menu_open,
            &[top_idx],
            &state.open_submenu,
            &mut shortcuts,
        );
        let mut menu = Menu::new(menu_key);
        menu.entries = entries;
        let title = rune::labels::label(Label::Menu(name));
        let mut slot = MenubarMenu::new(title, menu);
        if let Some(ch) = top_access_key {
            slot = slot.access_key(ch);
        }
        slots.push(slot);
    }

    let open_access = Rc::clone(&access);
    let eager = build_shortcut_handler(shortcuts.eager, Rc::clone(&access));
    let fallback = build_shortcut_handler(shortcuts.fallback, access);

    let mut bar = Menubar::new(bar_key).open(state.open_menu()).menus(slots);
    bar.change = Some(Rc::new(move |s: StateAccess<'_>, open: Option<&str>, _| {
        if let Some(st) = open_access(s) {
            st.set_open_menu(open);
        }
    }));
    bar.shortcut_eager = eager;
    bar.shortcut_fallback = fallback;
    bar
}

impl Menubar {
    /// Builds a configurable in-window [`Menubar`] from `items` when `!cx.has_native_menubar()`
    /// (Linux desktop, web, and Windows custom-titlebar or borderless windows), forwarding
    /// [`rune::Cx::app_menu_title`] into [`Self::from_menu_items_with_app_title`] (omitted on iOS
    /// where UIKit already installs [`MenuLocation::App`] items in `UIMenuSystem.mainSystem`),
    /// and returning `None` when the OS already displays a native menu bar.
    ///
    /// Unlike [`native_menu_bar`], this returns the [`Menubar`] builder before rendering so custom
    /// titlebars can configure styling (such as [`Self::keybind_shortcuts`] or
    /// [`Self::compact_trigger`]), split rendering via [`Self::build_triggers`] /
    /// [`Self::build_overlay`], or detach slots via [`Self::attach_shortcuts`] and
    /// [`Self::into_menus`].
    pub fn native<S: 'static>(
        key: impl Into<String>,
        items: &[rune::MenuItem<S>],
        state: &MenubarState,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut MenubarState + 'static,
        cx: &Cx<S>,
    ) -> Option<Menubar> {
        if cx.has_native_menubar() {
            return None;
        }
        // iOS/iPadOS reports `has_native_menubar() == false`, yet UIKit already installs
        // `MenuLocation::App` items into `UIMenuSystem.mainSystem`: omit slot 0 to avoid duplication.
        let app_title = if cfg!(target_os = "ios") { None } else { cx.app_menu_title() };
        Some(Self::from_menu_items_with_app_title(key, items, app_title, state, access))
    }

    /// Moves collected eager and fallback menu shortcut handlers onto `host`
    /// (`El::on_menu_shortcut_handler` / `El::on_menu_shortcut_fallback_handler`) so custom
    /// titlebars or window roots keep shortcuts active when extracting menus via
    /// [`Self::into_menus`] instead of rendering with [`Self::build`].
    pub fn attach_shortcuts(&mut self, mut host: El) -> El {
        if let Some(eager) = self.shortcut_eager.take() {
            host = host.on_menu_shortcut_handler(eager);
        }
        if let Some(fallback) = self.shortcut_fallback.take() {
            host = host.on_menu_shortcut_fallback_handler(fallback);
        }
        host
    }

    /// Consumes this [`Menubar`] and returns its top-level [`MenubarMenu`] slots for custom
    /// titlebar or menu-chrome layouts. Call [`Self::attach_shortcuts`] first if collected native
    /// shortcuts should stay routed on a host element.
    pub fn into_menus(self) -> Vec<MenubarMenu> {
        self.slots
    }
}

/// Renders an in-window [`Menubar`] fallback from `items` when `!cx.has_native_menubar()` (Linux
/// desktop, web, and Windows custom-titlebar or borderless windows), forwarding
/// [`rune::Cx::app_menu_title`] into [`Menubar::from_menu_items_with_app_title`] so slot-0 app
/// menus match native Windows and Linux bars identically (omitted on iOS where UIKit already
/// installs [`MenuLocation::App`] items in `UIMenuSystem.mainSystem`), and returning `None` when
/// the OS already displays a native menu bar (macOS and standard OS-decorated Windows windows).
pub fn native_menu_bar<S: 'static>(
    key: impl Into<String>,
    items: &[rune::MenuItem<S>],
    state: &MenubarState,
    access: impl for<'a> Fn(&'a mut S) -> &'a mut MenubarState + 'static,
    cx: &Cx<S>,
    kit: &Kit,
    layer: &mut Vec<El>,
) -> Option<El> {
    Menubar::native(key, items, state, access, cx).map(|bar| bar.build(kit, layer))
}

#[cfg(test)]
#[path = "native_tests.rs"]
mod tests;
