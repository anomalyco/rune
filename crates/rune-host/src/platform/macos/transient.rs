//! macOS child-window (`transient_for`) attachment, synchronous placement, and immediate hide.
//!
//! Uses only public AppKit APIs (`addChildWindow:ordered:`, `removeChildWindow:`, `parentWindow`,
//! `childWindows`, `orderWindow:relativeTo:`, and `+[NSWindow windowNumbersWithOptions:]`).

use std::ptr;
use std::sync::{Arc, Weak};

use rune_objc::app_kit::{NSWindow, NSWindowOrderingMode};
use rune_objc::foundation::NSThread;
use rune_objc::{NSPoint, NSRect, NSSize, NSUInteger, autoreleasepool};
use winit::platform::macos::WindowExtMacOS;
use winit::window::Window;

use crate::window::handle::transient::{
    child_content_rect_in_appkit, needs_child_attach, pick_top_sibling_window_number,
};
use crate::window::handle::{NativeWindow, WindowHandle};
use crate::{TransientOutcome, TransientParent};

/// `NSWindowNumberListAllSpaces` (public `NSWindowNumberListOptions` flag; excludes
/// `NSWindowNumberListAllApplications` so only this process's windows are queried).
const NS_WINDOW_NUMBER_LIST_ALL_SPACES: NSUInteger = 1 << 4;

/// Bound on ancestor traversal when checking for parent-child cycles.
const MAX_ANCESTOR_DEPTH: usize = 64;

fn would_cycle(child: &NSWindow, parent: &NSWindow) -> bool {
    if ptr::eq(child, parent) {
        return true;
    }
    let mut cursor = parent.parent_window();
    for _ in 0..MAX_ANCESTOR_DEPTH {
        let Some(ancestor) = cursor else {
            return false;
        };
        if ptr::eq(child, &*ancestor) {
            return true;
        }
        cursor = ancestor.parent_window();
    }
    true
}

/// Attaches `child` to `parent` with `NSWindowAbove` and orders `child` above all of `parent`'s
/// other visible child windows (including non-Rune ones) without activating the app or stealing
/// key focus.
fn attach_and_order_above_ns(child: &NSWindow, parent: &NSWindow) -> bool {
    if would_cycle(child, parent) {
        return false;
    }
    autoreleasepool(|| {
        let siblings: Vec<isize> = parent
            .child_windows()
            .into_iter()
            .filter(|w| !ptr::eq(&**w, child) && w.is_visible())
            .map(|w| w.window_number())
            .filter(|&n| n > 0)
            .collect();
        if let Some(current_parent) = child.parent_window() {
            // Detach from any prior parent, and re-attach when already under `parent` so AppKit
            // refreshes `child` as the newest member of `parent`'s child-window ordering group.
            current_parent.remove_child_window(child);
        }
        parent.add_child_window(child, NSWindowOrderingMode::Above);
        let ordered = if siblings.is_empty() {
            Vec::new()
        } else {
            NSWindow::window_numbers_with_options(NS_WINDOW_NUMBER_LIST_ALL_SPACES)
        };
        if let Some(anchor) =
            pick_top_sibling_window_number(&ordered, &siblings, parent.window_number())
        {
            child.order_window(NSWindowOrderingMode::Above, anchor);
        }
        if !child.is_visible() {
            child.order_front(None);
        }
        true
    })
}

/// Attaches and orders `child` above `parent`'s siblings unless it is already visibly attached to
/// `parent`, so repeated `place_in_parent` moves (for example during a drag) and deferred host
/// `Show` syncs do not detach/re-attach or disturb newer sibling ordering.
fn ensure_attached_ns(child: &NSWindow, parent: &NSWindow) -> bool {
    let attached_to_parent = child
        .parent_window()
        .is_some_and(|current| ptr::eq(&*current, parent));
    if !needs_child_attach(child.is_visible(), attached_to_parent) {
        return true;
    }
    attach_and_order_above_ns(child, parent)
}

