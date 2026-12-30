//! Pointer, keyboard, focus, modal, touch, gesture, drag, popup, dialog, IME and hit-test
//! runtime subsystems.
use super::*;

#[doc(hidden)] pub mod action;
#[doc(hidden)] pub mod api;
#[doc(hidden)] pub mod app_drag;
#[doc(hidden)] pub mod app_ime;
pub mod arena;
#[doc(hidden)] pub mod autoscroll;
#[doc(hidden)] pub mod capture;
#[doc(hidden)] pub mod directional_focus;
#[doc(hidden)] pub mod drop;
#[doc(hidden)] pub mod edge_drag;
#[doc(hidden)] pub mod field_menu;
#[doc(hidden)] pub mod file_dialog;
#[doc(hidden)] pub mod focus;
#[doc(hidden)] pub mod focus_machine;
#[doc(hidden)] pub mod gesture;
#[doc(hidden)] pub mod help;
#[doc(hidden)] pub mod help_look;
#[doc(hidden)] pub mod hit;
pub use hit::LargeContentItem;
#[doc(hidden)] pub mod hover;
#[doc(hidden)] pub mod hover_delay;
#[doc(hidden)] pub mod key_releases;
#[doc(hidden)] pub mod keymap;
#[doc(hidden)] pub mod keys;
#[doc(hidden)] pub mod long_press;
#[doc(hidden)] pub mod modal_focus;
#[doc(hidden)] pub mod modifier_keys;
#[doc(hidden)] pub mod paste;
#[doc(hidden)] pub mod physical;
#[doc(hidden)] pub mod pointer;
#[doc(hidden)] pub mod scoped_pointer;
#[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use pointer::PointerTarget;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[doc(hidden)] pub use pointer::InputWarmupScratch;
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use pointer::WarmupStage;
#[doc(hidden)] pub mod pay;
#[doc(hidden)] pub mod pointer_lock;
#[doc(hidden)] pub mod popup;
#[doc(hidden)] pub mod popup_fallback;
#[doc(hidden)] pub mod press_repeat;
#[doc(hidden)] pub mod press_run;
#[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod primary_selection;
#[doc(hidden)] pub mod secondary;
#[doc(hidden)] pub mod auth_session;
#[doc(hidden)] pub mod share;
#[doc(hidden)] pub mod system_context_menu;
#[doc(hidden)] pub mod titlebar;
#[doc(hidden)] pub mod touch;
#[doc(hidden)] pub mod touch_machine;
#[doc(hidden)] pub mod user_presence;


/// Result of routing a logical key press through handlers and built-in fallbacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum KeyOutcome {
    /// Nothing took the key.
    Ignored,
    /// Built-in keyboard scrolling took the key without running an app handler or changing
    /// view state: the key is consumed, and no view commit is needed.
    Scrolled,
    /// Built-in runtime handling (such as selectable-text Cmd+A / Cmd+C) took the key without
    /// running an app handler or mutating state: consumed, and no view commit is needed.
    Local,
    /// Tab reached a boundary under `preserve_host_focus(true)` and released Rune focus back to
    /// the host page: commit the blur/callbacks while leaving the key unconsumed so the browser
    /// advances DOM focus natively.
    FocusExited,
    /// A handler or state-changing action took the key.
    Handled,
}

impl KeyOutcome {
    #[inline]
    #[doc(hidden)] pub fn consumed(self) -> bool {
        !matches!(self, Self::Ignored | Self::FocusExited)
    }

    #[inline]
    #[doc(hidden)] pub fn commits(self) -> bool {
        matches!(self, Self::Handled | Self::FocusExited)
    }
}

