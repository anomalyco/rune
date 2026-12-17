//! Windows (`HWND`) native view hosting (`El::native_view`, [`NativeView`](super::NativeView)).
//!
//! Each [`NativeView`](super::NativeView) owns a pair of thread-owned Win32 child `HWND`s:
//! - an outer `RuneNativeViewClip` (`WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS`) positioned at
//!   the visible clipped physical-pixel rectangle, which clips its child container, hides on
//!   unmount/modal cover, and applies `EnableWindow(false)` + `WS_EX_TRANSPARENT` +
//!   `HTTRANSPARENT` when `El::inert` is active;
//! - an inner `RuneNativeViewContainer` exposed to the app via `HasWindowHandle`
//!   (`Win32WindowHandle`), positioned at `(rect.x - clip.x, rect.y - clip.y, rect.w, rect.h)`
//!   in physical pixels so scroll/ancestor clipping never resizes the hosted child `HWND`,
//!   applying a clamped `SetWindowRgn` rounded region when `radius > 0`, and auto-resizing direct
//!   child `HWND`s to match its client area (synchronously for same-process children, and with
//!   `SWP_ASYNCWINDOWPOS` for cross-process `SetParent` children to post asynchronously when input
//!   queues are unattached—Win32 input-queue attachment can still synchronize the threads; detach
//!   or close foreign children before dropping the host).
//!
//! Because Rune's DirectComposition handover (`platform::win32::dcomp_handover`) defaults to
//! `CreateTargetForHwnd(hwnd, false)` (below child `HWND`s) and winit creates top-level windows
//! with `WS_CLIPCHILDREN`, hosted child `HWND`s composite cleanly above Rune's GPU and CPU frames.
//! Note: Win32 child windows do not apply `WS_EX_LAYERED` alpha because layered child `HWND`s
//! break hardware-accelerated child surfaces (such as WebView2/DXGI); elements dimmed to
//! `opacity <= 0.001` are omitted by Rune and hidden cleanly.

#[doc(hidden)] pub mod plan;

#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod backend;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod dcomp;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod focus;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod wndproc;


#[cfg(target_os = "windows")]
#[doc(hidden)] pub use self::backend::Backend;