/// Detaches `child` from its current AppKit `parentWindow`, if any. No-op off the main thread.
#[doc(hidden)]
pub fn detach_ns_window(child: &NSWindow) {
    if !NSThread::is_main_thread() {
        return;
    }
    if let Some(parent) = child.parent_window() {
        parent.remove_child_window(child);
    }
}

/// Detaches `window` (or its adopting `NSPanel`) from its current AppKit `parentWindow`, if any.
#[doc(hidden)]
pub fn detach(window: &Window) {
    if !NSThread::is_main_thread() {
        return;
    }
    if let Some(ns) = super::ns_window(window) {
        detach_ns_window(&ns);
    }
}

/// Validates and records `parent` on `child_handle` at native window creation without calling
/// `addChildWindow:ordered:` (which can prematurely order a `visible: false` window on screen).
#[doc(hidden)]
pub fn configure(
    window: &Window,
    child_handle: &WindowHandle,
    parent: Option<&TransientParent>,
) -> Option<TransientOutcome> {
    let Some(parent) = parent else {
        child_handle.set_transient_parent_weak(Weak::new());
        return None;
    };
    let TransientParent::Window(parent_handle) = parent else {
        child_handle.set_transient_parent_weak(Weak::new());
        return Some(TransientOutcome::Unsupported);
    };
    if Arc::ptr_eq(&child_handle.native, &parent_handle.native) {
        child_handle.set_transient_parent_weak(Weak::new());
        return Some(TransientOutcome::ParentGone);
    }
    child_handle.set_transient_parent_weak(Arc::downgrade(&parent_handle.native));
    if !NSThread::is_main_thread() {
        return Some(TransientOutcome::Unsupported);
    }
    let Some(parent_win) = parent_handle.native.live_window() else {
        return Some(TransientOutcome::ParentGone);
    };
    let (Some(child_ns), Some(parent_ns)) = (super::ns_window(window), super::ns_window(&parent_win))
    else {
        return Some(TransientOutcome::ParentGone);
    };
    if would_cycle(&child_ns, &parent_ns) {
        Some(TransientOutcome::ParentGone)
    } else {
        Some(TransientOutcome::Applied)
    }
}

/// Orders a newly created ordinary macOS window front after deferred setup, attaching it to its
/// configured [`TransientParent::Window`] when live.
#[doc(hidden)]
pub fn order_front_initial(
    window: &Window,
    child_handle: &WindowHandle,
    parent: Option<&TransientParent>,
    focus: bool,
) {
    if NSThread::is_main_thread()
        && let Some(TransientParent::Window(parent_handle)) = parent
        && !Arc::ptr_eq(&child_handle.native, &parent_handle.native)
        && let Some(parent_win) = parent_handle.native.live_window()
        && let (Some(child_ns), Some(parent_ns)) =
            (super::ns_window(window), super::ns_window(&parent_win))
    {
        window.cancel_pending_hide();
        if attach_and_order_above_ns(&child_ns, &parent_ns) {
            if focus {
                child_ns.make_key_and_order_front(None);
            }
            return;
        }
    }
    if parent.is_none() && super::handover::apply_incoming_placement(window) {
        return;
    }
    super::order_front(window, focus);
}

/// Ensures `window` is attached to `parent` if `parent` is still alive and `window` is not already
/// visibly attached to it.
#[doc(hidden)]
pub fn ensure_attached_weak(window: &Window, parent: &Weak<NativeWindow>) -> bool {
    if !NSThread::is_main_thread() {
        return false;
    }
    let Some(parent_native) = parent.upgrade() else {
        return false;
    };
    let Some(parent_win) = parent_native.live_window() else {
        return false;
    };
    let (Some(child_ns), Some(parent_ns)) = (super::ns_window(window), super::ns_window(&parent_win))
    else {
        return false;
    };
    ensure_attached_ns(&child_ns, &parent_ns)
}

