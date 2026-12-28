//! Synchronous child-window placement (`WindowHandle::place_in_parent`), visibility fencing
//! between synchronous and queued `Show`/`Hide` transitions, and pure coordinate/ordering helpers.

use super::*;

const DESIRED_SHOW: u8 = 1;
const DESIRED_PLACED_SHOW: u8 = 2;
const DESIRED_HIDE: u8 = 3;

/// Decision produced by [`VisibilityFence::decide`] when the host drains a queued
/// [`WindowRequest`] from [`WindowHandle`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)]
pub enum VisibilityAction {
    /// Superseded by a newer visibility transition (or already applied for this generation).
    #[default]
    Skip,
    /// Run the normal `Host::show` path.
    Show,
    /// Sync host state after a synchronous [`WindowHandle::place_in_parent`] show without taking
    /// keyboard focus (even for launcher panels) or re-applying a stale placement.
    PlacedShow,
    /// Run the normal `Host::hide` path.
    Hide,
    /// Run the normal `Host::open` path.
    Open,
    /// Run the normal `Host::close_programmatic` path (never suppressed).
    Close,
}

/// Latest-wins generation fence keeping stale queued `Show`/`Hide` wake events from overwriting a
/// newer synchronous visibility transition (`place_in_parent` or `hide_now`).
///
/// Remains inactive (`fenced == false`) until a synchronous visibility call runs on a live native
/// window, preserving existing event-by-event delivery for windows that never use synchronous
/// placement or `hide_now`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct VisibilityFence {
    generation: u64,
    applied_gen: u64,
    desired: u8,
    fenced: bool,
    placed_frame_dirty: bool,
}

impl VisibilityFence {
    #[doc(hidden)]
    pub fn record_queued_show(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.desired = DESIRED_SHOW;
    }

    #[doc(hidden)]
    pub fn record_queued_hide(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.desired = DESIRED_HIDE;
    }

    #[doc(hidden)]
    pub fn record_queued_open(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.desired = DESIRED_SHOW;
    }

    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)]
    pub fn record_sync_placed_show(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.desired = DESIRED_PLACED_SHOW;
        self.fenced = true;
        self.placed_frame_dirty = true;
    }

    #[doc(hidden)]
    pub fn record_sync_hide(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.desired = DESIRED_HIDE;
        self.fenced = true;
        self.placed_frame_dirty = false;
    }

    /// Records a visibility request applied directly by the host (for example via `AppHandle`
    /// drain) so an older queued `WindowHandle` event cannot overwrite it once fenced.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)]
    pub fn record_host_applied(&mut self, request: &WindowRequest) {
        match request {
            WindowRequest::Show | WindowRequest::Open(_) => {
                self.generation = self.generation.wrapping_add(1);
                self.applied_gen = self.generation;
                self.desired = DESIRED_SHOW;
            }
            WindowRequest::Hide => {
                self.generation = self.generation.wrapping_add(1);
                self.applied_gen = self.generation;
                self.desired = DESIRED_HIDE;
                self.placed_frame_dirty = false;
            }
            WindowRequest::Close => {}
        }
    }

    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)]
    pub fn take_placed_frame_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.placed_frame_dirty, false)
    }

    /// Resolves whether a queued [`WindowRequest`] should execute or be skipped.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
    #[doc(hidden)]
    pub fn decide(&mut self, request: &WindowRequest) -> VisibilityAction {
        if matches!(request, WindowRequest::Close) {
            return VisibilityAction::Close;
        }
        if !self.fenced {
            self.applied_gen = self.generation;
            return match request {
                WindowRequest::Show => VisibilityAction::Show,
                WindowRequest::Hide => VisibilityAction::Hide,
                WindowRequest::Open(_) => VisibilityAction::Open,
                WindowRequest::Close => VisibilityAction::Close,
            };
        }
        match request {
            WindowRequest::Hide => {
                if self.desired != DESIRED_HIDE || self.applied_gen == self.generation {
                    return VisibilityAction::Skip;
                }
                self.applied_gen = self.generation;
                VisibilityAction::Hide
            }
            WindowRequest::Show => {
                if self.desired == DESIRED_HIDE || self.applied_gen == self.generation {
                    return VisibilityAction::Skip;
                }
                self.applied_gen = self.generation;
                if self.desired == DESIRED_PLACED_SHOW {
                    VisibilityAction::PlacedShow
                } else {
                    VisibilityAction::Show
                }
            }
            WindowRequest::Open(_) => {
                if self.desired == DESIRED_HIDE {
                    return VisibilityAction::Skip;
                }
                self.applied_gen = self.generation;
                VisibilityAction::Open
            }
            WindowRequest::Close => VisibilityAction::Close,
        }
    }
}

