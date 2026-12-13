//! Internal type-erased callbacks, style propagation, and submenu helpers for [`super::Menu`].

use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use rune::{Color, El, Key, KeyEvent, Tx, TxHandler, el};

use super::{MenuEntry, aim};
use crate::MenuCheckPlacement;

/// How long the pointer rests on a row before its submenu opens.
pub(super) const SUBMENU_HOVER_DELAY: Duration = Duration::from_millis(200);
/// How long the pointer rests on a sibling row (outside an open submenu's safe triangle) before
/// closing the open submenu or switching to the sibling's submenu.
pub(super) const SUBMENU_SWITCH_DELAY: Duration = Duration::from_millis(100);

pub(super) type AnyState = dyn Any + 'static;
pub(super) type SetOpen = Rc<dyn Fn(&mut AnyState, bool, &mut Tx)>;
pub(super) type HoverFn = Rc<dyn Fn(&mut AnyState, bool, &mut Tx)>;
pub(super) type KeyFn = Rc<dyn Fn(&mut AnyState, &KeyEvent, &mut Tx) -> bool>;
pub(super) type PressFn = Rc<dyn Fn(&mut AnyState, &mut Tx)>;
pub(super) type Bind<F> = Rc<dyn Fn(El, F) -> El>;
/// Closers of every controlled submenu open in a menu, its nested submenus' included.
pub(super) type Closers = Rc<[SetOpen]>;
/// `Menu::on_close`'s close callback, bound once the menu knows which submenus to close with it.
pub(super) type Dismiss = Box<dyn FnOnce(Closers) -> TxHandler>;

/// Keeps clicks on menu padding, separators, group labels and disabled items inside the surface
/// instead of letting them fall through to a non-modal dismiss scrim beneath.
pub(super) fn shield_surface(e: El) -> El {
    e.hit().on_press(TxHandler::any(|tx| tx.live_only())).preserve_focus_on_press(true)
}

#[derive(Default)]
struct MountedTriggers {
    entries: Vec<(String, u64)>,
}

fn rest_mounted_triggers(store: &mut MountedTriggers, commit_gen: u64) {
    store.entries.retain(|&(_, g)| g == commit_gen);
}

fn mounted_triggers() -> Rc<RefCell<MountedTriggers>> {
    rune::runtime_slot(MountedTriggers::default, Some(rest_mounted_triggers))
}

/// Records that `Menu::build_trigger` mounted a real trigger for `key` during this commit so
/// a paired `Menu::build_overlay` using `Menu::at` / `context_menu` joins its modal scope on
/// Frame 0 (before layout metrics exist).
pub(super) fn note_trigger_built(key: &str) {
    let commit = rune::runtime_commit_generation();
    let store = mounted_triggers();
    let mut store = store.borrow_mut();
    if let Some(entry) = store.entries.iter_mut().find(|(k, _)| k == key) {
        entry.1 = commit;
    } else {
        store.entries.push((key.to_owned(), commit));
    }
}

pub(super) fn trigger_built_this_commit(key: &str) -> bool {
    let commit = rune::runtime_commit_generation();
    let store = mounted_triggers();
    let store = store.borrow();
    store.entries.iter().any(|(k, g)| k == key && *g == commit)
}

/// Pushes a synthetic point or rect anchor into `layer`, wrapping it in an
/// [`El::anchored_backdrop`] container tied to `scope_key` when a mounted trigger exists so the
/// anchor (and overlays chained from it) join any enclosing modal scope and lift above it.
pub(super) fn push_virtual_anchor(
    layer: &mut Vec<El>,
    menu_key: &str,
    scope_key: Option<&str>,
    node: El,
) {
    if let Some(scope_key) = scope_key {
        layer.push(
            el().key([menu_key, "-anchor-host"].concat())
                .role("none")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .anchored_backdrop(scope_key)
                .a11y_hidden()
                .child(node),
        );
    } else {
        layer.push(node);
    }
}

/// Closes the menu's open controlled submenus, so the next time it opens they start closed.
pub(super) fn close_submenus(closers: &[SetOpen], s: &mut AnyState, tx: &mut Tx) {
    for close in closers {
        close(&mut *s, false, tx);
    }
}

/// Closes every open controlled sibling submenu whose entry index differs from `keep`.
/// Returns whether at least one sibling closer ran.
pub(super) fn close_other_submenus(
    closers: &[(usize, String, SetOpen)],
    keep: usize,
    s: &mut AnyState,
    tx: &mut Tx,
) -> bool {
    let mut changed = false;
    for (i, _, close) in closers {
        if *i != keep {
            close(&mut *s, false, tx);
            changed = true;
        }
    }
    changed
}