/// Shows an ordinary window attached to `parent` without activating the app or taking key focus.
/// Returns `false` when `parent` is absent or closed so the caller can fall back to
/// [`super::show_without_focus`].
#[doc(hidden)]
pub fn show_attached_without_focus(window: &Window, parent: &Weak<NativeWindow>) -> bool {
    if !NSThread::is_main_thread() {
        return false;
    }
    let Some(parent_native) = parent.upgrade() else {
        return false;
    };
    let Some(parent_win) = parent_native.live_window() else {
        return false;
    };
    let (Some(child_ns), Some(parent_ns)) = (super::ns_window(window), super::ns_window(&parent_win))
    else {
        return false;
    };
    window.cancel_pending_hide();
    ensure_attached_ns(&child_ns, &parent_ns)
}

/// Synchronously sets `child`'s content rect (in logical points from `parent`'s content top-left)
/// and restores `alpha` and pointer hit-testing. If `child` is hidden or not yet attached to
/// `parent`, attaches it and orders it above all of `parent`'s other visible child windows without
/// taking key focus; if already visible and attached to `parent`, leaves attachment and z-order
/// untouched.
#[doc(hidden)]
pub fn place_and_show(
    child: &Window,
    parent: &Window,
    frame: [f32; 4],
    alpha: f64,
    hittest: bool,
) -> bool {
    if !NSThread::is_main_thread() {
        return false;
    }
    let (Some(child_ns), Some(parent_ns)) = (super::ns_window(child), super::ns_window(parent))
    else {
        return false;
    };
    if would_cycle(&child_ns, &parent_ns) {
        return false;
    }
    let pc = parent_ns.content_rect_for_frame_rect(parent_ns.frame());
    let Some([x, y, w, h]) = child_content_rect_in_appkit(
        [pc.origin.x, pc.origin.y, pc.size.width, pc.size.height],
        frame,
    ) else {
        return false;
    };
    let content_rect = NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
    let outer_rect = child_ns.frame_rect_for_content_rect(content_rect);
    if child_ns.frame() != outer_rect {
        child_ns.set_frame(outer_rect, true);
    }
    child_ns.set_alpha_value(alpha);
    child_ns.set_ignores_mouse_events(!hittest);
    child.cancel_pending_hide();
    ensure_attached_ns(&child_ns, &parent_ns)
}

/// Synchronously detaches `window` (or its adopting `NSPanel`) from any parent window and orders
/// it out before returning. Returns `false` off the main thread or when no native window exists.
#[doc(hidden)]
pub fn hide_now(window: &Window) -> bool {
    if !NSThread::is_main_thread() {
        return false;
    }
    let Some(ns) = super::ns_window(window) else {
        return false;
    };
    detach_ns_window(&ns);
    ns.order_out(None);
    true
}

/// Brings a visible `window` in front of this app's other windows without activating it or
/// stealing keyboard focus. When `window` is attached to an AppKit parent window, re-orders it
/// above all of that parent's other visible child windows (including non-Rune ones).
#[doc(hidden)]
pub fn raise_without_focus(window: &Window) -> bool {
    if !NSThread::is_main_thread() {
        return false;
    }
    let Some(w) = super::ns_window(window) else {
        return false;
    };
    if !w.is_visible() {
        return false;
    }
    if let Some(parent) = w.parent_window() {
        return attach_and_order_above_ns(&w, &parent);
    }
    w.order_front(None);
    true
}

/// Current logical content size of `window` (or its adopting `NSPanel`) in AppKit points.
#[doc(hidden)]
pub fn current_content_size(window: &Window) -> Option<(f32, f32)> {
    if !NSThread::is_main_thread() {
        return None;
    }
    let ns = super::ns_window(window)?;
    let size = ns.content_rect_for_frame_rect(ns.frame()).size;
    (size.width.is_finite() && size.height.is_finite() && size.width > 0.0 && size.height > 0.0)
        .then_some((size.width.max(1.0) as f32, size.height.max(1.0) as f32))
}
