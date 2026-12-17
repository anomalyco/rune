//! macOS (`AppKit`) key-view loop linking and first-responder handoff primitives for hosted
//! [`NativeView`](super::super::NativeView) containers.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ffi::CStr;
use std::ptr;

use rune_objc::app_kit::{NSResponder, NSView, NSWindow};
use rune_objc::runtime::{class_getName, object_getClass};
use rune_objc::{AnyObject, BOOL, Retained, class, from_objc_bool, msg_send, sel};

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
#[doc(hidden)] pub fn is_guard_active() -> bool {
    ENTERING.with(Cell::get) || RECLAIMING.with(Cell::get)
}

/// Whether `obj` is one of Rune's zero-size `RuneNativeViewTabStop` sentinel views.
#[inline]
#[doc(hidden)] pub fn is_tab_stop(obj: &AnyObject) -> bool {
    // SAFETY: `obj` is a live Objective-C instance; `object_getClass` returns its class pointer.
    let cls = unsafe { object_getClass(ptr::from_ref(obj)) };
    if cls.is_null() {
        return false;
    }
    // SAFETY: `cls` is a non-null registered class whose name is a static NUL-terminated C string.
    unsafe { CStr::from_ptr(class_getName(cls)) == TAB_STOP_CLASS_NAME }
}

/// Checked runtime downcast from any live Objective-C object to [`NSView`].
#[inline]
#[doc(hidden)] pub fn downcast_view(obj: &AnyObject) -> Option<&NSView> {
    // SAFETY: `obj` is a live `NSObject` instance; `isKindOfClass:` checks `NSView` membership.
    let ok: BOOL = unsafe { msg_send![obj, isKindOfClass: ptr::from_ref(class!(NSView))] };
    if from_objc_bool(ok) {
        // SAFETY: verified `obj` is an `NSView`; both types are align-1 ZST opaque wrappers.
        Some(unsafe { &*ptr::from_ref(obj).cast::<NSView>() })
    } else {
        None
    }
}

#[inline]
fn can_become_key_view(view: &NSView) -> bool {
    // SAFETY: `view` is a live `NSView` on the AppKit main thread.
    let ok: BOOL = unsafe { msg_send![view, canBecomeKeyView] };
    from_objc_bool(ok)
}

#[inline]
fn is_descendant_of(view: &NSView, ancestor: &NSView) -> bool {
    // SAFETY: `view` and `ancestor` are live `NSView`s on the AppKit main thread.
    let ok: BOOL = unsafe { msg_send![view, isDescendantOf: ptr::from_ref(ancestor)] };
    from_objc_bool(ok)
}

#[inline]
unsafe fn next_key_view(view: &NSView) -> Option<Retained<NSView>> {
    // SAFETY: caller guarantees `view` is a live `NSView` on the main thread.
    let raw: *mut NSView = unsafe { msg_send![view, nextKeyView] };
    // SAFETY: retains borrowed `+0` `NSView *` if non-null.
    unsafe { Retained::retain_raw(raw) }
}

#[inline]
unsafe fn set_next_key_view(view: &NSView, next: Option<&NSView>) {
    let next_ptr = next.map_or(ptr::null(), ptr::from_ref);
    // SAFETY: caller guarantees `view` and optional `next` are live `NSView`s on the main thread.
    unsafe {
        let (): () = msg_send![view, setNextKeyView: next_ptr];
    }
}

/// Returns a retained snapshot of `view`'s direct subviews.
fn direct_subviews(view: &NSView) -> Vec<Retained<NSView>> {
    let subs = view.subviews();
    (0..subs.count())
        .filter_map(|i| {
            subs.object_at_index(i).map(|obj| {
                // SAFETY: `-[NSView subviews]` contains `NSView` instances.
                unsafe { obj.cast::<NSView>() }
            })
        })
        .collect()
}

/// Depth-first traversal of visible descendants of `root`, stopping recursion at matching views
/// so `NSTextField` field editors and `WKWebView` private subviews remain untouched.
fn collect_descendants(
    root: &NSView,
    predicate: &dyn Fn(&NSView) -> bool,
    out: &mut Vec<Retained<NSView>>,
) {
    for child in direct_subviews(root) {
        if out.len() >= MAX_KEY_VIEW_CHAIN {
            return;
        }
        if is_tab_stop(child.as_any_object()) || child.is_hidden() {
            continue;
        }
        if predicate(&child) {
            out.push(child);
        } else {
            collect_descendants(&child, predicate, out);
        }
    }
}