/// Collects the closers of `entries`' open controlled submenus and of submenus open inside them.
pub(super) fn open_submenus(entries: &[MenuEntry], out: &mut Vec<SetOpen>) {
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

/// A submenu's open callback ([`super::MenuItem::on_submenu`] / [`super::MenuItem::on_submenu_tx`])
/// with the app's state type erased, and binders that attach state-typed hover, key and press
/// handlers, so a menu can wire its rows without being generic over the app.
#[derive(Clone)]
pub(super) struct SubToggle {
    pub(super) set: SetOpen,
    pub(super) hover: Bind<HoverFn>,
    pub(super) key: Bind<KeyFn>,
    pub(super) press: Bind<PressFn>,
}

impl SubToggle {
    pub(super) fn new<S: 'static>(f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> SubToggle {
        SubToggle {
            set: Rc::new(move |s: &mut AnyState, open: bool, tx: &mut Tx| {
                if let Some(s) = s.downcast_mut::<S>() {
                    f(s, open, tx);
                }
            }),
            hover: Rc::new(|e: El, h: HoverFn| {
                e.on_hover_change(move |s: &mut S, inside: bool, tx: &mut Tx| h(s as &mut AnyState, inside, tx))
            }),
            key: Rc::new(|e: El, h: KeyFn| {
                e.chain_on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| h(s as &mut AnyState, ev, tx))
            }),
            press: Rc::new(|e: El, h: PressFn| {
                e.on_press(move |s: &mut S, tx: &mut Tx| h(s as &mut AnyState, tx))
            }),
        }
    }
}

/// One state-erased [`super::MenuItem::on_hover`] callback paired with a typed
/// `El::on_hover_change` binder so rows can compose user hover previews with internal submenu hover
/// timing without making `Menu` generic over app state.
#[derive(Clone)]
pub(super) struct HoverEntry {
    pub(super) call: HoverFn,
    pub(super) bind: Bind<HoverFn>,
}

impl HoverEntry {
    pub(super) fn new<S: 'static>(f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        Self {
            call: Rc::new(move |s: &mut AnyState, inside: bool, tx: &mut Tx| {
                if let Some(s) = s.downcast_mut::<S>() {
                    f(s, inside, tx);
                }
            }),
            bind: Rc::new(|e: El, h: HoverFn| {
                e.on_hover_change(move |s: &mut S, inside: bool, tx: &mut Tx| h(s as &mut AnyState, inside, tx))
            }),
        }
    }
}

pub(super) fn plain(ev: &KeyEvent) -> bool {
    ev.mods == rune::Mods::default()
}

/// The arrows that enter and leave a submenu where the key arrived: Right and Left, swapped
/// right to left, as the submenu's chevron and Rune's focus navigation swap.
pub(super) fn submenu_arrows(tx: &Tx) -> (Key, Key) {
    match tx.key_direction() {
        rune::Direction::Rtl => (Key::Left, Key::Right),
        _ => (Key::Right, Key::Left),
    }
}

/// What a row of a menu with controlled submenus does when the pointer rests on it.
pub(super) struct RowHover {
    pub(super) bind: Bind<HoverFn>,
    /// This row's entry index, so it doesn't close its own submenu.
    pub(super) index: usize,
    /// The menu's open submenus: entry index, submenu key, and closer, shared by every row.
    pub(super) close: Rc<[(usize, String, SetOpen)]>,
    /// Key of the enclosing menu surface, for safe-triangle aim-cone lookups.
    pub(super) menu_key: String,
    /// Per-runtime safe-triangle state shared across this menu and its open submenu.
    pub(super) aim: Rc<RefCell<aim::MenuAimStore>>,
}

/// A menu's own padding, separator spacing, inner border, backdrop, check column and selected row
/// fill overrides; `None` keeps the theme's.
#[derive(Clone, Copy, Default)]
pub(super) struct Look {
    pub(super) padding: Option<f32>,
    pub(super) separator_spacing: Option<(f32, f32)>,
    pub(super) border: Option<f32>,
    pub(super) border_color: Option<Color>,
    pub(super) backdrop_blur: Option<f32>,
    pub(super) surface_fill: Option<Color>,
    pub(super) check_placement: Option<MenuCheckPlacement>,
    pub(super) check_color: Option<Color>,
    pub(super) selected_fill: Option<Color>,
}

#[derive(Clone, Copy)]
pub(super) struct MenuStyle {
    pub(super) standard: bool,
    pub(super) look: Look,
    pub(super) leading_check: bool,
    pub(super) trailing_slots: u8,
    pub(super) show_cues: bool,
}
