//! macOS (`AppKit`) native view hosting (`NSView`).
//!
//! Each [`NativeView`](super::NativeView) owns a pair of flipped `NSView`s on the main thread:
//! - an outer `RuneNativeViewClip` view positioned at the visible clipped rectangle, which clips
//!   its child (`clipsToBounds` + `layer.masksToBounds`), applies opacity and `hidden`,
//!   suppresses `hitTest:` / accessibility when `El::inert` is active, and gates
//!   `performKeyEquivalent:` to focused, visible, interactive slots, flanked by two zero-size,
//!   hit-test- and accessibility-transparent `RuneNativeViewTabStop` key-view sentinels;
//! - an inner `RuneNativeViewContainer` view exposed to the app via `HasWindowHandle`
//!   (`AppKitWindowHandle`), positioned at `(rect.x - clip.x, rect.y - clip.y, rect.w, rect.h)`
//!   so scroll/ancestor clipping never resizes the hosted child view, applying corner radius and
//!   continuous corner curve, and sizing every direct app subview to match its own `bounds`.
//!
//! Per-window [`NativeViews`] mounts active clip wrappers inside a transparent, flipped
//! `RuneNativeViewHost` above the `CAMetalLayer` (`zPosition = 2.0`, above `system_material`'s
//! `1.0`), synchronizes all geometry, clip, alpha, hidden, and z-order updates inside the same
//! `CATransaction` as the Metal drawable, and coordinates deferred AppKit first-responder
//! handoff and KVO click-in sync.

#![allow(unsafe_code)]

mod backend;
mod focus;
#[cfg(test)]
mod hover_tests;
#[cfg(test)]
mod key_equiv_tests;
mod shell;
mod views;
mod watch;

use std::cell::{Cell, RefCell};
use std::ptr;
use std::rc::{Rc, Weak};

use rune_objc::app_kit::{NSAutoresizingMaskOptions, NSView, NSWindowOrderingMode};
use rune_objc::foundation::NSThread;
use rune_objc::{AnyObject, NSRect, Retained, msg_send, objc_bool};

use crate::system_material::{PresentFlag, STATIC_SETTLE_FRAMES, material_sync_flag};

use super::focus::{FocusInbox, PlatformFocusEvent, ResponderCommand};
use super::{
    AppliedState, NativeViewDraw, NativeViewId, NativeViewInner, NativeViewPlacement,
    dedup_last_indices, shown_matches_draws,
};
pub(crate) use self::backend::Backend;
pub(crate) use self::shell::{NativeViews, register_native_views};
#[cfg(test)]
pub(crate) use self::shell::native_views_hook_registered;
use self::views::{AUTORESIZE_WIDTH_HEIGHT, HostIvars, HostView, Transaction};
use self::watch::{DispatchState, FirstResponderWatch};

/// Between `RuneMaterialHost` (`zPosition = 0.0`) and `CAMetalLayer` / CPU `CALayer` (`1.0`).
const UNDER_HOST_Z_POSITION: f64 = 0.5;
/// Above `system_material::macos`'s `CAMetalLayer` (`zPosition = 1.0`).
const HOST_Z_POSITION: f64 = 2.0;

struct Tracked {
    id: NativeViewId,
    weak: Weak<NativeViewInner>,
    applied: Option<AppliedState>,
}

// TODO(rune-objc): remove once `platform/macos.rs` returns `rune_objc::Retained<NSView>`.
#[inline]
fn from_objc2_ns_view(view: objc2::rc::Retained<objc2_app_kit::NSView>) -> Retained<NSView> {
    let raw = objc2::rc::Retained::into_raw(view).cast::<NSView>();
    // SAFETY: transfers the `+1` retain count of a non-null `NSView` from `objc2`.
    unsafe { Retained::from_retained(raw) }.expect("objc2 Retained pointer is non-null")
}

// TODO(rune-objc): remove once `watch.rs` and `shell.rs` drop their `objc2` bridges.
#[inline]
fn to_objc2_ns_view(view: Retained<NSView>) -> objc2::rc::Retained<objc2_app_kit::NSView> {
    let raw = view.into_raw().cast::<objc2_app_kit::NSView>();
    // SAFETY: transfers the `+1` retain count of a non-null `NSView` to `objc2`.
    unsafe { objc2::rc::Retained::from_raw(raw) }.expect("rune_objc Retained pointer is non-null")
}