/// Collects candidate focusable views inside `container`: views with `canBecomeKeyView == YES`
/// first (respecting macOS Full Keyboard Access and skipping `NSTextField` field editors /
/// `WKWebView` internals), falling back to `acceptsFirstResponder == YES` only when no
/// `canBecomeKeyView` descendant exists.
fn collect_key_candidates(container: &NSView) -> Vec<Retained<NSView>> {
    let mut out = Vec::new();
    collect_descendants(container, &can_become_key_view, &mut out);
    if !out.is_empty() {
        return out;
    }
    collect_descendants(container, &|v| v.accepts_first_responder(), &mut out);
    out
}

/// Reorders `candidates` to honor any explicit in-container `nextKeyView` chain the application
/// configured, preserving DFS order for unlinked candidates and breaking cycles cleanly.
fn order_by_existing_chain(
    container: &NSView,
    candidates: Vec<Retained<NSView>>,
) -> Vec<Retained<NSView>> {
    if candidates.len() <= 1 {
        return candidates;
    }
    let ptrs: Vec<*const NSView> = candidates.iter().map(|c| c.as_ptr().cast_const()).collect();
    let mut has_pred = vec![false; candidates.len()];
    let mut next_idx: Vec<Option<usize>> = vec![None; candidates.len()];
    let mut any_link = false;

    for (i, cand) in candidates.iter().enumerate() {
        // SAFETY: `cand` is a live retained `NSView` on the main thread; AppKit keeps active
        // key-view targets valid (or clears them on dealloc).
        let Some(nxt) = (unsafe { next_key_view(cand) }) else {
            continue;
        };
        if is_tab_stop(nxt.as_any_object()) || !is_descendant_of(&nxt, container) {
            continue;
        }
        if let Some(j) = ptrs.iter().position(|&p| ptr::eq(p, nxt.as_ptr().cast_const()))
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
#[doc(hidden)] pub fn link_key_views(before: &NSView, container: &NSView, after: &NSView) {
    let candidates = collect_key_candidates(container);
    let ordered = order_by_existing_chain(container, candidates);
    if ordered.is_empty() {
        // SAFETY: clearing stale `nextKeyView` links on owned sentinels on the main thread.
        unsafe {
            set_next_key_view(before, None);
            set_next_key_view(after, None);
        }
        return;
    }
    // SAFETY: wiring `nextKeyView` across live `NSView`s in the same `ClipView` subtree;
    // AppKit retains every mounted subview and `Backend` owns both sentinel views.
    unsafe {
        set_next_key_view(before, Some(&ordered[0]));
        for pair in ordered.windows(2) {
            let cur_next = next_key_view(&pair[0]);
            if cur_next.as_deref().is_none_or(|n| !ptr::eq(n, &*pair[1])) {
                set_next_key_view(&pair[0], Some(&pair[1]));
            }
        }
        let last = &ordered[ordered.len() - 1];
        set_next_key_view(last, Some(after));
        set_next_key_view(after, None);
    }
}

/// Finds `container`'s sibling `before`/`after` sentinel views inside its `ClipView` superview
/// and refreshes the key-view loop (invoked from `ContainerView::didAddSubview:`).
#[doc(hidden)] pub fn link_key_views_for_container(container: &NSView) {
    let Some(sup) = container.superview() else {
        return;
    };
    let subs = direct_subviews(&sup);
    let mut stops = subs.into_iter().filter(|s| is_tab_stop(s.as_any_object()));
    let (Some(before), Some(after)) = (stops.next(), stops.next()) else {
        return;
    };
    link_key_views(&before, container, &after);
}

