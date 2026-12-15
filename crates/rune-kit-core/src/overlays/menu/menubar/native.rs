//! Bridge from native [`rune::MenuItem`] trees to an in-window [`Menubar`] fallback.
//!
//! Apps declare one [`rune::MenuItem`] tree for [`rune::App::menu_item`] /
//! [`rune::AppHandle::set_menu`], and render that same tree as an interactive in-window
//! [`Menubar`] whenever [`rune::Cx::has_native_menubar`] is `false` (Linux desktop, web, and
//! Windows custom-titlebar or borderless windows).

use std::collections::HashSet;
use std::rc::Rc;

use rune::{Chord, Cx, El, KeyEvent, KeyHandler, Label, MenuItemAction, MenuLocation, Tx};

use super::super::{Menu, MenuEntry, MenuItem as KitMenuItem};
use super::{Menubar, MenubarMenu};
use crate::Kit;

type StateAccess<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut MenubarState>;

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

struct BoundShortcut<S> {
    chord: Chord,
    action: MenuItemAction<S>,
}

struct CollectedShortcuts<S> {
    eager: Vec<BoundShortcut<S>>,
    fallback: Vec<BoundShortcut<S>>,
}

impl<S> Default for CollectedShortcuts<S> {
    fn default() -> Self {
        Self { eager: Vec::new(), fallback: Vec::new() }
    }
}

struct BuildCtx<'a, S> {
    bar_key: &'a str,
    access: &'a StateAccess<S>,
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
fn order_entries<'a, S>(entries: &[&'a rune::MenuItem<S>]) -> Vec<&'a rune::MenuItem<S>> {
    let mut ordered: Vec<(usize, &'a rune::MenuItem<S>)> = Vec::with_capacity(entries.len());
    let mut chained: Vec<(&'a str, usize)> = Vec::new();
    for (src_idx, &entry) in entries.iter().enumerate() {
        let insert_at = entry.after_anchor().and_then(|anchor| {
            let pos = chained
                .iter()
                .find(|(a, _)| *a == anchor)
                .and_then(|(_, id)| ordered.iter().position(|(i, _)| *i == *id))
                .or_else(|| {
                    ordered
                        .iter()
                        .position(|(_, d)| !d.is_separator() && d.item_id() == anchor)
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

fn map_entries<S: 'static>(
    ctx: &BuildCtx<'_, S>,
    entries: &[&rune::MenuItem<S>],
    ancestors_enabled: bool,
    menu_open: bool,
    prefix: &[usize],
    current_submenu: &[usize],
    shortcuts: &mut CollectedShortcuts<S>,
) -> Vec<MenuEntry> {
    let ordered = order_entries(entries);
    let mut used_keys: HashSet<String> = HashSet::with_capacity(ordered.len());
    let mut out = Vec::with_capacity(ordered.len());

    for (idx, item) in ordered.into_iter().enumerate() {
        if item.is_separator() {
            out.push(MenuEntry::Separator);
            continue;
        }
        let effective_enabled = ancestors_enabled && item.is_enabled();
        if let Some(children) = item.children() {
            let mut path = Vec::with_capacity(prefix.len() + 1);
            path.extend_from_slice(prefix);
            path.push(idx);
            let is_open = menu_open && effective_enabled && current_submenu.starts_with(&path);
            let child_refs: Vec<&rune::MenuItem<S>> = children.iter().collect();
            let sub_entries = map_entries(
                ctx,
                &child_refs,
                effective_enabled,
                menu_open,
                &path,
                current_submenu,
                shortcuts,
            );
            let mut row = KitMenuItem::new(item.title())
                .key(sub_menu_key(ctx.bar_key, &path))
                .disabled(!effective_enabled);
            if let Some(ch) = item.access_key_char() {
                row = row.access_key(ch);
            }
            if let Some(on) = item.checked_state() {
                row = row.checked(on);
            }
            row = row.submenu(sub_entries, is_open);
            if effective_enabled {
                let toggle_access = Rc::clone(ctx.access);
                let toggle_path: Rc<[usize]> = Rc::from(path);
                row = row.on_submenu(move |s: &mut S, open: bool| {
                    let st = toggle_access(s);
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
                });
            }
            out.push(MenuEntry::item(row));
            continue;
        }

        let clean_id = sanitize_key(item.item_id());
        let base_key = if clean_id.trim().is_empty() {
            format!("{}-item-{idx}", ctx.bar_key)
        } else {
            format!("{}-item-{clean_id}", ctx.bar_key)
        };
        let row_key = if used_keys.insert(base_key.clone()) {
            base_key
        } else {
            let disambiguated = format!("{base_key}-{idx}");
            used_keys.insert(disambiguated.clone());
            disambiguated
        };

        let mut row = KitMenuItem::new(item.title())
            .key(row_key)
            .disabled(!effective_enabled);
        if let Some(ch) = item.access_key_char() {
            row = row.access_key(ch);
        }
        if let Some(on) = item.checked_state() {
            row = row.checked(on);
        }
        if let Some(shortcut) = item.key_equivalent_shortcut() {
            row = row.shortcut(shortcut.menu_display()).with_auto_keycaps(shortcut.menu_keycaps());
        }
        if effective_enabled
            && let Some(action) = item.action()
        {
            if let Some(shortcut) = item.key_equivalent_shortcut() {
                let bound = BoundShortcut {
                    chord: shortcut.to_chord(),
                    action: action.clone(),
                };
                if item.is_keys_first() {
                    shortcuts.fallback.push(bound);
                } else {
                    shortcuts.eager.push(bound);
                }
            }
            let select_access = Rc::clone(ctx.access);
            row = row.on_select_tx(move |s: &mut S, tx: &mut Tx| {
                select_access(s).close();
                tx.set_keyboard_cues(false);
                action.call(s, tx);
            });
        }
        out.push(MenuEntry::item(row));
    }

    out
}

fn build_shortcut_handler<S: 'static>(
    entries: Vec<BoundShortcut<S>>,
    access: StateAccess<S>,
) -> Option<KeyHandler> {
    if entries.is_empty() {
        return None;
    }
    Some(KeyHandler::new(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
        for entry in &entries {
            if entry.chord.matches_tx(ev, tx) {
                access(s).close();
                tx.set_keyboard_cues(false);
                entry.action.call(s, tx);
                return true;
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
        let bar_key = key.into();
        let access: StateAccess<S> = Rc::new(access);
        let app_title = app_title.map(str::trim).filter(|s| !s.is_empty());
        let mut app_items: Vec<&rune::MenuItem<S>> = Vec::new();
        let mut groups: Vec<(&str, Vec<&rune::MenuItem<S>>)> = Vec::new();
        for item in items {
            match item.location() {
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
            let top_access_key = group_items.iter().find_map(|d| d.menu_access_key_char());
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

        let mut bar = Menubar::new(bar_key)
            .open(state.open_menu())
            .on_open_change(move |s: &mut S, open: Option<&str>| {
                open_access(s).set_open_menu(open);
            })
            .menus(slots);
        bar.shortcut_eager = eager;
        bar.shortcut_fallback = fallback;
        bar
    }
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
