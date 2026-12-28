//! Non-generic boundary between [`super::OverlayCore`] and the typed `Runtime<T>`,
//! `Compositor<T>`, `setup` hook and `Shared<T>` updates queue, plus the concrete non-generic
//! [`OverlayHost`] and the `#[cfg(test)]` [`Overlay<T>`] test harness.

use std::collections::VecDeque;
use std::sync::Arc;

use super::frame::OverlayRenderArgs;
use super::requests::{AfterCommitted, AfterHidden, AfterPresented};
use super::{Availability, CommittedOutcome, Shared};
use crate::compose::Compositor;
use crate::el::Tx;
use crate::runtime::{AppDriver, Runtime, RuntimeCore, Waker};
use crate::window::DriverBridge;

#[path = "app/host.rs"]
#[doc(hidden)] pub mod host;

#[doc(hidden)] pub use host::{
    AppOverlayDefaults, OverlayBuilder, OverlayDefaults, OverlayHost, make_pending_overlay,
};

/// Everything the non-generic overlay host needs of its typed state `T`.
#[doc(hidden)] pub trait OverlayApp {
    fn rt(&self) -> &RuntimeCore;
    fn rt_mut(&mut self) -> &mut RuntimeCore;
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));
    fn has_poll(&self) -> bool;
    fn run_setup(&mut self, waker: Waker);
    /// Runs the configured `on_availability` callback, returning whether one was installed.
    fn notify_availability(&mut self, availability: Availability) -> bool;
    /// Runs the configured `OverlaySpec::outside` callback, returning whether one was installed.
    #[cfg_attr(
        not(any(
            test, feature = "test-hooks",
            all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            )
        )),
        allow(dead_code)
    )]
    fn notify_outside_press(&mut self, button: crate::PointerButton) -> bool;
    fn notify_outside_press_detail(&mut self, press: crate::OutsidePress) -> bool {
        self.notify_outside_press(press.button)
    }
    fn has_on_placement(&self) -> bool { false }
    fn notify_placement(&mut self, _placement: crate::ResolvedPlacement) -> bool { false }
    fn has_on_displays(&self) -> bool;
    fn notify_displays(&mut self, event: &crate::DisplayEvent, displays: &[crate::Display]) -> bool;
    fn has_on_active_space(&self) -> bool;
    fn notify_active_space(&mut self) -> bool;
    /// Runs the configured `OverlaySpec::on_frame_drawn` hook after a drawn frame.
    fn run_on_frame_drawn(&mut self) {}
    /// Drains queued typed updates into `rt`, returning `(queued, updated)`.
    fn drain_updates(&mut self) -> (bool, bool);
    /// Closes the typed `updates` queue and drops all pending updates unrun outside the mutex.
    fn close_updates(&mut self);
    /// Moves newly queued `OverlayHandle::after_hidden` callbacks into this host's pending list.
    fn take_after_hidden(&mut self) -> bool;
    /// Runs all pending `after_hidden` callbacks once in FIFO order; returns whether any ran.
    fn run_after_hidden(&mut self) -> bool;
    /// Drops all pending `after_hidden` callbacks unrun (both moved and still in `Shared<T>`).
    fn drop_after_hidden(&mut self);
    /// Closes the `after_hidden` queue and drops all pending callbacks unrun.
    fn close_after_hidden(&mut self);
    /// Moves newly queued `OverlayHandle::after_presented` callbacks into `rt`.
    fn take_after_presented(&mut self) -> bool;
    /// Closes the `after_presented` queue and moves any queued callbacks into `rt`.
    fn close_after_presented(&mut self) -> bool;
    /// Moves newly queued `OverlayHandle::after_committed` callbacks into this host's slot,
    /// returning their monotonic IDs.
    fn take_after_committed(&mut self) -> Vec<u64>;
    /// Closes the `after_committed` queue and moves any remaining queued callbacks into this
    /// host's slot, returning their monotonic IDs.
    fn close_after_committed(&mut self) -> Vec<u64>;
    /// Runs the stored `after_committed` callback with `id` on the UI thread via `rt.update`.
    fn deliver_after_committed(&mut self, id: u64, outcome: crate::CommittedOutcome) -> bool;
    /// Runs every still-unanswered `after_committed` callback once with
    /// [`CommittedOutcome::NotCommitted`], bounded against re-entrant re-queueing.
    fn cancel_all_after_committed(&mut self) -> bool;
    fn has_compositor(&self) -> bool;
    fn compositor_features(&self) -> rune_gpu::Features;
    fn compositor_animating(&self) -> bool;
    fn render_compositor(&mut self, args: OverlayRenderArgs<'_>) -> bool;
    fn release_compositor_gpu(&mut self);
    fn trim_compositor_caches(&mut self, _trim: crate::compose::CacheTrim) -> bool {
        false
    }
    #[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")), allow(dead_code))]
    fn scene_names(&self) -> Vec<&'static str>;
    #[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")), allow(dead_code))]
    fn apply_scene(&mut self, name: &str) -> Result<(), String>;
    #[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")), allow(dead_code))]
    fn has_updates(&self) -> bool;
    #[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")), allow(dead_code))]
    fn has_pending_callbacks(&self) -> bool;
    #[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")), allow(dead_code))]
    fn compositor_summary(&mut self, device: &rune_gpu::Device) -> Option<String>;
}