/// Shared responder ancestry helper handling direct `NSView` descendants and `NSTextField` field
/// editors (`NSTextView` whose `delegate` resides inside `root`).
fn is_responder_in(
    responder: Option<&NSResponder>,
    root: &NSView,
    include_root_and_stops: bool,
) -> bool {
    let Some(resp) = responder else {
        return false;
    };
    let root_resp: &NSResponder = root;
    if ptr::eq(resp, root_resp) {
        return include_root_and_stops;
    }
    if !include_root_and_stops && is_tab_stop(resp.as_any_object()) {
        return false;
    }
    let Some(resp_view) = downcast_view(resp.as_any_object()) else {
        return false;
    };
    if is_descendant_of(resp_view, root) {
        return true;
    }
    if resp_view.responds_to_selector(sel!(delegate)) {
        // SAFETY: `resp_view` responded to `delegate` on the main thread (e.g. an `NSTextField`
        // field editor `NSTextView`); retaining the returned object keeps it live for the check.
        let del = unsafe {
            let raw: *mut AnyObject = msg_send![resp_view, delegate];
            Retained::retain_raw(raw)
        };
        if let Some(del_view) = del.as_deref().and_then(downcast_view)
            && (include_root_and_stops || !ptr::eq(del_view, root))
        {
            return is_descendant_of(del_view, root);
        }
    }
    false
}

/// Whether `responder` is an app-owned descendant of `container` (excluding `container` itself
/// and sentinel views), including an `NSTextField` field editor (`NSTextView`).
#[doc(hidden)] pub fn is_responder_inside_container(
    responder: Option<&NSResponder>,
    container: &NSView,
) -> bool {
    is_responder_in(responder, container, false)
}

/// Whether `responder` equals or is a descendant of `root` (including sentinels and field editors).
#[doc(hidden)] pub fn is_responder_inside_view(responder: Option<&NSResponder>, root: &NSView) -> bool {
    is_responder_in(responder, root, true)
}

/// Transfers first responder into `container` starting from its first (`Forward`) or last
/// (`Backward`) valid key view. Uses `selectKeyViewFollowingView:` /
/// `selectKeyViewPrecedingView:` first so `NSWindow.keyViewSelectionDirection` is set for
/// `WKWebView`, falling back to `makeFirstResponder:` if AppKit skipped over candidates (e.g.
/// `acceptsFirstResponder`-only views). If no descendant accepts, restores `winit_view`.
#[doc(hidden)] pub fn enter_container(
    window: &NSWindow,
    winit_view: &NSView,
    clip: &NSView,
    before: &NSView,
    container: &NSView,
    after: &NSView,
    dir: FocusDir,
) -> bool {
    if clip.is_hidden() {
        return false;
    }
    link_key_views(before, container, after);

    let _guard = Guard::enter(&ENTERING);
    // `selectKeyViewFollowingView:` / `selectKeyViewPrecedingView:` set AppKit's key-view
    // selection direction (`NSSelectingNext` / `NSSelectingPrevious`) so `WKWebView` focuses its
    // first or last focusable DOM element.
    // SAFETY: `window`, `before`, and `after` are live main-thread AppKit objects.
    unsafe {
        if dir.is_backward() {
            let (): () = msg_send![window, selectKeyViewPrecedingView: ptr::from_ref(after)];
        } else {
            let (): () = msg_send![window, selectKeyViewFollowingView: ptr::from_ref(before)];
        }
    }
    if is_responder_inside_container(window.first_responder().as_deref(), container) {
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
        let resp: &NSResponder = &candidates[idx];
        if window.make_first_responder(Some(resp))
            && is_responder_inside_container(window.first_responder().as_deref(), container)
        {
            return true;
        }
    }
    drop(_guard);
    // Nothing inside `container` accepted focus; restore Rune's content view if focus landed on a
    // sentinel inside `clip`.
    let _restored = reclaim_to_content_view(window, winit_view, Some(clip));
    false
}

/// Restores `winit_view` as `window.firstResponder` when `firstResponder` is currently inside
/// `scope` (or any view when `scope` is `None`), or when AppKit reset `firstResponder` to `window`
/// itself / `nil` after hiding or detaching a focused native view.
#[doc(hidden)] pub fn reclaim_to_content_view(
    window: &NSWindow,
    winit_view: &NSView,
    scope: Option<&NSView>,
) -> bool {
    let _guard = Guard::enter(&RECLAIMING);
    let resp = window.first_responder();
    let winit_resp: &NSResponder = winit_view;
    let win_resp: &NSResponder = window;
    if resp.as_deref().is_some_and(|r| ptr::eq(r, winit_resp)) {
        return true;
    }
    let should_reclaim = match resp.as_deref() {
        None => true,
        Some(r) if ptr::eq(r, win_resp) => true,
        Some(r) => match scope {
            Some(root) => is_responder_inside_view(Some(r), root),
            None => true,
        },
    };
    if !should_reclaim {
        return false;
    }
    window.make_first_responder(Some(winit_resp))
}
