//! macOS (`AppKit`) key-view loop linking and first-responder handoff primitives for hosted
//! [`NativeView`](super::super::NativeView) containers.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ptr;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{ClassType, msg_send, sel};
use objc2_app_kit::NSView;

use super::super::focus::FocusDir;
use super::views::TAB_STOP_CLASS_NAME;

/// Maximum hops when following an app-configured `nextKeyView` chain inside a hosted container.
const MAX_KEY_VIEW_CHAIN: usize = 256;

thread_local! {
    /// Set while Rune itself is transferring first responder into a hosted container so sentinel
    /// views and the KVO observer ignore transient responder transitions.
    static ENTERING: Cell<bool> = const { Cell::new(false) };
    /// Set while Rune itself is reclaiming first responder back to its main content view.
    static RECLAIMING: Cell<bool> = const { Cell::new(false) };
}

/// RAII guard restoring a thread-local boolean flag even across early returns or panics.
struct Guard {
    slot: &'static std::thread::LocalKey<Cell<bool>>,
    prev: bool,
}

impl Guard {
    fn enter(slot: &'static std::thread::LocalKey<Cell<bool>>) -> Self {
        let prev = slot.with(|c| c.replace(true));
        Self { slot, prev }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.slot.with(|c| c.set(self.prev));
    }
}

/// Whether Rune is currently running an internal `enter` or `reclaim` responder transition.
#[inline]
pub(super) fn is_guard_active() -> bool {
    ENTERING.with(Cell::get) || RECLAIMING.with(Cell::get)
}

/// Whether `obj` is one of Rune's zero-size `RuneNativeViewTabStop` sentinel views.
#[inline]
pub(super) fn is_tab_stop(obj: &AnyObject) -> bool {
    obj.class().name() == TAB_STOP_CLASS_NAME
}

/// Returns a retained snapshot of `view`'s direct subviews.
///
/// # Safety
/// Caller guarantees AppKit main thread and a live `NSView` (`AnyObject`).
unsafe fn direct_subviews(view: &AnyObject) -> Vec<Retained<AnyObject>> {
    // SAFETY: main-thread `-[NSView subviews]` read and per-element retain.
    unsafe {
        let subs: *mut AnyObject = msg_send![view, subviews];
        let Some(subs) = subs.as_ref() else {
            return Vec::new();
        };
        let count: usize = msg_send![subs, count];
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let child: *mut AnyObject = msg_send![subs, objectAtIndex: i];
            if let Some(ret) = Retained::retain(child) {
                out.push(ret);
            }
        }
        out
    }
}

/// Depth-first traversal of visible descendants of `root`, stopping recursion at matching views
/// so `NSTextField` field editors and `WKWebView` private subviews remain untouched.
///
/// # Safety
/// Caller guarantees AppKit main thread and live `NSView` pointers.
unsafe fn collect_descendants(
    root: &AnyObject,
    predicate: &dyn Fn(&AnyObject) -> bool,
    out: &mut Vec<Retained<AnyObject>>,
) {
    // SAFETY: caller guarantees main thread and live `NSView`.
    let children = unsafe { direct_subviews(root) };
    for child in children {
        if out.len() >= MAX_KEY_VIEW_CHAIN {
            return;
        }
        if is_tab_stop(&child) {
            continue;
        }
        // SAFETY: main-thread `-[NSView isHidden]` read on retained subview.
        let hidden: bool = unsafe { msg_send![&*child, isHidden] };
        if hidden {
            continue;
        }
        if predicate(&child) {
            out.push(child);
        } else {
            // SAFETY: caller guarantees main thread; `child` is retained.
            unsafe { collect_descendants(&child, predicate, out) };
        }
    }
}