impl DriverBridge for dyn OverlayApp + '_ {
    fn bridge(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.with_driver(f);
    }
}

/// The overlay host's calls into its app that a window host never makes
/// (`window::DriverBridge` has the shared ones).
impl dyn OverlayApp + '_ {
    #[doc(hidden)] pub fn frame_split(&mut self, catch_up: f64, dt: f64) -> bool {
        self.driver(|rt, app| rt.frame_split(app, catch_up, dt))
    }

    #[doc(hidden)] pub fn poll_hidden_for_wake(&mut self) -> bool {
        self.driver(|rt, app| rt.poll_hidden_or_arm_follow_up(app).1)
    }

    #[doc(hidden)] pub fn drain_hidden_input(&mut self) {
        self.driver(|rt, app| {
            let wake_clock = rt.polled_at();
            rt.drain_hidden_input(app, wake_clock);
        });
    }

    #[doc(hidden)] pub fn measure_content(&mut self) -> (f32, f32) {
        self.driver(|rt, app| rt.measure_content(app))
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn pointer_release_lost(&mut self, x: f32, y: f32) {
        self.driver(|rt, app| rt.pointer_release_lost(app, x, y));
    }

    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    #[doc(hidden)] pub fn key_up(&mut self, key: crate::KeyEvent) -> bool {
        self.driver(|rt, app| rt.key_up(app, key))
    }
}

/// Owns parked `after_hidden` callbacks for one overlay host and closes the handle's queue on drop.
#[doc(hidden)] pub struct AfterHiddenSlot<T: 'static> {
    #[doc(hidden)] pub shared: Arc<Shared<T>>,
    #[doc(hidden)] pub pending: Vec<AfterHidden<T>>,
}

impl<T: 'static> AfterHiddenSlot<T> {
    #[doc(hidden)] pub fn new(shared: Arc<Shared<T>>) -> Self {
        Self {
            shared,
            pending: Vec::new(),
        }
    }

    #[doc(hidden)] pub fn take_from_shared(&mut self) -> bool {
        let newly = crate::sync::lock_unpoisoned(&self.shared.after_hidden).take();
        let any = !newly.is_empty();
        self.pending.extend(newly);
        any
    }

    #[doc(hidden)] pub fn run(&mut self, rt: &mut Runtime<T>) -> bool {
        let callbacks = std::mem::take(&mut self.pending);
        if callbacks.is_empty() {
            return false;
        }
        for f in callbacks {
            rt.update(f);
        }
        true
    }

    #[doc(hidden)] pub fn drop_all(&mut self) {
        let queued = crate::sync::lock_unpoisoned(&self.shared.after_hidden).take();
        let parked = std::mem::take(&mut self.pending);
        drop((queued, parked));
    }

    #[doc(hidden)] pub fn close(&mut self) {
        let queued = crate::sync::lock_unpoisoned(&self.shared.after_hidden).close();
        let parked = std::mem::take(&mut self.pending);
        drop((queued, parked));
    }
}

