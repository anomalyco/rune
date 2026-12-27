//! One-call `rune_kit::Menu::from_popup_menu` adapter for `rune::PopupMenuRequest`
//! (`App::on_popup_menu` fallback on Linux).

use std::borrow::Borrow;
use std::cell::RefCell;
use std::fmt::Write as _;
use std::rc::Rc;

use rune::{PopupAnchor, PopupEntry, PopupMenuRequest, Tx};

use super::menu::{Menu, MenuEntry, MenuItem};
use super::overlay::Placement;

type ResolveFn<S> = Rc<dyn Fn(&mut S, Option<&str>, &mut Tx)>;

fn sub_menu_key(menu_key: &str, path: &[usize]) -> String {
    let mut out = String::with_capacity(menu_key.len() + 5 + path.len() * 3);
    out.push_str(menu_key);
    out.push_str("-sub-");
    for (i, idx) in path.iter().enumerate() {
        if i > 0 {
            out.push('-');
        }
        write!(out, "{idx}").ok();
    }
    out
}

fn map_entries<S: 'static>(
    menu_key: &str,
    entries: &[PopupEntry],
    prefix: &[usize],
    current_open: &[usize],
    open_path: &Rc<RefCell<Vec<usize>>>,
    on_resolve: &ResolveFn<S>,
) -> Vec<MenuEntry> {
    struct PendingSub<'a> {
        title: &'a str,
        enabled: bool,
        access_key: Option<char>,
        badge: Option<&'a str>,
        is_open: bool,
    }
    struct Frame<'a> {
        iter: std::iter::Enumerate<std::slice::Iter<'a, PopupEntry>>,
        prefix: Vec<usize>,
        out: Vec<MenuEntry>,
        pending: Option<PendingSub<'a>>,
    }

    let mut stack = vec![Frame {
        iter: entries.iter().enumerate(),
        prefix: prefix.to_vec(),
        out: Vec::with_capacity(entries.len()),
        pending: None,
    }];

    loop {
        let next = stack.last_mut().and_then(|frame| frame.iter.next());
        let Some((idx, entry)) = next else {
            let Some(frame) = stack.pop() else {
                return Vec::new();
            };
            let Some(sub) = frame.pending else {
                return frame.out;
            };
            let path = frame.prefix;
            let sub_key = sub_menu_key(menu_key, &path);
            let toggle_open = Rc::clone(open_path);
            let mut row = MenuItem::new(sub.title)
                .key(sub_key)
                .disabled(!sub.enabled);
            if let Some(key) = sub.access_key {
                row = row.access_key(key);
            }
            if let Some(badge) = sub.badge {
                row = row.badge(badge);
            }
            let row = row
                .submenu(frame.out, sub.is_open)
                .on_submenu(move |_: &mut S, open: bool| {
                    let mut cur = toggle_open.borrow_mut();
                    if open {
                        cur.clear();
                        cur.extend_from_slice(&path);
                    } else if cur.starts_with(&path) {
                        cur.truncate(path.len() - 1);
                    }
                });
            if let Some(parent) = stack.last_mut() {
                parent.out.push(MenuEntry::item(row));
            }
            continue;
        };

        let mapped = match entry {
            PopupEntry::Separator => MenuEntry::Separator,
            PopupEntry::Item(item) => {
                let id = item.id().to_owned();
                let mut row = MenuItem::new(item.title())
                    .key(format!("{menu_key}-item-{id}"))
                    .disabled(!item.is_enabled())
                    .danger(item.is_destructive());
                if let Some(key) = item.access_key_char() {
                    row = row.access_key(key);
                }
                if item.is_checked() {
                    row = row.checked(true);
                }
                if let Some(shortcut) = item.key_equivalent_shortcut() {
                    row = row.shortcut(shortcut.menu_keycaps().join(if cfg!(target_os = "macos") { "" } else { "+" }));
                }
                if let Some(hint) = item.shortcut_hint_text() {
                    row = row.with_shortcut_hint(hint);
                }
                if let Some(badge) = item.badge_text() {
                    row = row.badge(badge);
                }
                let resolve = Rc::clone(on_resolve);
                let clear_open = Rc::clone(open_path);
                row = row.on_select_tx(move |s: &mut S, tx: &mut Tx| {
                    clear_open.borrow_mut().clear();
                    resolve(s, Some(&id), tx);
                });
                MenuEntry::item(row)
            }
            PopupEntry::Submenu { title, menu, enabled, .. } => {
                let mut path = match stack.last() {
                    Some(frame) => {
                        let mut p = Vec::with_capacity(frame.prefix.len() + 1);
                        p.extend_from_slice(&frame.prefix);
                        p
                    }
                    None => Vec::with_capacity(1),
                };
                path.push(idx);
                let is_open = *enabled && current_open.starts_with(&path);
                let children = menu.entries();
                stack.push(Frame {
                    iter: children.iter().enumerate(),
                    prefix: path,
                    out: Vec::with_capacity(children.len()),
                    pending: Some(PendingSub {
                        title,
                        enabled: *enabled,
                        access_key: menu.access_key_char(),
                        badge: menu.badge_text(),
                        is_open,
                    }),
                });
                continue;
            }
            _ => MenuEntry::Separator,
        };
        if let Some(frame) = stack.last_mut() {
            frame.out.push(mapped);
        }
    }
}