/// Converts a child content rect `frame` (`[x, y, width, height]` in top-down logical points from
/// the parent's content top-left) into AppKit's bottom-up global screen coordinates
/// `[x, y, width, height]`, given `parent_content` in AppKit bottom-up global screen points.
///
/// Negative `x`/`y` offsets are allowed so a child may overhang the parent's edge. Returns `None`
/// when any coordinate is non-finite or when `width` or `height` is not strictly positive.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)]
pub fn child_content_rect_in_appkit(
    parent_content: [f64; 4],
    frame: [f32; 4],
) -> Option<[f64; 4]> {
    let [px, py, pw, ph] = parent_content;
    let [x, y, w, h] = frame;
    if !(px.is_finite()
        && py.is_finite()
        && pw.is_finite()
        && ph.is_finite()
        && x.is_finite()
        && y.is_finite()
        && w.is_finite()
        && h.is_finite()
        && w > 0.0
        && h > 0.0)
    {
        return None;
    }
    let wf = f64::from(w);
    let hf = f64::from(h);
    Some([px + f64::from(x), py + ph - f64::from(y) - hf, wf, hf])
}

/// Picks the AppKit window number to order a child window immediately above so it sits in front of
/// all of its parent's other visible child windows (including non-Rune ones).
///
/// `ordered_front_to_back` comes from `+[NSWindow windowNumbersWithOptions:]`. When a visible
/// sibling is not yet listed there, falls back to the last positive entry in `siblings`, and
/// finally to `parent` when positive.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)]
pub fn pick_top_sibling_window_number(
    ordered_front_to_back: &[isize],
    siblings: &[isize],
    parent: isize,
) -> Option<isize> {
    if let Some(&top) = ordered_front_to_back
        .iter()
        .find(|&&n| n > 0 && siblings.contains(&n))
    {
        return Some(top);
    }
    if let Some(&last) = siblings.iter().rfind(|&&n| n > 0) {
        return Some(last);
    }
    (parent > 0).then_some(parent)
}

/// Whether a transient child window needs `addChildWindow:ordered:` and sibling ordering rather
/// than staying in place. Returns `false` only when the child is already visible and attached to
/// the target parent, avoiding detach/re-attach flicker and interrupted drags during moves.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)]
pub const fn needs_child_attach(is_visible: bool, attached_to_parent: bool) -> bool {
    !(is_visible && attached_to_parent)
}

impl WindowHandle {
    pub(super) fn record_queued_visibility(&self, visible: bool) {
        let mut fence = crate::sync::lock_unpoisoned(&self.native.visibility_fence);
        if visible {
            fence.record_queued_show();
        } else {
            fence.record_queued_hide();
        }
    }

    pub(super) fn record_queued_open(&self) {
        crate::sync::lock_unpoisoned(&self.native.visibility_fence).record_queued_open();
    }