// TODO(rune-objc): remove once `views.rs` and `backend.rs` replace the `HostView` `objc2` shell.
#[inline]
fn as_host_view(view: &NSView) -> &HostView {
    // SAFETY: `self.host` and `self.under_host` are created exclusively by `alloc_host_view`
    // (`HostView`), and both `NSView` and `HostView` are align-1 opaque wrappers.
    unsafe { &*ptr::from_ref(view).cast::<HostView>() }
}

// TODO(rune-objc): allocate directly via `rune_objc::ClassBuilder` once `views.rs` replaces
// its `objc2::define_class!` `HostView` shell.
fn alloc_host_view(ivars: HostIvars, bounds: NSRect) -> Option<Retained<NSView>> {
    let mtm = objc2::MainThreadMarker::new()?;
    let frame = objc2_core_foundation::CGRect {
        origin: objc2_core_foundation::CGPoint { x: bounds.origin.x, y: bounds.origin.y },
        size: objc2_core_foundation::CGSize { width: bounds.size.width, height: bounds.size.height },
    };
    // SAFETY: `mtm` proves AppKit main thread; `initWithFrame:` is `NSView`'s designated
    // initializer immediately following `set_ivars`.
    let host: objc2::rc::Retained<HostView> = unsafe {
        objc2::msg_send![super(mtm.alloc::<HostView>().set_ivars(ivars)), initWithFrame: frame]
    };
    let raw = objc2::rc::Retained::into_raw(host).cast::<NSView>();
    // SAFETY: transfers the `+1` retain count of the newly initialized `HostView` (`NSView` subclass).
    unsafe { Retained::from_retained(raw) }
}

#[inline]
fn add_subview_positioned(
    parent: &NSView,
    subview: &NSView,
    mode: NSWindowOrderingMode,
    relative_to: Option<&NSView>,
) {
    let other = relative_to.map_or(ptr::null(), ptr::from_ref);
    // SAFETY: `parent`, `subview`, and `relative_to` (if `Some`) are live `NSView`s on the main thread.
    unsafe {
        let (): () = msg_send![
            parent,
            addSubview: subview.as_ptr(),
            positioned: mode,
            relativeTo: other,
        ];
    }
}

/// Concrete per-window macOS coordinator stored behind [`NativeViews`]'s lazy hook shell.
pub(super) struct NativeViewsInner {
    active: bool,
    view: Option<Retained<NSView>>,
    host: Option<Retained<NSView>>,
    under_host: Option<Retained<NSView>>,
    metal: Option<Retained<AnyObject>>,
    flag: Rc<Cell<PresentFlag>>,
    static_frames: u8,
    tracked: Vec<Tracked>,
    shown: Vec<AppliedState>,
    inbox: Rc<FocusInbox>,
    dispatch: Rc<DispatchState>,
    watch: Rc<RefCell<Option<FirstResponderWatch>>>,
}

impl NativeViewsInner {
    pub(crate) fn new(flag: Rc<Cell<PresentFlag>>) -> Self {
        let inbox = Rc::new(FocusInbox::default());
        let dispatch = DispatchState::new(Rc::clone(&inbox));
        Self {
            active: false,
            view: None,
            host: None,
            under_host: None,
            metal: None,
            flag,
            static_frames: 0,
            tracked: Vec::new(),
            shown: Vec::new(),
            inbox,
            dispatch,
            watch: Rc::new(RefCell::new(None)),
        }
    }

    /// Installs the event-loop wake callback triggered when a hosted native view reports a focus
    /// transition (`Entered`, `Refused`, `ClickedIn`, or `TabbedOut`).
    pub(crate) fn set_wake(&self, wake: Rc<dyn Fn()>) {
        self.inbox.set_wake(Some(wake));
    }

    /// Schedules a deferred AppKit first-responder command onto the main dispatch queue so
    /// synchronous responder callbacks never re-enter an active frame or `CATransaction`.
    pub(crate) fn schedule_focus(&self, cmd: ResponderCommand) {
        self.dispatch.schedule(cmd);
    }