impl<T: 'static> Drop for AfterHiddenSlot<T> {
    fn drop(&mut self) {
        self.close();
    }
}

/// Moves `OverlayHandle::after_presented` callbacks from `Shared<T>` into `RuntimeCore` and
/// closes the shared queue on drop.
#[doc(hidden)] pub struct AfterPresentedSlot<T: 'static> {
    #[doc(hidden)] pub shared: Arc<Shared<T>>,
}

impl<T: 'static> AfterPresentedSlot<T> {
    #[doc(hidden)] pub fn new(shared: Arc<Shared<T>>) -> Self {
        Self { shared }
    }

    fn enqueue_all(rt: &mut RuntimeCore, callbacks: Vec<AfterPresented<T>>) -> bool {
        let any = !callbacks.is_empty();
        for f in callbacks {
            rt.enqueue_after_presented_fn(Box::new(move |states, outcome, tx| {
                if let Some(s) = states.cast::<T>() {
                    f(s, outcome, tx);
                }
            }));
        }
        any
    }

    #[doc(hidden)] pub fn take_into(&mut self, rt: &mut RuntimeCore) -> bool {
        let newly = crate::sync::lock_unpoisoned(&self.shared.after_presented).take();
        Self::enqueue_all(rt, newly)
    }

    #[doc(hidden)] pub fn close_into(&mut self, rt: &mut RuntimeCore) -> bool {
        let queued = crate::sync::lock_unpoisoned(&self.shared.after_presented).close();
        Self::enqueue_all(rt, queued)
    }
}

impl<T: 'static> Drop for AfterPresentedSlot<T> {
    fn drop(&mut self) {
        drop(crate::sync::lock_unpoisoned(&self.shared.after_presented).close());
    }
}

/// Owns pending and in-flight `OverlayHandle::after_committed` callbacks for one overlay host
/// with monotonic IDs, closing the shared handle queue on drop.
#[doc(hidden)] pub struct AfterCommittedSlot<T: 'static> {
    #[doc(hidden)] pub shared: Arc<Shared<T>>,
    #[doc(hidden)] pub next_id: u64,
    #[doc(hidden)] pub callbacks: VecDeque<(u64, AfterCommitted<T>)>,
}

impl<T: 'static> AfterCommittedSlot<T> {
    #[doc(hidden)] pub fn new(shared: Arc<Shared<T>>) -> Self {
        Self {
            shared,
            next_id: 0,
            callbacks: VecDeque::new(),
        }
    }

    fn enqueue_all(&mut self, newly: Vec<AfterCommitted<T>>) -> Vec<u64> {
        let mut ids = Vec::with_capacity(newly.len());
        for f in newly {
            self.next_id = self.next_id.wrapping_add(1).max(1);
            let id = self.next_id;
            ids.push(id);
            self.callbacks.push_back((id, f));
        }
        ids
    }

    #[doc(hidden)] pub fn take_from_shared(&mut self) -> Vec<u64> {
        let newly = crate::sync::lock_unpoisoned(&self.shared.after_committed).take();
        self.enqueue_all(newly)
    }

    #[doc(hidden)] pub fn close_from_shared(&mut self) -> Vec<u64> {
        let queued = crate::sync::lock_unpoisoned(&self.shared.after_committed).close();
        self.enqueue_all(queued)
    }

    #[doc(hidden)] pub fn deliver(
        &mut self,
        rt: &mut Runtime<T>,
        id: u64,
        outcome: CommittedOutcome,
    ) -> bool {
        let Some(pos) = self.callbacks.iter().position(|(cb_id, _)| *cb_id == id) else {
            return false;
        };
        let Some((_, f)) = self.callbacks.remove(pos) else {
            return false;
        };
        rt.update(move |s, tx| f(s, outcome, tx));
        true
    }

    #[doc(hidden)] pub fn cancel_all(&mut self, rt: &mut Runtime<T>) -> bool {
        let mut any = false;
        for _ in 0..=super::committed::MAX_PENDING {
            let pending = std::mem::take(&mut self.callbacks);
            if pending.is_empty() {
                break;
            }
            for (_, f) in pending {
                rt.update(move |s, tx| f(s, CommittedOutcome::NotCommitted, tx));
                any = true;
            }
        }
        self.callbacks.clear();
        any
    }
}

