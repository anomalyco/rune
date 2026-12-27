//! App-owned open and nested-submenu state for [`Menu`], matching [`crate::SelectState`] and
//! [`crate::ComboboxState`].

use std::rc::Rc;

use rune::{
    AnyPressHandler, BoolHandler, El, Pick, Picked, PointerButton, PointerEvent, StateAccess, Tx,
    TxHandler,
};

use super::super::overlay::Modal;
use super::wiring::{Closers, SetOpen, close_submenus};
use super::{Menu, MenuEntry, MenuItem};
use crate::headless::Lens;
pub use crate::headless::{MenuEvent, MenuPhase, MenuState};

pub(super) fn pin_lens<T, F: for<'a> Fn(StateAccess<'a>) -> &'a mut T + 'static>(f: F) -> F {
    f
}

impl Menu {
    /// Binds this menu's open and nested-submenu state to an app-owned [`MenuState`] reached
    /// through `access` (following [`crate::Select::open_state`] and [`crate::Combobox`]).
    ///
    /// Automatically toggles on trigger press (preserving any existing press handler on the
    /// trigger and respecting `disabled` / `aria_disabled`), closes on `Escape`, outside press,
    /// middle click, and [`Self::modal_wheel_outside`], closes before invoking
    /// [`MenuItem::on_select`] when an enabled non-submenu item is picked (unless
    /// [`MenuItem::close_on_select`] is `false`), and drives any nested
    /// [`MenuItem::submenu_entries`] submenus. Any explicit [`Self::on_toggle`] or
    /// [`Self::on_close`] callback still runs afterwards as an observer hook regardless of call
    /// order.
    ///
    /// ```
    /// use rune_kit_core::{Button, Kit, Menu, MenuItem, MenuState};
    ///
    /// #[derive(Default)]
    /// struct App { menu: MenuState, saved: usize }
    ///
    /// let s = App::default();
    /// let k = Kit::neutral(true);
    /// let mut layer = Vec::new();
    /// let _trigger = Menu::new("file")
    ///     .trigger(Button::new("File").build(&k))
    ///     .open_state(&s.menu, |a: &mut App| &mut a.menu)
    ///     .item(MenuItem::new("Save").on_select(|a: &mut App| a.saved += 1))
    ///     .build(&k, &mut layer);
    /// ```
    pub fn open_state<S: 'static>(
        self,
        state: &MenuState,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut MenuState + 'static,
    ) -> Self {
        let lens = Rc::new(pin_lens(move |s| access(s.downcast::<S>())));
        self.open_state_lens(state, lens)
    }

    /// Like [`Self::open_state`], accepting a pre-erased [`Lens<MenuState>`] without threading
    /// `<S: 'static>` through caller signatures.
    pub fn open_state_lens(mut self, state: &MenuState, lens: Lens<MenuState>) -> Self {
        self.open = state.is_open();
        self.open_submenu = if state.is_open() { state.open_submenu_path().to_vec() } else { Vec::new() };
        self.state_lens = Some(lens);
        self
    }

    /// Registers a trigger press callback (open or close the dropdown menu). When paired with
    /// [`Self::open_state`], runs after [`MenuState::toggle`] as an observer hook.
    pub fn on_toggle<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_toggle_tx(move |s: &mut S, _: &mut Tx| f(s))
    }

    /// Like [`Self::on_toggle`], also passing the transaction [`Tx`] so opening or closing can
    /// focus, scroll, or announce in the same commit.
    pub fn on_toggle_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.toggle = Some(TxHandler::new(f));
        self
    }
}

impl MenuItem {
    /// Declares a submenu whose open state is tracked automatically by the enclosing
    /// [`Menu::open_state`]'s [`MenuState`] (at arbitrary nesting depth), without separate
    /// per-submenu booleans.
    ///
    /// Any [`Self::on_submenu`] or [`Self::on_submenu_tx`] callback attached to the same item
    /// still runs after `MenuState` updates as an observer hook. When rendered inside a menu
    /// without [`Menu::open_state`], the submenu stays closed unless replaced by [`Self::submenu`].
    ///
    /// ```
    /// use rune_kit_core::{MenuEntry, MenuItem};
    ///
    /// let _export = MenuItem::new("Export")
    ///     .key("export")
    ///     .submenu_entries(vec![MenuEntry::item(MenuItem::new("PDF"))]);
    /// ```
    pub fn submenu_entries(mut self, entries: Vec<MenuEntry>) -> Self {
        self.sub = Some((entries, false));
        self.auto_sub = true;
        self
    }