    /// Drains all inbound focus events emitted by hosted native views in this window.
    pub(crate) fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
        self.inbox.take_all()
    }

    /// Whether `window.firstResponder` currently sits inside any hosted native view in this
    /// window (used when a pointer press lands directly on winit's content view).
    pub(crate) fn has_hosted_first_responder(&self) -> bool {
        self.dispatch.has_hosted_first_responder()
    }

    /// Schedules restoring first responder to winit's content view after a click lands outside
    /// every hosted native view, unless a newer `Enter` command is already queued.
    pub(crate) fn schedule_reclaim_on_rune_press(&self) {
        self.dispatch.schedule_reclaim_if_idle(None);
    }

    fn ensure_responder_watch(&self) {
        let Some(parent) = self.view.as_deref() else {
            return;
        };
        let Some(window) = parent.window() else {
            *self.watch.borrow_mut() = None;
            return;
        };
        let mut slot = self.watch.borrow_mut();
        // TODO(rune-objc): pass `window.as_ptr()` / `&window` directly once `watch.rs` drops `objc2`.
        if slot.as_ref().is_some_and(|w| w.watches_ptr(window.as_ptr().cast_const().cast())) {
            return;
        }
        let raw = window.into_raw().cast::<objc2_app_kit::NSWindow>();
        // SAFETY: transfers the `+1` retain count of a live `NSWindow` to `objc2`.
        let objc_window = unsafe { objc2::rc::Retained::from_raw(raw) };
        let Some(objc_window) = objc_window else {
            return;
        };
        *slot = FirstResponderWatch::attach(&objc_window, &self.dispatch);
    }

    fn sync_dispatch_slots(&self) {
        let slots = self
            .tracked
            .iter()
            .map(|t| (t.id, t.weak.clone()))
            .collect();
        self.dispatch.set_slots(slots);
    }

    fn update_flag(&self, f: impl FnOnce(&mut PresentFlag) -> Option<bool>) -> Option<bool> {
        let mut flag = self.flag.get();
        let out = f(&mut flag);
        self.flag.set(flag);
        out
    }

    #[inline]
    fn host_for(&self, placement: NativeViewPlacement) -> Option<&HostView> {
        match placement {
            NativeViewPlacement::Above => self.host.as_deref().map(as_host_view),
            NativeViewPlacement::Under => self.under_host.as_deref().map(as_host_view),
        }
    }

    /// Whether hosted native views currently require a synchronous full frame (blocking
    /// `only_loops` and `Gate::QuietTimer`).
    pub(crate) fn requires_sync(&self) -> bool {
        if self.flag.get().written() {
            return true;
        }
        if !self.active {
            return !self.shown.is_empty();
        }
        (self.host.is_none() && self.under_host.is_none())
            || self.static_frames < STATIC_SETTLE_FRAMES
    }

    /// Whether `present` would be a pure pass-through with no native views to update and no active
    /// `CATransaction` presentation flag.
    pub(crate) fn presents_plainly(&self) -> bool {
        !self.active && self.shown.is_empty() && !self.flag.get().written()
    }

    fn needs_reparent_or_prune(&self, draws: &[NativeViewDraw]) -> bool {
        if self.tracked.iter().any(|t| t.weak.strong_count() == 0) {
            return true;
        }
        draws.iter().any(|d| {
            let Some(host) = self.host_for(d.placement) else {
                return true;
            };
            d.upgrade_inner()
                .is_some_and(|inner| inner.backend.is_backed() && !inner.backend.is_in_host(host))
        })
    }

    /// Reconciles `CAMetalLayer.presentsWithTransaction` after a frame build. Returns `true` when
    /// transactions flipped from off to on so the caller can reacquire a drawable bound to the
    /// upcoming `CATransaction`.
    pub(crate) fn update_draws(
        &mut self,
        draws: &[NativeViewDraw],
        scale: f32,
        window: &winit::window::Window,
        surface: &rune_gpu::Surface<'_>,
    ) -> bool {
        if !self.active {
            if draws.is_empty() {
                return false;
            }
            let Some(view) = crate::platform::macos::content_view(window) else {
                return false;
            };
            self.view = Some(from_objc2_ns_view(view));
            self.metal = crate::gpu::with_layer(surface, |layer| {
                // SAFETY: `layer` is a live `CAMetalLayer` borrowed for the closure duration.
                unsafe { Retained::retain_raw(ptr::from_ref(layer).cast_mut()) }
            })
            .flatten();
            self.active = true;
            self.static_frames = 0;
            if let Some(on) = self.update_flag(|f| f.native_views(true)) {
                crate::platform::macos::present_with_transaction(surface, on);
                return on;
            }
            return false;
        }
        if draws.is_empty() {
            self.active = false;
            self.static_frames = 0;
            if !self.shown.is_empty() && !self.flag.get().written() {
                if let Some(on) = self.update_flag(|f| f.native_views(true)) {
                    crate::platform::macos::present_with_transaction(surface, on);
                    return on;
                }
            } else if self.shown.is_empty()
                && let Some(on) = self.update_flag(|f| f.native_views(false))
            {
                crate::platform::macos::present_with_transaction(surface, on);
            }
            return false;
        }
        let changed = !shown_matches_draws(&self.shown, draws, scale)
            || self.needs_reparent_or_prune(draws);
        match material_sync_flag(changed, &mut self.static_frames) {
            Some(true) => {
                if let Some(on) = self.update_flag(|f| f.native_views(true)) {
                    crate::platform::macos::present_with_transaction(surface, on);
                    return on;
                }
                false
            }
            Some(false) => {
                if let Some(on) = self.update_flag(|f| f.native_views(false)) {
                    crate::platform::macos::present_with_transaction(surface, on);
                }
                false
            }
            None => false,
        }
    }

    /// Presents the frame with hosted native views matching `draws` inside one action-disabled
    /// `CATransaction`. Skips opening a transaction when every shown view already matches `draws`.
    pub(crate) fn present(&mut self, draws: &[NativeViewDraw], scale: f32, present: impl FnOnce()) {
        if !self.active && self.shown.is_empty() {
            return present();
        }
        let effective = if self.active { draws } else { &[] };
        if shown_matches_draws(&self.shown, effective, scale)
            && !self.needs_reparent_or_prune(effective)
        {
            return present();
        }
        let mut tx = Transaction::begin();
        self.sync_draws(effective, scale);
        present();
        tx.commit();
        if !self.active
            && let Some(on) = self.update_flag(|f| f.native_views(false))
            && let Some(metal) = self.metal.as_deref()
        {
            // SAFETY: live `CAMetalLayer` on the main thread.
            unsafe {
                let (): () = msg_send![metal, setPresentsWithTransaction: objc_bool(on)];
            }
        }
    }

    /// Synchronizes hosted native views for a CPU-rendered macOS window inside an action-disabled
    /// `CATransaction` surrounding `present`.
    pub(crate) fn present_cpu<R>(
        &mut self,
        window: &winit::window::Window,
        draws: &[NativeViewDraw],
        scale: f32,
        present: impl FnOnce() -> R,
    ) -> R {
        if draws.is_empty() && self.shown.is_empty() {
            self.active = false;
            return present();
        }
        if self.view.is_none() {
            self.view = crate::platform::macos::content_view(window).map(from_objc2_ns_view);
        }
        self.active = !draws.is_empty();
        if shown_matches_draws(&self.shown, draws, scale)
            && !self.needs_reparent_or_prune(draws)
        {
            return present();
        }
        let mut tx = Transaction::begin();
        self.sync_draws(draws, scale);
        let out = present();
        tx.commit();
        out
    }

    /// Detaches every tracked view still owned by this window's above or under host (without
    /// destroying live [`NativeView`](super::NativeView) slots) and removes both host views.
    pub(crate) fn detach_all(&mut self) {
        *self.watch.borrow_mut() = None;
        let above = self.host.take();
        let under = self.under_host.take();
        for entry in self.tracked.drain(..) {
            if let Some(inner) = entry.weak.upgrade() {
                if let Some(host) = above.as_deref() {
                    let _had = inner.backend.detach_if_in_host(as_host_view(host));
                }
                if let Some(host) = under.as_deref() {
                    let _had = inner.backend.detach_if_in_host(as_host_view(host));
                }
            }
        }
        if NSThread::is_main_thread() {
            if let Some(host) = above {
                host.remove_from_superview();
            }
            if let Some(host) = under {
                host.remove_from_superview();
            }
        }
        self.dispatch.clear();
        self.shown.clear();
        self.view = None;
        self.metal = None;
        self.active = false;
        self.static_frames = 0;
    }

    fn alloc_host(&self, parent: &NSView) -> Option<Retained<NSView>> {
        let host = alloc_host_view(
            HostIvars { watch: Rc::downgrade(&self.watch) },
            parent.bounds(),
        )?;
        // TODO(rune-objc): switch directly to `rune_objc::app_kit::NSAutoresizingMaskOptions`
        // once `views.rs` drops `AUTORESIZE_WIDTH_HEIGHT`.
        host.set_autoresizing_mask(NSAutoresizingMaskOptions(AUTORESIZE_WIDTH_HEIGHT.0));
        host.set_wants_layer(true);
        Some(host)
    }

    fn ensure_host(&mut self, placement: NativeViewPlacement) -> Option<Retained<NSView>> {
        if !NSThread::is_main_thread() {
            return None;
        }
        let parent = self.view.clone()?;
        match placement {
            NativeViewPlacement::Above => {
                if self.host.is_none() {
                    let host = self.alloc_host(&parent)?;
                    add_subview_positioned(&parent, &host, NSWindowOrderingMode::Above, None);
                    self.host = Some(host);
                }
            }
            NativeViewPlacement::Under => {
                if self.under_host.is_none() {
                    let under = self.alloc_host(&parent)?;
                    if let Some(above) = self.host.as_deref() {
                        add_subview_positioned(
                            &parent,
                            &under,
                            NSWindowOrderingMode::Below,
                            Some(above),
                        );
                    } else {
                        add_subview_positioned(&parent, &under, NSWindowOrderingMode::Above, None);
                    }
                    self.under_host = Some(under);
                }
            }
        }
        // Keep `under_host` ordered below `host` in `contentView.subviews` so reverse-order
        // `hitTest:` visits above-hosts first, then under-hosts, then winit's content view.
        if let (Some(under), Some(above)) = (self.under_host.as_ref(), self.host.as_ref()) {
            let pair = [Retained::clone(under), Retained::clone(above)];
            if !subview_order_matches(&parent, &pair) {
                add_subview_positioned(&parent, under, NSWindowOrderingMode::Below, Some(&**above));
            }
        }
        let (host, z_pos) = match placement {
            NativeViewPlacement::Above => (self.host.clone()?, HOST_Z_POSITION),
            NativeViewPlacement::Under => (self.under_host.clone()?, UNDER_HOST_Z_POSITION),
        };
        // SAFETY: main-thread `CALayer` `zPosition` write on our own host view's layer.
        unsafe {
            let layer: *mut AnyObject = msg_send![&*host, layer];
            if let Some(layer) = layer.as_ref() {
                let (): () = msg_send![layer, setZPosition: z_pos];
            }
        }
        let above_view = self.host.clone().map(to_objc2_ns_view);
        let under_view = self.under_host.clone().map(to_objc2_ns_view);
        self.dispatch.set_views(Some(to_objc2_ns_view(parent)), above_view, under_view);
        self.ensure_responder_watch();
        Some(host)
    }

    fn sync_draws(&mut self, draws: &[NativeViewDraw], scale: f32) {
        self.tracked.retain(|t| t.weak.strong_count() > 0);
        let mut needs_reclaim = false;
        if draws.is_empty() {
            for entry in &mut self.tracked {
                if entry.applied.take().is_some()
                    && let Some(inner) = entry.weak.upgrade()
                {
                    if let Some(host) = self.host.as_deref()
                        && inner.backend.hide_if_in_host(as_host_view(host))
                    {
                        needs_reclaim = true;
                    }
                    if let Some(host) = self.under_host.as_deref()
                        && inner.backend.hide_if_in_host(as_host_view(host))
                    {
                        needs_reclaim = true;
                    }
                }
            }
            self.sync_dispatch_slots();
            if needs_reclaim {
                self.dispatch.schedule_reclaim_if_idle(None);
            }
            self.shown.clear();
            return;
        }
        let winners = dedup_last_indices(draws);
        let mut next_shown = Vec::with_capacity(winners.len());
        let mut visible_above: Vec<Retained<NSView>> = Vec::new();
        let mut visible_under: Vec<Retained<NSView>> = Vec::new();
        let mut seen_ids: Vec<NativeViewId> = Vec::with_capacity(winners.len());

        for idx in winners {
            let draw = &draws[idx];
            let Some(inner) = draw.upgrade_inner() else {
                continue;
            };
            let Some(clip) = inner.backend.clip.as_ref() else {
                continue;
            };
            let Some(target_host) = self.ensure_host(draw.placement) else {
                continue;
            };
            let clip_view = clip.as_rune_view();
            let state = AppliedState::from_draw(draw, scale);
            let was_in_target = inner.backend.is_in_host(as_host_view(&target_host));
            if !was_in_target {
                target_host.add_subview(clip_view);
            }
            let prev = if let Some(entry) = self.tracked.iter_mut().find(|t| t.id == draw.view_id) {
                if was_in_target {
                    entry.applied.replace(state.clone())
                } else {
                    entry.applied = Some(state.clone());
                    None
                }
            } else {
                self.tracked.push(Tracked {
                    id: draw.view_id,
                    weak: draw.weak.clone(),
                    applied: Some(state.clone()),
                });
                None
            };
            let went_inert = !state.hit_enabled && inner.backend.holds_first_responder();
            let weak_inbox = Rc::downgrade(&self.inbox);
            *inner.inbox.borrow_mut() = Some(weak_inbox.clone());
            inner.backend.set_inbox(weak_inbox);
            inner.backend.apply_state(prev.as_ref(), &state);
            if !was_in_target {
                inner.backend.relink_key_views();
            }
            if went_inert {
                needs_reclaim = true;
            }
            // SAFETY: `clip_view` is a live non-null `NSView` kept alive by `inner`.
            let clip_ns = unsafe { Retained::retain_raw(clip_view.as_ptr()) }
                .expect("objc_retain returned NULL for a live ClipView");
            match draw.placement {
                NativeViewPlacement::Above => visible_above.push(clip_ns),
                NativeViewPlacement::Under => visible_under.push(clip_ns),
            }
            seen_ids.push(draw.view_id);
            next_shown.push(state);
        }

        // Hide previously shown slots absent from this frame (leaving them in their host so
        // `in_window()` remains true and web views survive conditional unmount or modal cover).
        for entry in &mut self.tracked {
            if !seen_ids.contains(&entry.id) && entry.applied.take().is_some()
                && let Some(inner) = entry.weak.upgrade()
            {
                if let Some(host) = self.host.as_deref()
                    && inner.backend.hide_if_in_host(as_host_view(host))
                {
                    needs_reclaim = true;
                }
                if let Some(host) = self.under_host.as_deref()
                    && inner.backend.hide_if_in_host(as_host_view(host))
                {
                    needs_reclaim = true;
                }
            }
        }

        // Match AppKit subview stacking to Rune's paint order inside each host independently.
        if let Some(host) = self.host.as_deref() {
            reorder_host_clips(host, &visible_above);
        }
        if let Some(under) = self.under_host.as_deref() {
            reorder_host_clips(under, &visible_under);
        }

        self.sync_dispatch_slots();
        if needs_reclaim {
            self.dispatch.schedule_reclaim_if_idle(None);
        }
        self.shown = next_shown;
    }

    #[cfg(test)]
    pub(super) fn flush_pending_focus(&self) {
        self.dispatch.flush();
    }

    // TODO(rune-objc): take `&NSView` directly once `shell.rs` drops its `objc2` bridge.
    #[cfg(test)]
    pub(super) fn sync_into_view(
        &mut self,
        parent: &objc2_app_kit::NSView,
        draws: &[NativeViewDraw],
        scale: f32,
    ) {
        if self.view.is_none() {
            // SAFETY: `parent` is a live `NSView` on the main thread; both wrappers are align-1 ZSTs.
            self.view = unsafe { Retained::retain_raw(ptr::from_ref(parent).cast_mut().cast()) };
        }
        self.active = !draws.is_empty();
        let mut tx = Transaction::begin();
        self.sync_draws(draws, scale);
        tx.commit();
    }

    // TODO(rune-objc): return `Option<Retained<NSView>>` once `shell.rs` drops its `objc2` bridge.
    #[cfg(test)]
    pub(super) fn host_view(&self) -> Option<objc2::rc::Retained<objc2_app_kit::NSView>> {
        self.host.clone().map(to_objc2_ns_view)
    }

    // TODO(rune-objc): return `Option<Retained<NSView>>` once `shell.rs` drops its `objc2` bridge.
    #[cfg(test)]
    pub(super) fn under_host_view(&self) -> Option<objc2::rc::Retained<objc2_app_kit::NSView>> {
        self.under_host.clone().map(to_objc2_ns_view)
    }

    #[cfg(test)]
    pub(super) fn tracked_len(&self) -> usize {
        self.tracked.len()
    }
}

fn reorder_host_clips(host: &NSView, visible: &[Retained<NSView>]) {
    if visible.len() > 1 && !subview_order_matches(host, visible) {
        let mut prev: Option<&NSView> = None;
        for clip in visible {
            add_subview_positioned(host, clip, NSWindowOrderingMode::Above, prev);
            prev = Some(&**clip);
        }
    }
}

fn subview_order_matches(host: &NSView, wanted: &[Retained<NSView>]) -> bool {
    let subviews = host.subviews();
    let mut cursor = 0usize;
    for i in 0..subviews.count() {
        if cursor == wanted.len() {
            return true;
        }
        if let Some(child) = subviews.object_at_index(i)
            && ptr::eq(child.as_ptr().cast_const(), wanted[cursor].as_ptr().cast_const().cast())
        {
            cursor += 1;
        }
    }
    cursor == wanted.len()
}

impl Drop for NativeViewsInner {
    fn drop(&mut self) {
        self.detach_all();
    }
}