impl<T: 'static> Drop for AfterCommittedSlot<T> {
    fn drop(&mut self) {
        let queued = crate::sync::lock_unpoisoned(&self.shared.after_committed).close();
        let parked = std::mem::take(&mut self.callbacks);
        drop((queued, parked));
    }
}

#[doc(hidden)] pub fn run_setup_hook<T: 'static>(rt: &mut Runtime<T>, setup: fn(&mut T, Waker), waker: Waker) {
    #[cfg(feature = "hot")]
    {
        rt.hooks.setup = Some((setup, waker.clone()));
    }
    crate::text::lend(&mut rt.text, || {
        #[cfg(feature = "hot")]
        if crate::app::tooling_hooks::hot_enabled() {
            crate::app::tooling_hooks::patched_or_original!("setup", setup, &mut rt.state, waker);
            return;
        }
        setup(&mut rt.state, waker);
    });
}

#[doc(hidden)] pub fn notify_callback<T: 'static, A: Copy + 'static>(
    rt: &mut Runtime<T>,
    cb: Option<fn(&mut T, A, &mut Tx)>,
    arg: A,
) -> bool {
    let Some(f) = cb else { return false };
    rt.update(|state, tx| {
        #[cfg(feature = "hot")]
        crate::app::tooling_hooks::patched_or_original!("callback", f, state, arg, tx);
        #[cfg(not(feature = "hot"))]
        f(state, arg, tx);
    });
    true
}

#[doc(hidden)] pub fn notify_displays<T: 'static>(
    rt: &mut Runtime<T>,
    cb: Option<fn(&mut T, &crate::DisplayEvent, &[crate::Display], &mut Tx)>,
    event: &crate::DisplayEvent,
    displays: &[crate::Display],
) -> bool {
    let Some(f) = cb else { return false };
    rt.update(|state, tx| f(state, event, displays, tx));
    true
}

#[doc(hidden)] pub fn notify_active_space<T: 'static>(
    rt: &mut Runtime<T>,
    cb: Option<fn(&mut T, &mut Tx)>,
) -> bool {
    let Some(f) = cb else { return false };
    rt.update(|state, tx| {
        #[cfg(feature = "hot")]
        crate::app::tooling_hooks::patched_or_original!("on_active_space", f, state, tx);
        #[cfg(not(feature = "hot"))]
        f(state, tx);
    });
    true
}

#[doc(hidden)] pub fn drain_shared_updates<T: 'static>(rt: &mut Runtime<T>, shared: &Shared<T>) -> (bool, bool) {
    let updates = crate::sync::lock_unpoisoned(&shared.updates).take();
    let queued = !updates.is_empty();
    let mut updated = false;
    for f in updates {
        updated |= rt.update_if(f);
    }
    (queued, updated)
}

#[doc(hidden)] pub fn close_shared_updates<T: 'static>(shared: &Shared<T>) {
    drop(crate::sync::lock_unpoisoned(&shared.updates).close());
}