/// Collects candidate focusable views inside `container`: views with `canBecomeKeyView == YES`
/// first (respecting macOS Full Keyboard Access and skipping `NSTextField` field editors /
/// `WKWebView` internals), falling back to `acceptsFirstResponder == YES` only when no
/// `canBecomeKeyView` descendant exists.
///
/// # Safety
/// Caller guarantees AppKit main thread and a live `NSView` (`container`).
unsafe fn collect_key_candidates(container: &AnyObject) -> Vec<Retained<AnyObject>> {
    let mut out = Vec::new();
    // SAFETY: caller guarantees main thread and live `NSView` tree.
    unsafe {
        collect_descendants(
            container,
            &|v| {
                // SAFETY: `v` is a retained live `NSView` queried on the AppKit main thread.
                unsafe { msg_send![v, canBecomeKeyView] }
            },
            &mut out,
        );
    }
    if !out.is_empty() {
        return out;
    }
    // SAFETY: caller guarantees main thread and live `NSView` tree.
    unsafe {
        collect_descendants(
            container,
            &|v| {
                // SAFETY: `v` is a retained live `NSView` queried on the AppKit main thread.
                unsafe { msg_send![v, acceptsFirstResponder] }
            },
            &mut out,
        );
    }
    out
}

/// Reorders `candidates` to honor any explicit in-container `nextKeyView` chain the application
/// configured, preserving DFS order for unlinked candidates and breaking cycles cleanly.
///
/// # Safety
/// Caller guarantees AppKit main thread and live `NSView` objects.
unsafe fn order_by_existing_chain(
    container: &AnyObject,
    candidates: Vec<Retained<AnyObject>>,
) -> Vec<Retained<AnyObject>> {
    if candidates.len() <= 1 {
        return candidates;
    }
    let ptrs: Vec<*const AnyObject> = candidates.iter().map(Retained::as_ptr).collect();
    let mut has_pred = vec![false; candidates.len()];
    let mut next_idx: Vec<Option<usize>> = vec![None; candidates.len()];
    let mut any_link = false;

    for (i, cand) in candidates.iter().enumerate() {
        // SAFETY: main-thread `-[NSView nextKeyView]` and `isDescendantOf:` queries.
        let nxt: *mut AnyObject = unsafe { msg_send![&**cand, nextKeyView] };
        // SAFETY: `nxt` is null or a live `NSView *` on the main thread.
        let Some(nxt_ref) = (unsafe { nxt.as_ref() }) else {
            continue;
        };
        if is_tab_stop(nxt_ref) {
            continue;
        }
        // SAFETY: main-thread `-[NSView isDescendantOf:]` query on live views.
        let inside: bool = unsafe { msg_send![nxt_ref, isDescendantOf: container] };
        if !inside {
            continue;
        }
        if let Some(j) = ptrs.iter().position(|&p| ptr::eq(p, ptr::from_ref(nxt_ref)))
            && j != i
        {
            next_idx[i] = Some(j);
            has_pred[j] = true;
            any_link = true;
        }
    }
    if !any_link {
        return candidates;
    }

    let mut visited = vec![false; candidates.len()];
    let mut ordered = Vec::with_capacity(candidates.len());
    // Start from chain heads (no in-container predecessor) first, then any cycle members.
    for pass in 0..2 {
        for start in 0..candidates.len() {
            if visited[start] || (pass == 0 && has_pred[start]) {
                continue;
            }
            let mut cur = Some(start);
            let mut steps = 0usize;
            while let Some(idx) = cur {
                if visited[idx] || steps >= MAX_KEY_VIEW_CHAIN {
                    break;
                }
                visited[idx] = true;
                ordered.push(Retained::clone(&candidates[idx]));
                cur = next_idx[idx];
                steps += 1;
            }
        }
    }
    ordered
}

/// Links `before -> first -> ... -> last -> after` around the focusable views inside `container`.
/// Leaves `after.nextKeyView = nil` so AppKit stops on the sentinel instead of wandering to
/// unrelated window chrome or wrapping behind Rune's back.
///
/// # Safety
/// Caller guarantees AppKit main thread and live `NSView` pointers.
pub(super) unsafe fn link_key_views(before: &AnyObject, container: &AnyObject, after: &AnyObject) {
    // SAFETY: caller guarantees main thread and live `NSView` references.
    let candidates = unsafe { collect_key_candidates(container) };
    // SAFETY: caller guarantees main thread and live `NSView` references.
    let ordered = unsafe { order_by_existing_chain(container, candidates) };
    let nil: *const AnyObject = ptr::null();
    if ordered.is_empty() {
        // SAFETY: clearing stale `nextKeyView` links on owned sentinels on the main thread.
        unsafe {
            let _: () = msg_send![before, setNextKeyView: nil];
            let _: () = msg_send![after, setNextKeyView: nil];
        }
        return;
    }
    // SAFETY: wiring `nextKeyView` across live `NSView`s in the same `ClipView` subtree.
    unsafe {
        let _: () = msg_send![before, setNextKeyView: &*ordered[0]];
        for pair in ordered.windows(2) {
            let cur_next: *mut AnyObject = msg_send![&*pair[0], nextKeyView];
            if !ptr::eq(cur_next.cast_const(), Retained::as_ptr(&pair[1])) {
                let _: () = msg_send![&*pair[0], setNextKeyView: &*pair[1]];
            }
        }
        let last = &ordered[ordered.len() - 1];
        let _: () = msg_send![&**last, setNextKeyView: after];
        let _: () = msg_send![after, setNextKeyView: nil];
    }
}