    /// Controls whether picking this item automatically closes an [`Menu::open_state`]-managed
    /// menu (default `true`). Pass `false` for toggles, checkboxes, or multi-step actions that
    /// should keep the menu and any open submenus open when activated.
    ///
    /// ```
    /// use rune_kit_core::MenuItem;
    ///
    /// let _toggle = MenuItem::new("Word Wrap").checked(true).close_on_select(false);
    /// ```
    pub fn close_on_select(mut self, close: bool) -> Self {
        self.close_on_pick = close;
        self
    }
}

pub(super) type MenuCloser = Rc<dyn Fn(StateAccess<'_>) -> bool>;

pub(super) fn compose_toggle(
    lens: Option<Lens<MenuState>>,
    user: Option<TxHandler>,
) -> Option<TxHandler> {
    let Some(lens) = lens else {
        return user;
    };
    Some(TxHandler::from_erased(move |mut s, tx| {
        let changed = {
            let st = lens(s.reborrow());
            let before = (st.phase(), st.open_submenu_path().len());
            st.step(MenuEvent::Toggle);
            (st.phase(), st.open_submenu_path().len()) != before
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

pub(super) fn compose_dismiss(
    lens: Option<Lens<MenuState>>,
    user: Option<TxHandler>,
    tree: Closers,
) -> Option<TxHandler> {
    if lens.is_none() && user.is_none() {
        return None;
    }
    Some(TxHandler::from_erased(move |mut s, tx| {
        let will_change = lens.as_ref().is_some_and(|lens| {
            let st = lens(s.reborrow());
            st.is_open() || !st.open_submenu_path().is_empty()
        });
        if will_change {
            tx.chain_step(|tx| close_submenus(&tree, s.reborrow(), tx));
        } else {
            close_submenus(&tree, s.reborrow(), tx);
        }
        if let Some(lens) = &lens {
            lens(s.reborrow()).close();
        }
        if let Some(cb) = &user {
            if will_change {
                tx.chain_step(|tx| cb.call(s, tx));
            } else {
                cb.call(s, tx);
            }
        }
    }))
}

pub(super) fn state_closer(lens: Option<&Lens<MenuState>>) -> Option<MenuCloser> {
    lens.cloned().map(|lens| -> MenuCloser {
        Rc::new(move |s| {
            let st = lens(s);
            let changed = st.is_open() || !st.open_submenu_path().is_empty();
            st.close();
            changed
        })
    })
}

/// Runs item selection: closes open submenus, closes an `open_state`-managed [`MenuState`],
/// clears keyboard cues when appropriate, and invokes user `on_select` callbacks without allowing
/// a user `tx.live_only()` call to suppress a view rebuild triggered by automatic state changes.
pub(super) fn run_item_select(
    mut s: StateAccess<'_>,
    tx: &mut Tx,
    closers: &[SetOpen],
    menu_closer: Option<&MenuCloser>,
    clear_cues: bool,
    calls: &[TxHandler],
) {
    let changed = if let Some(close_menu) = menu_closer {
        tx.chain_step(|tx| close_submenus(closers, s.reborrow(), tx));
        close_menu(s.reborrow())
    } else {
        close_submenus(closers, s.reborrow(), tx);
        false
    };
    if clear_cues {
        tx.set_keyboard_cues(false);
    }
    for call in calls {
        if changed {
            tx.chain_step(|tx| call.call(s.reborrow(), tx));
        } else {
            call.call(s.reborrow(), tx);
        }
    }
}

/// Collects the surface keys (`{key}-menu`, `{sub}-sub-menu`, …) of the root menu and every
/// currently open submenu so modal middle-click dismissal ignores clicks inside any open surface.
pub(super) fn open_menu_surface_keys(menu_key: &str, entries: &[MenuEntry]) -> Rc<[String]> {
    let mut keys = Vec::new();
    collect_surface_keys(menu_key, entries, &mut keys);
    keys.into()
}

fn collect_surface_keys(menu_key: &str, entries: &[MenuEntry], out: &mut Vec<String>) {
    out.push([menu_key, "-menu"].concat());
    let mut stack = vec![(menu_key.to_owned(), entries.iter().enumerate())];
    while let Some((cur_key, iter)) = stack.last_mut() {
        let Some((i, entry)) = iter.next() else {
            stack.pop();
            continue;
        };
        if let MenuEntry::Item(item) = entry
            && let Some((sub, true)) = &item.sub
        {
            let sub_key = [item.resolved_key(cur_key, i).as_str(), "-sub"].concat();
            out.push([sub_key.as_str(), "-menu"].concat());
            stack.push((sub_key, sub.iter().enumerate()));
        }
    }
}

/// Builds the modal dismiss scrim and modal wrapper for a [`Menu`], including outside middle-click
/// dismissal (since Rune's modal hit-blocker consumes outside middle clicks before they reach the
/// sibling scrim).
pub(super) fn modal_dismissal(
    scrim: String,
    close: TxHandler,
    secondary_repost: Option<bool>,
    surface_keys: Option<Rc<[String]>>,
) -> (El, Modal) {
    let middle = close.clone();
    let (scrim_el, modal) = crate::headless::dismissal_handler(scrim, close);
    let modal: Modal = Box::new(move |e| {
        let mut e = modal(e);
        if let Some(repost) = secondary_repost {
            e = e.modal_secondary_repost(repost);
        }
        match surface_keys {
            Some(keys) => e.on_any_press_handler(AnyPressHandler::any(
                move |button: PointerButton, p: PointerEvent, tx: &mut Tx| {
                    tx.live_only();
                    if button != PointerButton::Middle {
                        return;
                    }
                    let keys = keys.clone();
                    let middle = middle.clone();
                    tx.elements_at_with_erased(
                        p.window_x,
                        p.window_y,
                        Pick::new().transparent(true),
                        move |s, stack: Vec<Picked>, tx| {
                            let inside = stack.iter().any(|picked| {
                                picked.path().split('/').any(|seg| keys.iter().any(|k| k == seg))
                            });
                            if inside {
                                tx.live_only();
                            } else {
                                middle.call(s, tx);
                            }
                        },
                    );
                },
            )),
            None => e,
        }
    });
    (scrim_el, modal)
}

/// Recursively hydrates [`MenuItem::submenu_entries`] items from `open_path` and wires each one's
/// submenu toggle to update [`MenuState`] before running any user [`MenuItem::on_submenu_tx`].
pub(super) fn hydrate_auto_submenus(
    menu_key: &str,
    entries: &mut [MenuEntry],
    open_path: &[String],
    lens: &Lens<MenuState>,
) {
    hydrate_entries(menu_key, entries, open_path, lens, &mut Vec::new());
}

fn hydrate_entries(
    menu_key: &str,
    entries: &mut [MenuEntry],
    open_path: &[String],
    lens: &Lens<MenuState>,
    prefix: &mut Vec<String>,
) {
    let mut stack = vec![(menu_key.to_owned(), entries.iter_mut().enumerate(), false)];
    while let Some((cur_key, iter, pushed_prefix)) = stack.last_mut() {
        let Some((i, entry)) = iter.next() else {
            let pop_prefix = *pushed_prefix;
            stack.pop();
            if pop_prefix {
                prefix.pop();
            }
            continue;
        };
        let MenuEntry::Item(item) = entry else {
            continue;
        };
        let row_key = item.resolved_key(cur_key, i);
        let depth = prefix.len();
        let auto_sub = item.auto_sub;
        if let Some((sub_entries, open)) = &mut item.sub {
            if auto_sub {
                let is_open = open_path.len() > depth
                    && open_path[..depth] == prefix[..]
                    && open_path[depth] == row_key;
                *open = is_open;
                let user_toggle = item.sub_toggle.take();
                let lens_cb = lens.clone();
                let mut full_path = Vec::with_capacity(depth + 1);
                full_path.extend(prefix.iter().cloned());
                full_path.push(row_key.clone());
                item.sub_toggle = Some(BoolHandler::from_erased(move |mut s, next_open, tx| {
                    let changed = lens_cb(s.reborrow()).set_submenu_open(&full_path, next_open);
                    if let Some(user) = &user_toggle {
                        if changed {
                            tx.chain_step(|tx| user.call(s, next_open, tx));
                        } else {
                            user.call(s, next_open, tx);
                        }
                    }
                }));
            }
            let sub_menu_key = [row_key.as_str(), "-sub"].concat();
            prefix.push(row_key);
            stack.push((sub_menu_key, sub_entries.iter_mut().enumerate(), true));
        }
    }
}