/// Next slot in `root`'s pre-order subtree after `cur`, skipping retained exiting subtrees when
/// `root_present` is true.
#[inline]
pub(crate) fn next_preorder_descendant(
    tree: &types::TreeState,
    root: usize,
    root_present: bool,
    mut cur: usize,
) -> Option<usize> {
    let skip_exiting = |s: usize| root_present && tree.is_exiting(s);
    if !skip_exiting(cur)
        && let Some(c) = tree.children(cur).find(|&c| !skip_exiting(c))
    {
        return Some(c);
    }
    while cur != root {
        let mut sib = tree.next_sibling(cur);
        while let Some(s) = sib {
            if !skip_exiting(s) {
                return Some(s);
            }
            sib = tree.next_sibling(s);
        }
        cur = tree.parent_of(cur)?;
    }
    None
}

/// Stackless reverse pre-order walk of `root`'s subtree, skipping retained exiting subtrees when
/// `root` is present, stopping early on [`std::ops::ControlFlow::Break`].
#[inline]
pub(crate) fn for_each_rev_preorder<T>(
    tree: &types::TreeState,
    root: usize,
    mut visit: impl FnMut(usize) -> std::ops::ControlFlow<T>,
) -> Option<T> {
    let mut out = None;
    for_each_rev_preorder_dyn(tree, root, &mut |cur| match visit(cur) {
        std::ops::ControlFlow::Break(v) => {
            out = Some(v);
            true
        }
        std::ops::ControlFlow::Continue(()) => false,
    });
    out
}

#[inline(never)]
fn for_each_rev_preorder_dyn(
    tree: &types::TreeState,
    root: usize,
    visit: &mut dyn FnMut(usize) -> bool,
) -> bool {
    if tree.get_node(root).is_none() {
        return false;
    }
    let root_present = tree.is_present(root);
    let skip = |s: usize| root_present && tree.is_exiting(s);
    let descend_right = |mut u: usize| -> usize {
        while let Some(c) = tree.children_rev(u).find(|&c| !skip(c)) {
            u = c;
        }
        u
    };
    let mut cur = descend_right(root);
    loop {
        if visit(cur) {
            return true;
        }
        if cur == root {
            return false;
        }
        let mut prev = tree.prev_sibling(cur);
        while let Some(s) = prev {
            if !skip(s) {
                break;
            }
            prev = tree.prev_sibling(s);
        }
        cur = if let Some(p) = prev {
            descend_right(p)
        } else if let Some(p) = tree.parent_of(cur) {
            p
        } else {
            return false;
        };
    }
}

/// Stackless reverse pre-order walk over present nodes rooted at [`types::TreeState::root_slot`],
/// falling back to reverse slot order when `input_indices` is stale (e.g. direct test edits via
/// `nodes_replaced()` without `sync_topo()`).
#[inline]
pub(crate) fn for_each_rev_present_safe<T>(
    tree: &types::TreeState,
    mut visit: impl FnMut(usize) -> std::ops::ControlFlow<T>,
) -> Option<T> {
    let mut out = None;
    for_each_rev_present_safe_dyn(tree, &mut |cur| match visit(cur) {
        std::ops::ControlFlow::Break(v) => {
            out = Some(v);
            true
        }
        std::ops::ControlFlow::Continue(()) => false,
    });
    out
}

#[inline(never)]
fn for_each_rev_present_safe_dyn(
    tree: &types::TreeState,
    visit: &mut dyn FnMut(usize) -> bool,
) -> bool {
    if tree.fresh_input_indices().is_some() {
        let Some(root) = tree.root_slot().filter(|&r| tree.is_present(r)) else {
            return false;
        };
        for_each_rev_preorder_dyn(tree, root, visit)
    } else {
        tree.walk_nodes_rev().any(|(i, _)| visit(i))
    }
}

/// Finds the last present slot in pre-order matching `pred` (with stale-topology fallback via
/// [`for_each_rev_present_safe`]).
#[inline]
pub(crate) fn find_rev_present_safe(
    tree: &types::TreeState,
    mut pred: impl FnMut(usize) -> bool,
) -> Option<usize> {
    for_each_rev_present_safe(tree, |i| {
        if pred(i) {
            std::ops::ControlFlow::Break(i)
        } else {
            std::ops::ControlFlow::Continue(())
        }
    })
}