/// Finds `container`'s sibling `before`/`after` sentinel views inside its `ClipView` superview
/// and refreshes the key-view loop (invoked from `ContainerView::didAddSubview:`).
///
/// # Safety
/// Caller guarantees AppKit main thread and live `container`.
pub(super) unsafe fn link_key_views_for_container(container: &NSView) {
    let cont_obj = (container as *const NSView).cast::<AnyObject>();
    // SAFETY: main-thread `-[NSView superview]` read on live container.
    let sup: *mut AnyObject = unsafe { msg_send![cont_obj, superview] };
    // SAFETY: `sup` is null or a live `ClipView *` on the main thread.
    let Some(sup) = (unsafe { sup.as_ref() }) else {
        return;
    };
    // SAFETY: main-thread read of `sup`'s direct subviews (`[before, container, after]`).
    let subs = unsafe { direct_subviews(sup) };
    let mut stops = subs.into_iter().filter(|s| is_tab_stop(s));
    let (Some(before), Some(after)) = (stops.next(), stops.next()) else {
        return;
    };
    // SAFETY: `before`, `cont_obj`, and `after` are live `NSView`s on the main thread.
    unsafe { link_key_views(&before, &*cont_obj, &after) };
}

/// Shared responder ancestry helper handling direct `NSView` descendants and `NSTextField` field
/// editors (`NSTextView` whose `delegate` resides inside `root`).
///
/// # Safety
/// Caller guarantees AppKit main thread and live ObjC objects (when non-null).
unsafe fn is_responder_in(
    responder: *mut AnyObject,
    root: &AnyObject,
    include_root_and_stops: bool,
) -> bool {
    // SAFETY: `responder` is null or a live `NSResponder *` on the main thread.
    let Some(resp) = (unsafe { responder.as_ref() }) else {
        return false;
    };
    if ptr::eq(ptr::from_ref(resp), ptr::from_ref(root)) {
        return include_root_and_stops;
    }
    if !include_root_and_stops && is_tab_stop(resp) {
        return false;
    }
    let ns_view_cls = NSView::class();
    // SAFETY: standard main-thread `NSObject` / `NSView` class and ancestry queries.
    unsafe {
        let is_view: bool = msg_send![resp, isKindOfClass: ns_view_cls];
        if !is_view {
            return false;
        }
        let desc: bool = msg_send![resp, isDescendantOf: root];
        if desc {
            return true;
        }
        let has_delegate: bool = msg_send![resp, respondsToSelector: sel!(delegate)];
        if has_delegate {
            let del: *mut AnyObject = msg_send![resp, delegate];
            if let Some(del) = del.as_ref() {
                let del_is_view: bool = msg_send![del, isKindOfClass: ns_view_cls];
                if del_is_view
                    && (include_root_and_stops || !ptr::eq(ptr::from_ref(del), ptr::from_ref(root)))
                {
                    let del_desc: bool = msg_send![del, isDescendantOf: root];
                    return del_desc;
                }
            }
        }
        false
    }
}

/// Whether `responder` is an app-owned descendant of `container` (excluding `container` itself
/// and sentinel views), including an `NSTextField` field editor (`NSTextView`).
///
/// # Safety
/// Caller guarantees AppKit main thread and live ObjC objects (when non-null).
pub(super) unsafe fn is_responder_inside_container(
    responder: *mut AnyObject,
    container: &AnyObject,
) -> bool {
    // SAFETY: forwarded to `is_responder_in`.
    unsafe { is_responder_in(responder, container, false) }
}