#[macro_export]
#[doc(hidden)]
macro_rules! impl_overlay_app {
    ($ty:ty $(, $deref:tt)?) => {
        impl<T: 'static> OverlayApp for $ty {
            fn rt(&self) -> &RuntimeCore {
                self.rt.core()
            }

            fn rt_mut(&mut self) -> &mut RuntimeCore {
                self.rt.core_mut()
            }

            fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
                let (core, mut driver) = self.rt.split_mut();
                f(core, &mut driver);
            }

            fn has_poll(&self) -> bool {
                self.rt.poll.is_some()
            }

            fn run_setup(&mut self, waker: Waker) {
                if let Some(setup) = self.setup.take() {
                    run_setup_hook(&mut $($deref)? self.rt, setup, waker);
                }
            }

            fn notify_availability(&mut self, availability: Availability) -> bool {
                notify_callback(&mut $($deref)? self.rt, self.on_availability, availability)
            }

            fn notify_outside_press(&mut self, button: $crate::input::canvas_input::PointerButton) -> bool {
                notify_callback(&mut $($deref)? self.rt, self.on_outside_press, button)
            }

            fn notify_outside_press_detail(&mut self, press: $crate::overlay::options::OutsidePress) -> bool {
                let a = notify_callback(&mut $($deref)? self.rt, self.on_outside_press, press.button);
                let b = notify_callback(&mut $($deref)? self.rt, self.on_outside_press_detail, press);
                a || b
            }

            fn has_on_placement(&self) -> bool {
                self.on_placement.is_some()
            }

            fn notify_placement(&mut self, placement: $crate::overlay::options::ResolvedPlacement) -> bool {
                notify_callback(&mut $($deref)? self.rt, self.on_placement, placement)
            }

            fn has_on_displays(&self) -> bool {
                self.on_displays.is_some()
            }

            fn notify_displays(
                &mut self,
                event: &$crate::window::displays::DisplayEvent,
                displays: &[$crate::window::spec::Display],
            ) -> bool {
                $crate::overlay::app::notify_displays(&mut $($deref)? self.rt, self.on_displays, event, displays)
            }

            fn has_on_active_space(&self) -> bool {
                self.on_active_space.is_some()
            }

            fn notify_active_space(&mut self) -> bool {
                $crate::overlay::app::notify_active_space(&mut $($deref)? self.rt, self.on_active_space)
            }

            fn run_on_frame_drawn(&mut self) {
                if let Some(hook) = self.on_frame_drawn.as_mut() {
                    hook(&$($deref)? self.rt);
                }
            }

            fn drain_updates(&mut self) -> (bool, bool) {
                drain_shared_updates(&mut $($deref)? self.rt, &self.shared)
            }

            fn close_updates(&mut self) {
                close_shared_updates(&self.shared);
            }

            fn take_after_hidden(&mut self) -> bool {
                self.after_hidden_slot.take_from_shared()
            }

            fn run_after_hidden(&mut self) -> bool {
                self.after_hidden_slot.run(&mut $($deref)? self.rt)
            }

            fn drop_after_hidden(&mut self) {
                self.after_hidden_slot.drop_all();
            }

            fn close_after_hidden(&mut self) {
                self.after_hidden_slot.close();
            }

            fn take_after_presented(&mut self) -> bool {
                self.after_presented_slot.take_into(self.rt.core_mut())
            }

            fn close_after_presented(&mut self) -> bool {
                self.after_presented_slot.close_into(self.rt.core_mut())
            }

            fn take_after_committed(&mut self) -> Vec<u64> {
                self.after_committed_slot.take_from_shared()
            }

            fn close_after_committed(&mut self) -> Vec<u64> {
                self.after_committed_slot.close_from_shared()
            }

            fn deliver_after_committed(&mut self, id: u64, outcome: $crate::overlay::CommittedOutcome) -> bool {
                self.after_committed_slot.deliver(&mut $($deref)? self.rt, id, outcome)
            }

            fn cancel_all_after_committed(&mut self) -> bool {
                self.after_committed_slot.cancel_all(&mut $($deref)? self.rt)
            }

            fn has_compositor(&self) -> bool {
                self.compositor.is_some()
            }

            fn compositor_features(&self) -> rune_gpu::Features {
                self.compositor
                    .as_ref()
                    .map_or(rune_gpu::Features::empty(), |c| c.features())
            }

            fn compositor_animating(&self) -> bool {
                self.compositor.as_ref().is_some_and(|c| c.animating())
                    || self.rt.frame.compositor_redraw_requested()
            }

            fn render_compositor(&mut self, args: OverlayRenderArgs<'_>) -> bool {
                $crate::frame::compositor::render(
                    self.compositor.as_deref_mut(),
                    &mut $($deref)? self.rt,
                    args,
                )
            }

            fn release_compositor_gpu(&mut self) {
                if let Some(c) = self.compositor.as_mut() {
                    c.release_gpu();
                }
            }

            fn trim_compositor_caches(&mut self, trim: crate::compose::CacheTrim) -> bool {
                self.compositor.as_mut().is_some_and(|c| c.trim_caches(trim))
            }

            #[allow(dead_code)]
            fn scene_names(&self) -> Vec<&'static str> {
                self.scenes.iter().map(|(name, _)| *name).collect()
            }

            #[allow(dead_code)]
            fn apply_scene(&mut self, name: &str) -> Result<(), String> {
                let f = self
                    .scenes
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, f)| *f)
                    .ok_or_else(|| {
                        struct SceneList<'a, S>(&'a [(&'static str, fn(&mut S))]);
                        impl<S> std::fmt::Display for SceneList<'_, S> {
                            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                                for (i, (scene, _)) in self.0.iter().enumerate() {
                                    if i > 0 {
                                        f.write_str(", ")?;
                                    }
                                    f.write_str(scene)?;
                                }
                                Ok(())
                            }
                        }
                        format!("no scene {name:?}; scenes: {}", SceneList(self.scenes))
                    })?;
                f(&mut self.rt.state);
                let core = self.rt.core_mut();
                core.commit.dirty = true;
                core.commit.note_state_mutated();
                Ok(())
            }

            #[allow(dead_code)]
            fn has_updates(&self) -> bool {
                !rune_core::sync::lock_unpoisoned(&self.shared.updates).is_empty()
            }

            #[allow(dead_code)]
            fn has_pending_callbacks(&self) -> bool {
                !rune_core::sync::lock_unpoisoned(&self.shared.after_hidden).is_empty()
                    || !rune_core::sync::lock_unpoisoned(&self.shared.after_presented).is_empty()
                    || !rune_core::sync::lock_unpoisoned(&self.shared.after_committed).is_empty()
            }

            #[allow(dead_code)]
            fn compositor_summary(&mut self, device: &rune_gpu::Device) -> Option<String> {
                self.compositor.as_mut().and_then(|c| c.summary(device))
            }

        }
    };
}
#[doc(hidden)]
#[allow(unused_imports)]
pub use crate::impl_overlay_app;

