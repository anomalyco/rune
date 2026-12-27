//! Internal type-erased callbacks, style propagation, and submenu helpers for [`super::Menu`].

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use rune::{BoolHandler, Color, El, Key, KeyEvent, StateAccess, Tx, TxHandler, el};

use super::super::overlay::Placement;
use super::super::popover::anchored;
use super::{MenuEntry, aim};
use crate::{Kit, MenuCheckPlacement, headless};

/// How long the pointer rests on a row before its submenu opens.
pub(super) const SUBMENU_HOVER_DELAY: Duration = Duration::from_millis(200);
/// How long the pointer rests on a sibling row (outside an open submenu's safe triangle) before
/// closing the open submenu or switching to the sibling's submenu.
pub(super) const SUBMENU_SWITCH_DELAY: Duration = Duration::from_millis(100);

pub(super) type SetOpen = BoolHandler;
/// Closers of every controlled submenu open in a menu, its nested submenus' included.
pub(super) type Closers = Rc<[SetOpen]>;

/// Keeps clicks on menu padding, separators, group labels and disabled items inside the surface
/// instead of letting them fall through to a non-modal dismiss scrim beneath.
pub(super) fn shield_surface(e: El) -> El {
    e.hit().on_press(TxHandler::any(|tx| tx.live_only())).preserve_focus_on_press(true)
}

/// Pushes a non-modal anchored menu surface (and optional dismiss scrim + Escape handler) into
/// `layer`.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_non_modal_overlay(
    k: &Kit,
    layer: &mut Vec<El>,
    scrim: String,
    dismiss: Option<TxHandler>,
    explicit_focus_return: Option<String>,
    surface: El,
    anchor_key: &str,
    placement: Placement,
    gutter: f32,
    wheel_outside: bool,
    secondary_repost: Option<bool>,
) {
    let surface = match dismiss {
        Some(close) => {
            let middle = close.clone();
            let mut scrim_el = headless::scrim_handler(scrim, close.clone())
                .hover_passes_below()
                .anchored_backdrop(anchor_key)
                .on_middle_press(middle);
            if wheel_outside {
                scrim_el = scrim_el.wheel_dismiss_below(true);
            }
            if let Some(repost) = secondary_repost {
                scrim_el = scrim_el.modal_secondary_repost(repost);
            }
            layer.push(scrim_el);
            let escape_close = match explicit_focus_return {
                Some(target) => TxHandler::from_erased(move |s, tx| {
                    close.call(s, tx);
                    tx.return_focus(target.clone(), true);
                }),
                None => close,
            };
            shield_surface(surface).on_escape_handler(escape_close)
        }
        None => surface,
    };
    layer.push(anchored(k, surface, anchor_key, placement, gutter));
}

#[derive(Default)]
struct MountedTriggers {
    entries: Vec<(String, u64)>,
}

fn rest_mounted_triggers(store: &mut MountedTriggers, commit_gen: u64) {
    store.entries.retain(|&(_, g)| commit_gen > 0 && g == commit_gen);
    if store.entries.is_empty() {
        store.entries.shrink_to_fit();
    } else {
        let cap = store.entries.len().saturating_mul(2).max(8);
        if store.entries.capacity() > cap {
            store.entries.shrink_to(cap);
        }
    }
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
        if store.entries.len() >= 64 {
            store.entries.retain(|&(_, g)| g == commit);
        }
        store.entries.push((key.to_owned(), commit));
    }
}

pub(super) fn trigger_built_this_commit(key: &str) -> bool {
    let commit = rune::runtime_commit_generation();
    let store = mounted_triggers();
    let store = store.borrow();
    store.entries.iter().any(|(k, g)| k == key && *g == commit)
}

/// Resolves a menu's anchor key, placement, and gutter, pushing any virtual rect/point anchor
/// into `layer`.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_anchor(
    layer: &mut Vec<El>,
    menu_key: &str,
    anchor_key: &str,
    scope_key: Option<&str>,
    anchor_rect: Option<[f32; 4]>,
    at: Option<(f32, f32)>,
    placement: Placement,
    gutter: f32,
) -> (Placement, f32, String) {
    match (anchor_rect, at) {
        (Some([x, y, w, h]), _) => {
            let rect_key = [menu_key, "-anchor"].concat();
            push_virtual_anchor(
                layer,
                menu_key,
                scope_key,
                el().key(rect_key.as_str()).absolute(x, y).size(w, h).unmirrored().a11y_hidden(),
            );
            (placement, gutter, rect_key)
        }
        (None, Some((x, y))) => {
            let point = [menu_key, "-point"].concat();
            push_virtual_anchor(
                layer,
                menu_key,
                scope_key,
                el().key(point.as_str()).absolute(x, y).size(0.0, 0.0).unmirrored().a11y_hidden(),
            );
            (Placement::BottomStart, 0.0, point)
        }
        (None, None) => (placement, gutter, anchor_key.to_owned()),
    }
}

/// Pushes a synthetic point or rect anchor into `layer`, wrapping it in an
/// [`El::anchored_backdrop`] container tied to `scope_key` when a mounted trigger exists so the
/// anchor (and overlays chained from it) join any enclosing modal scope and lift above it.
fn push_virtual_anchor(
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
pub(super) fn close_submenus(closers: &[SetOpen], mut s: StateAccess<'_>, tx: &mut Tx) {
    for close in closers {
        close.call(s.reborrow(), false, tx);
    }
}

/// Closes every open controlled sibling submenu whose entry index differs from `keep`.
/// Returns whether at least one sibling closer ran.
pub(super) fn close_other_submenus(
    closers: &[(usize, String, SetOpen)],
    keep: usize,
    mut s: StateAccess<'_>,
    tx: &mut Tx,
) -> bool {
    let mut changed = false;
    for (i, _, close) in closers {
        if *i != keep {
            close.call(s.reborrow(), false, tx);
            changed = true;
        }
    }
    changed
}

/// Collects the closers of `entries`' open controlled submenus and of submenus open inside them.
pub(super) fn open_submenus(entries: &[MenuEntry], out: &mut Vec<SetOpen>) {
    let mut stack = vec![entries.iter()];
    while let Some(iter) = stack.last_mut() {
        let Some(entry) = iter.next() else {
            stack.pop();
            continue;
        };
        if let MenuEntry::Item(item) = entry
            && let Some((sub, true)) = &item.sub
        {
            if let Some(toggle) = &item.sub_toggle {
                out.push(toggle.clone());
            }
            stack.push(sub.iter());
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
    pub(super) keybind_shortcuts: Option<bool>,
}

#[derive(Clone, Copy)]
pub(super) struct MenuStyle {
    pub(super) standard: bool,
    pub(super) look: Look,
    pub(super) leading_check: bool,
    pub(super) trailing_slots: u8,
    pub(super) show_cues: bool,
}