/// Whether `responder` equals or is a descendant of `root` (including sentinels and field editors).
///
/// # Safety
/// Caller guarantees AppKit main thread and live ObjC objects (when non-null).
pub(super) unsafe fn is_responder_inside_view(
    responder: *mut AnyObject,
    root: &AnyObject,
) -> bool {
    // SAFETY: forwarded to `is_responder_in`.
    unsafe { is_responder_in(responder, root, true) }
}

/// Transfers first responder into `container` starting from its first (`Forward`) or last
/// (`Backward`) valid key view. Uses `selectKeyViewFollowingView:` /
/// `selectKeyViewPrecedingView:` first so `NSWindow.keyViewSelectionDirection` is set for
/// `WKWebView`, falling back to `makeFirstResponder:` if AppKit skipped over candidates (e.g.
/// `acceptsFirstResponder`-only views). If no descendant accepts, restores `winit_view`.
///
/// # Safety
/// Caller guarantees AppKit main thread and live `NSWindow` / `NSView` references.
pub(super) unsafe fn enter_container(
    window: &AnyObject,
    winit_view: &AnyObject,
    clip: &AnyObject,
    before: &AnyObject,
    container: &AnyObject,
    after: &AnyObject,
    dir: FocusDir,
) -> bool {
    // SAFETY: main-thread visibility query on live `ClipView`.
    let hidden: bool = unsafe { msg_send![clip, isHidden] };
    if hidden {
        return false;
    }
    // SAFETY: caller guarantees main thread and live views.
    unsafe { link_key_views(before, container, after) };

    let _guard = Guard::enter(&ENTERING);
    // SAFETY: `selectKeyViewFollowingView:` / `selectKeyViewPrecedingView:` set AppKit's key-view
    // selection direction (`NSSelectingNext` / `NSSelectingPrevious`) so `WKWebView` focuses its
    // first or last focusable DOM element.
    unsafe {
        if dir.is_backward() {
            let _: () = msg_send![window, selectKeyViewPrecedingView: after];
        } else {
            let _: () = msg_send![window, selectKeyViewFollowingView: before];
        }
        let resp: *mut AnyObject = msg_send![window, firstResponder];
        if is_responder_inside_container(resp, container) {
            return true;
        }
        // Fallback: try `makeFirstResponder:` directly on the first/last candidate.
        let candidates = order_by_existing_chain(container, collect_key_candidates(container));
        let indices: Box<dyn Iterator<Item = usize>> = if dir.is_backward() {
            Box::new((0..candidates.len()).rev())
        } else {
            Box::new(0..candidates.len())
        };
        for idx in indices {
            let ok: bool = msg_send![window, makeFirstResponder: &*candidates[idx]];
            if ok {
                let after_resp: *mut AnyObject = msg_send![window, firstResponder];
                if is_responder_inside_container(after_resp, container) {
                    return true;
                }
            }
        }
    }
    drop(_guard);
    // SAFETY: nothing inside `container` accepted focus; restore Rune's content view if focus
    // landed on a sentinel inside `clip`.
    let _restored = unsafe { reclaim_to_content_view(window, winit_view, Some(clip)) };
    false
}

/// Restores `winit_view` as `window.firstResponder` when `firstResponder` is currently inside
/// `scope` (or any view when `scope` is `None`), or when AppKit reset `firstResponder` to `window`
/// itself / `nil` after hiding or detaching a focused native view.
///
/// # Safety
/// Caller guarantees AppKit main thread and live `NSWindow` / `NSView` references.
pub(super) unsafe fn reclaim_to_content_view(
    window: &AnyObject,
    winit_view: &AnyObject,
    scope: Option<&AnyObject>,
) -> bool {
    let _guard = Guard::enter(&RECLAIMING);
    // SAFETY: main-thread `firstResponder` inspection and `makeFirstResponder:` restoration.
    unsafe {
        let resp: *mut AnyObject = msg_send![window, firstResponder];
        if ptr::eq(resp.cast_const(), ptr::from_ref(winit_view)) {
            return true;
        }
        let should_reclaim = resp.is_null()
            || ptr::eq(resp.cast_const(), ptr::from_ref(window))
            || match scope {
                Some(root) => is_responder_inside_view(resp, root),
                None => true,
            };
        if !should_reclaim {
            return false;
        }
        msg_send![window, makeFirstResponder: winit_view]
    }
}