impl Menu {
    /// Builds an in-window [`Menu`] from a [`rune::PopupMenuRequest`] handed to
    /// [`rune::App::on_popup_menu`], ready to mount into `layer` with [`.build(&kit, &mut layer)`](Self::build).
    ///
    /// Maps every [`rune::PopupEntry`] (items, separators, disabled, checked, and destructive
    /// states, shortcut hints, badges, and arbitrarily nested submenus), anchors at `request.anchor_rect()`
    /// (dropping below the element, or covering it when `request.positioned()` is set) or at
    /// `request.point()`, flips/clamps and scrolls inside small windows via `El::anchored_fit`,
    /// invokes `on_resolve(state, Some(id), tx)` on pick or `on_resolve(state, None, tx)` on
    /// Escape or outside click, and follows [`PopupMenuRequest::is_open`] so menus already
    /// answered or dismissed by Rune (for example on window blur) stop mounting automatically.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune::{El, PopupMenuRequest, Tx};
    /// use rune_kit::{Kit, Menu};
    ///
    /// struct MyApp { popup: Option<PopupMenuRequest> }
    /// fn mount_popup(s: &MyApp, kit: &Kit, layer: &mut Vec<El>) {
    ///     if let Some(req) = &s.popup {
    ///         let _ = Menu::from_popup_menu("popup-fallback", req, |s: &mut MyApp, picked, tx: &mut Tx| {
    ///             s.popup = None;
    ///             tx.resolve_popup_menu(picked);
    ///         }).build(kit, layer);
    ///     }
    /// }
    /// ```
    #[inline]
    pub fn from_popup_menu<S: 'static>(
        key: impl Into<String>,
        request: impl Borrow<PopupMenuRequest>,
        on_resolve: impl Fn(&mut S, Option<&str>, &mut Tx) + 'static,
    ) -> Menu {
        Self::from_popup_menu_inner(key.into(), request.borrow(), Rc::new(on_resolve))
    }

    fn from_popup_menu_inner<S: 'static>(
        key: String,
        req: &PopupMenuRequest,
        on_resolve: ResolveFn<S>,
    ) -> Menu {
        let open_path = req.submenu_open_path();
        let current_open = RefCell::borrow(&open_path).clone();
        let entries = map_entries(&key, req.menu().entries(), &[], &current_open, &open_path, &on_resolve);
        let close_resolve = Rc::clone(&on_resolve);
        let close_open = Rc::clone(&open_path);
        let menu = Menu::new(key).on_close_tx(move |s: &mut S, tx: &mut Tx| {
            close_open.borrow_mut().clear();
            close_resolve(s, None, tx);
        });
        configure_popup_menu(menu, req, entries)
    }
}

fn configure_popup_menu(
    mut menu: Menu,
    req: &PopupMenuRequest,
    entries: Vec<MenuEntry>,
) -> Menu {
    menu = menu
        .label(rune::labels::label(rune::Label::ContextMenu))
        .min_width(req.min_width().max(160.0))
        .open(req.is_open());
    if let Some([x, y, w, h]) = req.anchor_rect() {
        if req.positioned().is_some() {
            // Anchor to the element's top edge across its full width so `BottomStart`
            // opens from its start edge (left in LTR, right in RTL) covering the trigger.
            menu = menu.with_anchor_rect([x, y, w, 0.0]).placement(Placement::BottomStart).gutter(0.0);
        } else {
            menu = menu.with_anchor_rect([x, y, w, h]).placement(Placement::BottomStart).gutter(4.0);
        }
        if let PopupAnchor::Key(anchor_key) = req.anchor() {
            menu = menu.focus_return(anchor_key.clone());
        }
    } else {
        let p = req.point();
        menu = menu.at(p.x, p.y);
    }
    for entry in entries {
        menu = match entry {
            MenuEntry::Item(i) => menu.item(*i),
            MenuEntry::Separator => menu.separator(),
            MenuEntry::Label(l) => menu.group_label(l),
            MenuEntry::Custom(e) => menu.custom(e),
        };
    }
    menu
}

#[cfg(test)]
#[path = "popup_menu_tests.rs"]
mod tests;