/// The only per-state-type structure owned by a live overlay host.
#[doc(hidden)] pub struct TypedOverlayApp<T: 'static> {
    #[doc(hidden)] pub rt: Runtime<T>,
    #[doc(hidden)] pub compositor: Option<Box<dyn Compositor<T>>>,
    #[doc(hidden)] pub setup: Option<fn(&mut T, Waker)>,
    #[doc(hidden)] pub on_availability: Option<fn(&mut T, Availability, &mut Tx)>,
    #[doc(hidden)] pub on_outside_press: Option<fn(&mut T, crate::PointerButton, &mut Tx)>,
    #[doc(hidden)] pub on_outside_press_detail: Option<fn(&mut T, crate::OutsidePress, &mut Tx)>,
    #[doc(hidden)] pub on_placement: Option<fn(&mut T, crate::ResolvedPlacement, &mut Tx)>,
    #[doc(hidden)] pub on_displays: Option<fn(&mut T, &crate::DisplayEvent, &[crate::Display], &mut Tx)>,
    #[doc(hidden)] pub on_active_space: Option<fn(&mut T, &mut Tx)>,
    #[doc(hidden)] pub on_frame_drawn: Option<crate::frame::encoded::OnFrameDrawn<T>>,
    #[doc(hidden)] pub shared: Arc<Shared<T>>,
    #[doc(hidden)] pub after_hidden_slot: AfterHiddenSlot<T>,
    #[doc(hidden)] pub after_presented_slot: AfterPresentedSlot<T>,
    #[doc(hidden)] pub after_committed_slot: AfterCommittedSlot<T>,
    #[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub scenes: &'static [(&'static str, fn(&mut T))],
}

impl_overlay_app!(TypedOverlayApp<T>);