    pub(super) fn record_sync_hide(&self) {
        crate::sync::lock_unpoisoned(&self.native.visibility_fence).record_sync_hide();
    }

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    pub fn decide_visibility(&self, request: &WindowRequest) -> VisibilityAction {
        crate::sync::lock_unpoisoned(&self.native.visibility_fence).decide(request)
    }

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    pub fn take_placed_frame_dirty(&self) -> bool {
        crate::sync::lock_unpoisoned(&self.native.visibility_fence).take_placed_frame_dirty()
    }

    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    #[doc(hidden)]
    pub fn record_host_visibility_applied(&self, request: &WindowRequest) {
        crate::sync::lock_unpoisoned(&self.native.visibility_fence).record_host_applied(request);
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)]
    pub fn set_transient_parent_weak(&self, parent: Weak<NativeWindow>) {
        *crate::sync::lock_unpoisoned(&self.native.transient_parent) = parent;
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)]
    pub fn transient_parent_weak(&self) -> Weak<NativeWindow> {
        crate::sync::lock_unpoisoned(&self.native.transient_parent).clone()
    }

    /// Synchronously places, orders, and shows (or hides) a transient child window relative to its
    /// configured [`TransientParent::Window`](crate::TransientParent::Window) on the UI thread,
    /// without activating the app or taking keyboard focus.
    ///
    /// - `Some([x, y, width, height])`: moves and resizes this window's **content rect** in
    ///   logical points from the parent window's content top-left (identical to the outer frame
    ///   for borderless windows and panels; negative `x`/`y` are allowed), and restores its opacity
    ///   and pointer hit-testing (respecting [`Self::set_opacity`], [`Self::set_concealed`], and
    ///   [`Self::set_click_through`]). When the window is hidden or not yet attached to that
    ///   parent, attaches it via `addChildWindow:ordered:NSWindowAbove`, orders it above all of the
    ///   parent's other visible child windows (including non-Rune ones), and shows it in the same
    ///   turn. When it is already visible and attached to that parent, updates it in place without
    ///   detaching, re-attaching, or reordering (call [`Self::raise`] to move it back above
    ///   sibling child windows).
    /// - `None`: detaches the window from its parent and orders it out before returning, then
    ///   winds down the host on its next turn (like [`Self::hide_now`]).
    ///
    /// Earlier queued [`Self::hide`] or [`Self::show`] calls are fenced so a late queued hide
    /// cannot clobber a newer synchronous show (or vice versa).
    ///
    /// Supported on macOS. Returns `false` without changing the window when called off the UI
    /// thread, on other platforms, when this window has not been created yet or was closed or
    /// released, when no live [`TransientParent::Window`](crate::TransientParent::Window) is
    /// configured, or when `frame` has non-finite coordinates or non-positive dimensions.
    pub fn place_in_parent(&self, frame: Option<[f32; 4]>) -> bool {
        #[cfg(target_os = "macos")]
        {
            if !crate::platform::macos::is_main_thread() || self.is_closed() {
                return false;
            }
            let Ok(child) = self.window() else {
                return false;
            };
            let Some(parent_native) = self.transient_parent_weak().upgrade() else {
                return false;
            };
            if parent_native.closed.load(Ordering::Acquire)
                || Arc::ptr_eq(&self.native, &parent_native)
            {
                return false;
            }
            let Some(parent) = parent_native.live_window() else {
                return false;
            };
            match frame {
                Some(rect) => {
                    let concealed = self.native.concealed.load(Ordering::Acquire);
                    let opacity = super::appearance::load_opacity(&self.native);
                    let alpha = if concealed { 0.0 } else { f64::from(opacity) };
                    let click_through = self.native.click_through.load(Ordering::Acquire);
                    let hittest = super::appearance::accepts_pointer_hittest_for(
                        click_through,
                        concealed,
                        opacity,
                    );
                    if !crate::platform::macos::transient::place_and_show(
                        &child, &parent, rect, alpha, hittest,
                    ) {
                        return false;
                    }
                    if let Some(number) = super::native_window_number(&child) {
                        self.native.number.store(number, Ordering::Release);
                    }
                    crate::sync::lock_unpoisoned(&self.native.visibility_fence)
                        .record_sync_placed_show();
                    self.send(|slot| WakeEvent::Window(slot, WindowRequest::Show));
                    true
                }
                None => {
                    if !crate::platform::macos::transient::hide_now(&child) {
                        return false;
                    }
                    self.record_sync_hide();
                    self.send(|slot| WakeEvent::Window(slot, WindowRequest::Hide));
                    true
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = frame;
            false
        }
    }
}