#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod host {
    #![allow(unsafe_code)]

    use std::ptr;
    use std::rc::{Rc, Weak};

    use rune_win32::Win32::Foundation::HWND;
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        BeginDeferWindowPos, DeferWindowPos, EndDeferWindowPos, GW_CHILD, GW_HWNDNEXT, GetWindow,
        HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER,
        SWP_SHOWWINDOW, SetWindowPos,
    };

    use crate::platform::win32::dcomp_handover::Handover;
    use crate::platform::win32::is_live_hwnd;

    use super::super::focus::{FocusInbox, PlatformFocusEvent, ResponderCommand};
    use super::super::{
        NativeViewDraw, NativeViewId, NativeViewInner, NativeViewPlacement, dedup_last_indices, upgrade_inner,
    };
    use super::dcomp::UnderVisualHost;
    use super::focus::{FocusHook, ParentHook, WinDispatch};
    use super::plan::{
        PhysicalRect, SlotDiff, WinAppliedState, shown_matches_win_draws, z_order_matches,
        z_order_steps,
    };

    /// Upper bound when scanning a parent window's child list for Z-order verification.
    const MAX_PARENT_CHILDREN: usize = 512;

    struct Tracked {
        id: NativeViewId,
        weak: Weak<NativeViewInner>,
        applied: Option<WinAppliedState>,
    }

    struct ClipPlacement {
        hwnd: HWND,
        rect: PhysicalRect,
        clip_changed: bool,
        newly_shown: bool,
    }

    struct PosOp {
        hwnd: HWND,
        insert_after: HWND,
        rect: PhysicalRect,
        flags: u32,
    }

    /// Concrete per-window Windows coordinator stored behind [`NativeViews`]'s lazy hook shell.
    struct NativeViewsInner {
        parent: Option<HWND>,
        tracked: Vec<Tracked>,
        shown: Vec<WinAppliedState>,
        under: UnderVisualHost,
        inbox: Rc<FocusInbox>,
        dispatch: Rc<WinDispatch>,
        parent_hook: Option<ParentHook>,
        focus_hook: Option<FocusHook>,
    }

    impl Default for NativeViewsInner {
        fn default() -> Self {
            let inbox = Rc::new(FocusInbox::default());
            let dispatch = WinDispatch::new(Rc::clone(&inbox));
            Self {
                parent: None,
                tracked: Vec::new(),
                shown: Vec::new(),
                under: UnderVisualHost::default(),
                inbox,
                dispatch,
                parent_hook: None,
                focus_hook: None,
            }
        }
    }

    impl NativeViewsInner {
        /// Installs the event-loop wake callback triggered when a hosted native view reports a
        /// focus transition (`Entered`, `Refused`, `ClickedIn`, or `TabbedOut`).
        #[doc(hidden)] pub fn set_wake(&self, wake: Rc<dyn Fn()>) {
            self.inbox.set_wake(Some(wake));
        }

        /// Schedules a deferred Win32 `SetFocus` command via `PostMessageW` so synchronous focus
        /// notifications never re-enter an active frame build or present.
        #[doc(hidden)] pub fn schedule_focus(&self, cmd: ResponderCommand) {
            self.dispatch.schedule(cmd);
        }

        /// Drains all inbound focus events emitted by hosted native views in this window.
        #[doc(hidden)] pub fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
            self.inbox.take_all()
        }

        /// Whether Win32 keyboard focus currently sits inside any hosted native view in this
        /// window (used when a pointer press lands directly on Rune's parent `HWND`).
        #[doc(hidden)] pub fn has_hosted_first_responder(&self) -> bool {
            self.dispatch.has_hosted_focus()
        }

        /// Schedules restoring keyboard focus to Rune's parent `HWND` after a click lands outside
        /// every hosted native view, unless a newer `Enter` command is already queued.
        #[doc(hidden)] pub fn schedule_reclaim_on_rune_press(&self) {
            self.dispatch.schedule_reclaim_if_idle(None);
        }

        fn ensure_hooks(&mut self, parent: HWND) {
            if self.parent != Some(parent) {
                self.detach_all();
                self.parent = Some(parent);
                self.dispatch.set_parent(parent);
            }
            if self.parent_hook.as_ref().is_none_or(|h| h.hwnd() != parent) {
                self.parent_hook = None;
                self.parent_hook = ParentHook::attach(parent, &self.dispatch);
            }
            if self.focus_hook.is_none() {
                self.focus_hook = FocusHook::attach(&self.dispatch);
            }
        }

        fn sync_dispatch_slots(&self) {
            let slots = self.tracked.iter().map(|t| (t.id, t.weak.clone())).collect();
            self.dispatch.set_slots(slots);
        }

        /// Whether any DirectComposition `Under` visual is currently attached beneath the UI.
        #[inline]
        #[doc(hidden)] pub fn has_active_under_visuals(&self) -> bool {
            self.under.has_active()
        }

        /// Detaches and releases all DirectComposition `Under` visuals before `handover` is
        /// replaced or torn down.
        #[doc(hidden)] pub fn clear_under_visuals(&mut self, handover: Option<&Handover>) {
            self.under.clear(handover);
        }

        fn needs_reparent_or_prune(&self, parent: HWND, draws: &[NativeViewDraw]) -> bool {
            if self.tracked.iter().any(|t| t.weak.strong_count() == 0) {
                return true;
            }
            dedup_last_indices(draws).into_iter().any(|idx| {
                let d = &draws[idx];
                d.placement == NativeViewPlacement::Above
                    && upgrade_inner(d).is_some_and(|inner| {
                        inner.backend.is_backed() && !inner.backend.is_in_parent(parent)
                    })
            })
        }

        fn has_pending_clip_region(&self) -> bool {
            self.shown.iter().any(|s| {
                self.tracked
                    .iter()
                    .find(|t| t.id == s.view_id)
                    .and_then(|t| t.weak.upgrade())
                    .is_some_and(|inner| {
                        inner.backend.is_backed()
                            && !inner.backend.clip_region_matches(s.clip_region.as_ref())
                    })
            })
        }

        /// Synchronizes hosted Win32 child `HWND`s inside `parent` without a DirectComposition
        /// handover (CPU-boot frames, plain HWND swap chains, and tests).
        #[doc(hidden)] pub fn sync(&mut self, parent: HWND, draws: &[NativeViewDraw]) {
            let _ = self.sync_with_handover(parent, draws, None, false);
        }

        /// Synchronizes both DirectComposition `Under` visuals (when `handover` is present) and
        /// hosted Win32 child `HWND`s (`Above`) inside `parent` to match `draws` in physical
        /// pixels, batching clip placement, show, and Z-order updates via `DeferWindowPos`.
        ///
        /// When `defer_dcomp_commit` is `true`, leaves DirectComposition changes uncommitted and
        /// returns `true` if `handover.commit()` is owed after `queue.present()` (so replacement
        /// swap chains in `SurfaceMode::Rebinding` commit once post-present with zero flash).
        #[doc(hidden)] pub fn sync_with_handover(
            &mut self,
            parent: HWND,
            draws: &[NativeViewDraw],
            handover: Option<&Handover>,
            defer_dcomp_commit: bool,
        ) -> bool {
            if !is_live_hwnd(parent) {
                self.under.clear(handover);
                self.detach_all();
                return false;
            }
            if self.parent.is_some_and(|p| p != parent) {
                self.under.clear(handover);
                self.detach_all();
            }
            let dcomp_dirty = self.under.sync(draws, handover, defer_dcomp_commit);
            self.tracked.retain(|t| t.weak.strong_count() > 0);
            let winners = dedup_last_indices(draws);
            let has_above = winners
                .iter()
                .any(|&idx| draws[idx].placement == NativeViewPlacement::Above);
            if !has_above && self.shown.is_empty() {
                return dcomp_dirty;
            }
            if self.parent == Some(parent)
                && shown_matches_win_draws(&self.shown, draws)
                && !self.needs_reparent_or_prune(parent, draws)
                && !self.has_pending_clip_region()
            {
                return dcomp_dirty;
            }

            let mut needs_reclaim = false;
            if !has_above {
                for entry in &mut self.tracked {
                    if entry.applied.take().is_some()
                        && let Some(inner) = entry.weak.upgrade()
                        && inner.backend.hide_if_in_parent(parent)
                    {
                        needs_reclaim = true;
                    }
                }
                self.sync_dispatch_slots();
                if needs_reclaim {
                    self.dispatch.schedule_reclaim_if_idle(None);
                }
                self.shown.clear();
                return dcomp_dirty;
            }

            self.ensure_hooks(parent);
            let mut next_shown = Vec::with_capacity(winners.len());
            let mut placements = Vec::with_capacity(winners.len());
            let mut post_clip_regions = Vec::new();
            let mut visible_clips = Vec::with_capacity(winners.len());
            let mut seen_ids = Vec::with_capacity(winners.len());

            for idx in winners {
                let draw = &draws[idx];
                let Some(inner) = upgrade_inner(draw) else {
                    continue;
                };
                if !inner.backend.is_backed() {
                    continue;
                }
                let Some(state) = WinAppliedState::from_draw(draw) else {
                    continue;
                };
                let was_in_parent = inner.backend.is_in_parent(parent);
                if !was_in_parent && !inner.backend.attach_to_parent(parent) {
                    continue;
                }
                let prev =
                    if let Some(entry) = self.tracked.iter_mut().find(|t| t.id == draw.view_id) {
                        if was_in_parent {
                            entry.applied.replace(state.clone())
                        } else {
                            entry.applied = Some(state.clone());
                            None
                        }
                    } else {
                        self.tracked.push(Tracked {
                            id: draw.view_id,
                            weak: Rc::downgrade(&inner),
                            applied: Some(state.clone()),
                        });
                        None
                    };
                let diff = SlotDiff::compute(prev.as_ref(), &state);
                let went_inert = diff.went_inert && inner.backend.holds_focus();
                let weak_inbox = Rc::downgrade(&self.inbox);
                *inner.inbox.borrow_mut() = Some(weak_inbox.clone());
                inner.backend.set_inbox(weak_inbox);
                inner.backend.apply_inner_and_style(prev.as_ref(), &state);
                if diff.newly_shown {
                    // Apply cutout region before `SWP_SHOWWINDOW` so newly shown views never flash
                    // unoccluded above a non-modal overlay.
                    inner.backend.apply_clip_region(state.clip_region.as_ref(), false);
                } else if diff.clip_region_changed
                    || !inner.backend.clip_region_matches(state.clip_region.as_ref())
                {
                    post_clip_regions.push((Rc::clone(&inner), state.clip_region.clone()));
                }
                if went_inert {
                    needs_reclaim = true;
                }
                let clip_hwnd = inner.backend.clip_hwnd();
                placements.push(ClipPlacement {
                    hwnd: clip_hwnd,
                    rect: state.clip_rect,
                    clip_changed: diff.clip_changed,
                    newly_shown: diff.newly_shown,
                });
                visible_clips.push(clip_hwnd as usize);
                seen_ids.push(draw.view_id);
                next_shown.push(state);
            }

            // Hide previously shown slots absent from this frame (leaving them parented to
            // `parent` so `in_window()` remains true across conditional unmounts and modals).
            for entry in &mut self.tracked {
                if !seen_ids.contains(&entry.id)
                    && entry.applied.take().is_some()
                    && let Some(inner) = entry.weak.upgrade()
                    && inner.backend.hide_if_in_parent(parent)
                {
                    needs_reclaim = true;
                }
            }

            let reorder = visible_clips.len() > 1
                && !z_order_matches(&read_parent_child_order(parent), &visible_clips);

            let mut ops = Vec::with_capacity(placements.len());
            if reorder {
                for (hwnd_key, insert_after_key) in z_order_steps(&visible_clips) {
                    let Some(pl) = placements.iter().find(|p| p.hwnd as usize == hwnd_key) else {
                        continue;
                    };
                    let mut flags = SWP_NOACTIVATE | SWP_NOOWNERZORDER;
                    if pl.newly_shown {
                        flags |= SWP_SHOWWINDOW;
                    } else if !pl.clip_changed {
                        flags |= SWP_NOMOVE | SWP_NOSIZE;
                    }
                    let insert_after =
                        insert_after_key.map_or(HWND_TOP, |above| above as HWND);
                    ops.push(PosOp { hwnd: pl.hwnd, insert_after, rect: pl.rect, flags });
                }
            } else {
                for pl in &placements {
                    if !pl.clip_changed && !pl.newly_shown {
                        continue;
                    }
                    let mut flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
                    if pl.newly_shown {
                        flags |= SWP_SHOWWINDOW;
                    }
                    ops.push(PosOp {
                        hwnd: pl.hwnd,
                        insert_after: ptr::null_mut(),
                        rect: pl.rect,
                        flags,
                    });
                }
            }
            apply_window_positions(&ops);
            for (inner, region) in post_clip_regions {
                inner.backend.apply_clip_region(region.as_ref(), true);
            }

            self.sync_dispatch_slots();
            if needs_reclaim {
                self.dispatch.schedule_reclaim_if_idle(None);
            }
            self.shown = next_shown;
            dcomp_dirty
        }

        /// Detaches every tracked clip wrapper back to its hidden parking window (without
        /// destroying live [`NativeView`](super::super::NativeView) slots) and removes Win32 hooks.
        #[doc(hidden)] pub fn detach_all(&mut self) {
            self.under.clear(None);
            self.focus_hook = None;
            self.parent_hook = None;
            if let Some(parent) = self.parent.take() {
                for entry in self.tracked.drain(..) {
                    if let Some(inner) = entry.weak.upgrade() {
                        let _had = inner.backend.detach_if_in_parent(parent);
                    }
                }
            } else {
                self.tracked.clear();
            }
            self.dispatch.clear();
            self.shown.clear();
        }

        #[cfg(any(test, feature = "test-hooks"))]
        #[doc(hidden)] pub fn flush_pending_focus(&self) {
            self.dispatch.flush();
        }
    }

    impl Drop for NativeViewsInner {
        fn drop(&mut self) {
            self.detach_all();
        }
    }

    #[allow(clippy::type_complexity)]
    struct NativeViewWinHooks {
        create: fn(Option<Rc<dyn Fn()>>) -> Box<dyn std::any::Any>,
        set_wake: fn(&dyn std::any::Any, Rc<dyn Fn()>),
        schedule_focus: fn(&dyn std::any::Any, ResponderCommand),
        take_focus_events: fn(&dyn std::any::Any) -> Vec<PlatformFocusEvent>,
        has_hosted_first_responder: fn(&dyn std::any::Any) -> bool,
        schedule_reclaim_on_rune_press: fn(&dyn std::any::Any),
        has_active_under_visuals: fn(&dyn std::any::Any) -> bool,
        clear_under_visuals: fn(&mut dyn std::any::Any, Option<&Handover>),
        sync: fn(&mut dyn std::any::Any, HWND, &[NativeViewDraw]),
        sync_with_handover: fn(
            &mut dyn std::any::Any,
            HWND,
            &[NativeViewDraw],
            Option<&Handover>,
            bool,
        ) -> bool,
        detach_all: fn(&mut dyn std::any::Any),
        drop_inner: fn(Box<dyn std::any::Any>),
    }

    static WIN_NATIVE_VIEW_HOOK: crate::runtime::hooks::HookSlot<NativeViewWinHooks> =
        crate::runtime::hooks::HookSlot::new();

    fn create_impl(wake: Option<Rc<dyn Fn()>>) -> Box<dyn std::any::Any> {
        let inner = NativeViewsInner::default();
        if let Some(wake) = wake {
            inner.set_wake(wake);
        }
        Box::new(inner)
    }

    fn downcast_ref(inner: &dyn std::any::Any) -> &NativeViewsInner {
        inner
            .downcast_ref::<NativeViewsInner>()
            .expect("Windows NativeViews hook state type mismatch")
    }

    fn downcast_mut(inner: &mut dyn std::any::Any) -> &mut NativeViewsInner {
        inner
            .downcast_mut::<NativeViewsInner>()
            .expect("Windows NativeViews hook state type mismatch")
    }

    fn set_wake_impl(inner: &dyn std::any::Any, wake: Rc<dyn Fn()>) {
        downcast_ref(inner).set_wake(wake);
    }

    fn schedule_focus_impl(inner: &dyn std::any::Any, cmd: ResponderCommand) {
        downcast_ref(inner).schedule_focus(cmd);
    }

    fn take_focus_events_impl(inner: &dyn std::any::Any) -> Vec<PlatformFocusEvent> {
        downcast_ref(inner).take_focus_events()
    }

    fn has_hosted_first_responder_impl(inner: &dyn std::any::Any) -> bool {
        downcast_ref(inner).has_hosted_first_responder()
    }

    fn schedule_reclaim_on_rune_press_impl(inner: &dyn std::any::Any) {
        downcast_ref(inner).schedule_reclaim_on_rune_press();
    }

    fn has_active_under_visuals_impl(inner: &dyn std::any::Any) -> bool {
        downcast_ref(inner).has_active_under_visuals()
    }

    fn clear_under_visuals_impl(inner: &mut dyn std::any::Any, handover: Option<&Handover>) {
        downcast_mut(inner).clear_under_visuals(handover);
    }

    fn sync_impl(inner: &mut dyn std::any::Any, parent: HWND, draws: &[NativeViewDraw]) {
        downcast_mut(inner).sync(parent, draws);
    }

    fn sync_with_handover_impl(
        inner: &mut dyn std::any::Any,
        parent: HWND,
        draws: &[NativeViewDraw],
        handover: Option<&Handover>,
        defer_dcomp_commit: bool,
    ) -> bool {
        downcast_mut(inner).sync_with_handover(parent, draws, handover, defer_dcomp_commit)
    }

    fn detach_all_impl(inner: &mut dyn std::any::Any) {
        downcast_mut(inner).detach_all();
    }

    fn drop_inner_impl(boxed: Box<dyn std::any::Any>) {
        if let Ok(mut inner) = boxed.downcast::<NativeViewsInner>() {
            inner.detach_all();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn register_native_views() {
        if WIN_NATIVE_VIEW_HOOK.get().is_some() {
            return;
        }
        register_native_views_cold();
    }

    #[cold]
    #[inline(never)]
    fn register_native_views_cold() {
        WIN_NATIVE_VIEW_HOOK.register(NativeViewWinHooks {
            create: create_impl,
            set_wake: set_wake_impl,
            schedule_focus: schedule_focus_impl,
            take_focus_events: take_focus_events_impl,
            has_hosted_first_responder: has_hosted_first_responder_impl,
            schedule_reclaim_on_rune_press: schedule_reclaim_on_rune_press_impl,
            has_active_under_visuals: has_active_under_visuals_impl,
            clear_under_visuals: clear_under_visuals_impl,
            sync: sync_impl,
            sync_with_handover: sync_with_handover_impl,
            detach_all: detach_all_impl,
            drop_inner: drop_inner_impl,
        });
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn native_views_hook_registered() -> bool {
        WIN_NATIVE_VIEW_HOOK.get().is_some()
    }

    /// Per-window Windows coordinator for hosted [`El::native_view`](crate::El::native_view)
    /// child `HWND`s, lazily initialized through [`WIN_NATIVE_VIEW_HOOK`].
    #[derive(Default)]
    #[doc(hidden)] pub struct NativeViews {
        wake: std::cell::RefCell<Option<Rc<dyn Fn()>>>,
        inner: std::cell::RefCell<Option<Box<dyn std::any::Any>>>,
    }

    impl NativeViews {
        #[doc(hidden)] pub fn set_wake(&self, wake: Rc<dyn Fn()>) {
            *self.wake.borrow_mut() = Some(Rc::clone(&wake));
            if let Some(inner) = self.inner.borrow().as_deref()
                && let Some(h) = WIN_NATIVE_VIEW_HOOK.get()
            {
                (h.set_wake)(inner, wake);
            }
        }

        #[doc(hidden)] pub fn schedule_focus(&self, cmd: ResponderCommand) {
            let Some(h) = WIN_NATIVE_VIEW_HOOK.get() else {
                return;
            };
            let mut slot = self.inner.borrow_mut();
            let inner = slot.get_or_insert_with(|| (h.create)(self.wake.borrow().clone()));
            (h.schedule_focus)(inner.as_ref(), cmd);
        }

        #[doc(hidden)] pub fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
            let slot = self.inner.borrow();
            let (Some(inner), Some(h)) = (slot.as_deref(), WIN_NATIVE_VIEW_HOOK.get()) else {
                return Vec::new();
            };
            (h.take_focus_events)(inner)
        }

        #[doc(hidden)] pub fn has_hosted_first_responder(&self) -> bool {
            let slot = self.inner.borrow();
            let (Some(inner), Some(h)) = (slot.as_deref(), WIN_NATIVE_VIEW_HOOK.get()) else {
                return false;
            };
            (h.has_hosted_first_responder)(inner)
        }

        #[doc(hidden)] pub fn schedule_reclaim_on_rune_press(&self) {
            let slot = self.inner.borrow();
            let (Some(inner), Some(h)) = (slot.as_deref(), WIN_NATIVE_VIEW_HOOK.get()) else {
                return;
            };
            (h.schedule_reclaim_on_rune_press)(inner);
        }

        #[inline]
        #[doc(hidden)] pub fn has_active_under_visuals(&self) -> bool {
            let slot = self.inner.borrow();
            let (Some(inner), Some(h)) = (slot.as_deref(), WIN_NATIVE_VIEW_HOOK.get()) else {
                return false;
            };
            (h.has_active_under_visuals)(inner)
        }

        #[doc(hidden)] pub fn clear_under_visuals(&mut self, handover: Option<&Handover>) {
            if let Some(inner) = self.inner.get_mut().as_deref_mut()
                && let Some(h) = WIN_NATIVE_VIEW_HOOK.get()
            {
                (h.clear_under_visuals)(inner, handover);
            }
        }

        #[doc(hidden)] pub fn sync(&mut self, parent: HWND, draws: &[NativeViewDraw]) {
            let slot = self.inner.get_mut();
            if slot.is_none() && draws.is_empty() {
                return;
            }
            let Some(h) = WIN_NATIVE_VIEW_HOOK.get() else {
                debug_assert!(
                    draws.is_empty(),
                    "NativeViews::sync dispatched without native view hook registered"
                );
                return;
            };
            let inner = slot.get_or_insert_with(|| (h.create)(self.wake.borrow().clone()));
            (h.sync)(inner.as_mut(), parent, draws);
        }

        #[doc(hidden)] pub fn sync_with_handover(
            &mut self,
            parent: HWND,
            draws: &[NativeViewDraw],
            handover: Option<&Handover>,
            defer_dcomp_commit: bool,
        ) -> bool {
            let slot = self.inner.get_mut();
            if slot.is_none() && draws.is_empty() {
                return false;
            }
            let Some(h) = WIN_NATIVE_VIEW_HOOK.get() else {
                debug_assert!(
                    draws.is_empty(),
                    "NativeViews::sync_with_handover dispatched without native view hook registered"
                );
                return false;
            };
            let inner = slot.get_or_insert_with(|| (h.create)(self.wake.borrow().clone()));
            (h.sync_with_handover)(inner.as_mut(), parent, draws, handover, defer_dcomp_commit)
        }

        #[doc(hidden)] pub fn detach_all(&mut self) {
            if let Some(inner) = self.inner.get_mut().as_deref_mut()
                && let Some(h) = WIN_NATIVE_VIEW_HOOK.get()
            {
                (h.detach_all)(inner);
            }
        }

        #[cfg(any(test, feature = "test-hooks"))]
        #[doc(hidden)] pub fn flush_pending_focus(&self) {
            if let Some(inner) = self.inner.borrow().as_deref() {
                downcast_ref(inner).flush_pending_focus();
            }
        }
    }

    impl Drop for NativeViews {
        fn drop(&mut self) {
            if let Some(inner) = self.inner.get_mut().take()
                && let Some(h) = WIN_NATIVE_VIEW_HOOK.get()
            {
                (h.drop_inner)(inner);
            }
        }
    }

    fn read_parent_child_order(parent: HWND) -> Vec<usize> {
        let mut out = Vec::new();
        if !is_live_hwnd(parent) {
            return out;
        }
        // SAFETY: `parent` is a live window on the UI thread; walks top-to-bottom child list.
        unsafe {
            let mut child = GetWindow(parent, GW_CHILD);
            while !child.is_null() && out.len() < MAX_PARENT_CHILDREN {
                out.push(child as usize);
                child = GetWindow(child, GW_HWNDNEXT);
            }
        }
        out
    }

    fn apply_window_positions(ops: &[PosOp]) {
        if ops.is_empty() {
            return;
        }
        if ops.len() == 1 {
            let op = &ops[0];
            // SAFETY: `op.hwnd` is a live child window on the UI thread.
            unsafe {
                SetWindowPos(
                    op.hwnd,
                    op.insert_after,
                    op.rect.x,
                    op.rect.y,
                    op.rect.w,
                    op.rect.h,
                    op.flags,
                );
            }
            return;
        }
        // SAFETY: batches all sibling clip updates into one atomic Win32 window-manager pass;
        // falls back to individual `SetWindowPos` calls if `BeginDeferWindowPos` /
        // `DeferWindowPos` / `EndDeferWindowPos` fails (`DeferWindowPos` frees `hdwp` on null).
        unsafe {
            let mut hdwp = BeginDeferWindowPos(ops.len() as i32);
            if !hdwp.is_null() {
                let mut ok = true;
                for op in ops {
                    hdwp = DeferWindowPos(
                        hdwp,
                        op.hwnd,
                        op.insert_after,
                        op.rect.x,
                        op.rect.y,
                        op.rect.w,
                        op.rect.h,
                        op.flags,
                    );
                    if hdwp.is_null() {
                        ok = false;
                        break;
                    }
                }
                if ok && EndDeferWindowPos(hdwp) != 0 {
                    return;
                }
            }
            for op in ops {
                SetWindowPos(
                    op.hwnd,
                    op.insert_after,
                    op.rect.x,
                    op.rect.y,
                    op.rect.w,
                    op.rect.h,
                    op.flags,
                );
            }
        }
    }
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub use self::host::{NativeViews, register_native_views};
#[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
#[doc(hidden)] pub use self::host::native_views_hook_registered;
