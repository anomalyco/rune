//! [`RetainedRegion`]: opt-in keyed retained island inside Rune's `&S` app model.
//!
//! A `RetainedRegion` owns an explicit generation-fenced mount handle (`Send + Sync`, unique owner)
//! and mounts an **owned repeatable builder** (`'static` closure/fn taking fresh read-only `&S` and
//! `&mut Cx<S>`, or type-erased [`StateRef`] and `&mut Cx<()>` — never a render-stack borrow) onto
//! a keyed container element via [`RetainedRegion::view`], [`RetainedRegion::view_from`],
//! [`RetainedRegion::view_erased`], [`El::retained`], or [`El::retained_erased`].
//!
//! When an isolated invalidation marks only fixed-footprint `RetainedRegion`(s) dirty (and no root
//! state, environment, layout-read, focus/IME, exit, or structural change is pending), the runtime
//! drains the batch once in deterministic first-seen ingress order, invokes each dirty region's
//! builder once, splices its updated subtree into the committed tree without calling root `view()`
//! or rebuilding unchanged siblings, and automatically falls back to a full `view()` commit
//! whenever layout bounds, focus/IME, parent presence, or environment change.
//!
//! Logical unmount immediately advances the mount generation to an even sentinel, clears the
//! window sink, purges queued invalidations for the old generation, and fires attached
//! [`RetainedRegion::on_unmount`] cleanups — while `Scene` keeps visual exit nodes alive with
//! their original stable `NodeId`s for smooth exit transitions and `Rewind` recording.

use std::fmt;
use std::rc::Rc;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Weak};

use crate::El;
use crate::machine::Effects;
use crate::memo::IntoMemoKey;
use crate::runtime::{Cx, CxCore, ScopeNode, capture_provided};

mod hub;
mod registry;

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use hub::MAX_CLEANUPS_PER_MOUNT;
pub use hub::RegionHub;
#[doc(hidden)] pub use registry::{EnvStamp, RetainedNodeFlags, RetainedRegistry, StagedRegion};
use crate::states::{StateRef, StatesRef, downcast_ref};

#[doc(hidden)] pub static NEXT_REGION_ID: AtomicU64 = AtomicU64::new(1);

/// Opaque, strictly monotonic `(id, generation)` identity of a mounted [`RetainedRegion`].
///
/// Neither `id` nor `generation` is ever recycled across unmounts or drops.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RetainedKey {
    id: u64,
    generation: u64,
}

impl RetainedKey {
    /// Monotonic identifier of the [`RetainedRegion`] handle.
    #[inline]
    pub const fn id(self) -> u64 {
        self.id
    }

    /// Monotonic odd mount generation for this live mount.
    #[inline]
    pub const fn generation(self) -> u64 {
        self.generation
    }
}

/// Explicit lifecycle state machine of a [`RetainedRegion`] mount.
///
/// Unmounted phases always carry an even generation (`0, 2, 4, ...`); mounted phases always carry
/// an odd generation (`1, 3, 5, ...`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MountPhase {
    Unmounted { last_gen: u64 },
    Mounted { generation: u64 },
}

impl Default for MountPhase {
    fn default() -> Self {
        Self::Unmounted { last_gen: 0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MountEvent {
    /// Region stayed mounted in the same window at the same tree path.
    MountSamePath,
    /// Region mounted from unmounted state, moved to a different path, or moved windows.
    MountNewPath,
    /// Region left the live tree (or its owning handle / window dropped).
    Unmount,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MountEffect {
    /// Disconnect active sink, purge queued ingress entries, and fire unmount cleanups.
    Disconnect { dead_gen: u64 },
    /// Bind window sink under the newly issued odd `generation`.
    AttachSink { generation: u64 },
}

/// Pure transition function for [`MountPhase`]. Repeat [`MountEvent::Unmount`] is a no-op.
#[doc(hidden)] pub fn step_mount(state: &mut MountPhase, event: MountEvent) -> Effects<MountEffect> {
    match (*state, event) {
        (MountPhase::Mounted { .. }, MountEvent::MountSamePath) => Effects::None,
        (MountPhase::Unmounted { last_gen }, MountEvent::MountSamePath | MountEvent::MountNewPath) => {
            let next = last_gen.saturating_add(1);
            *state = MountPhase::Mounted { generation: next };
            Effects::One(MountEffect::AttachSink { generation: next })
        }
        (MountPhase::Mounted { generation }, MountEvent::MountNewPath) => {
            let dead_gen = generation.saturating_add(1);
            let next = generation.saturating_add(2);
            *state = MountPhase::Mounted { generation: next };
            Effects::Two(
                MountEffect::Disconnect { dead_gen },
                MountEffect::AttachSink { generation: next },
            )
        }
        (MountPhase::Mounted { generation }, MountEvent::Unmount) => {
            let dead_gen = generation.saturating_add(1);
            *state = MountPhase::Unmounted { last_gen: dead_gen };
            Effects::One(MountEffect::Disconnect { dead_gen })
        }
        (MountPhase::Unmounted { .. }, MountEvent::Unmount) => Effects::None,
    }
}

/// Why an isolated [`RetainedRegion`] commit fell back to a full `view()` rebuild.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetainedFallbackReason {
    /// The region container, an ancestor on its spine, or a spine sibling changed layout bounds.
    LayoutBoundsChanged,
    /// Keyboard focus or a pending focus/IME request sits inside a dirty region.
    FocusOrIme,
    /// Display scale, dark mode, theme blend, chrome, viewport, text epoch, or a11y changed.
    EnvironmentChanged,
    /// A removed node is still exiting inside or along a dirty region's spine, or in a matched flight.
    ExitingNodesActive,
    /// The dirty region's host container or an ancestor is missing from the committed tree.
    ParentMissing,
    /// The old or newly built subtree uses a feature handled only by full rebuild (text input,
    /// IME cursor, secure/redacted text, modal, anchored overlay, virtual list, scroll, growth,
    /// aspect fit, matched flight, sticky, static sibling children, or `bind_path`).
    UnsupportedSubtree,
    /// The region builder changed window-level `Cx` settings (zoom, defaults, titlebar, motion).
    WindowSettingsChanged,
    /// The same [`RetainedRegion`] handle was mounted more than once in the same view pass.
    DuplicateRegion,
    /// A dirty [`RetainedRegion`] contains or overlaps another [`RetainedRegion`].
    NestedRetained,
    /// A region builder panicked under panic recovery.
    BuilderPanicked,
    /// The host window uses content sizing (`ContentSizing` fitting width or height).
    ContentSizingWindow,
    /// A window-wide precondition blocked isolated splicing (hot reload, playground, settle, etc.).
    GlobalBlocked,
}

/// Per-window counters describing [`RetainedRegion`] activity and live subscriptions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RetainedStats {
    /// Commits applied by splicing dirty [`RetainedRegion`] subtrees without calling root `view()`.
    pub splices: u64,
    /// Retained-only commits that fell back to a full `view()` rebuild.
    pub fallbacks: u64,
    /// Total dirty region builder invocations executed during isolated splices.
    pub regions_rebuilt: u64,
    /// Queued invalidations discarded due to logical unmount or generation mismatch.
    pub stale_dropped: u64,
    /// Number of [`RetainedRegion`] handles currently mounted in this window.
    pub mounted: usize,
    /// Total live subscriptions (window sinks + attached `on_unmount` cleanups) across mounted regions.
    pub live_subscriptions: usize,
    /// Reason recorded for the most recent isolated-splice fallback, if any.
    pub last_fallback: Option<RetainedFallbackReason>,
}

/// Handle to an unmount cleanup attached via [`RetainedRegion::on_unmount`].
///
/// The cleanup remains armed until the region logically unmounts, its [`RetainedRegion`] drops,
/// or [`cancel`](Self::cancel) is called. Holding a `RegionSubscription` never keeps the region
/// alive.
#[derive(Clone)]
pub struct RegionSubscription {
    #[doc(hidden)] pub hub: Weak<RegionHub>,
    pub generation: u64,
    #[doc(hidden)] pub cleanup_id: u64,
}

impl RegionSubscription {
    /// Cancels and drops the cleanup without invoking it. Returns `true` if it was still armed.
    pub fn cancel(&self) -> bool {
        self.hub
            .upgrade()
            .is_some_and(|hub| hub.cancel_cleanup(self.generation, self.cleanup_id))
    }

    /// Whether the cleanup is still armed on its original mount generation.
    pub fn is_active(&self) -> bool {
        self.hub
            .upgrade()
            .is_some_and(|hub| hub.has_cleanup(self.generation, self.cleanup_id))
    }
}

impl fmt::Debug for RegionSubscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegionSubscription")
            .field("generation", &self.generation)
            .field("active", &self.is_active())
            .finish()
    }
}

/// Non-owning, thread-safe (`Clone + Send + Sync`) generation-fenced invalidation handle for a
/// [`RetainedRegion`].
///
/// Never keeps its owning [`RetainedRegion`] alive. Obtain one via [`RetainedRegion::token`]
/// (tracks whichever mount generation is live when [`invalidate`](Self::invalidate) is called,
/// stamping that generation onto the ingress entry) or [`RetainedRegion::mount_token`] (pinned
/// permanently to one specific mount generation so remounts never revive old callbacks).
#[derive(Clone)]
pub struct RegionToken {
    id: u64,
    pinned_gen: Option<u64>,
    hub: Weak<RegionHub>,
}

impl RegionToken {
    /// Unique monotonic id of the target [`RetainedRegion`].
    #[inline]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// Pinned mount generation if obtained from [`RetainedRegion::mount_token`].
    #[inline]
    pub const fn pinned_generation(&self) -> Option<u64> {
        self.pinned_gen
    }

    /// Current live [`RetainedKey`] if this token's target is mounted and matches any pinned
    /// generation.
    pub fn key(&self) -> Option<RetainedKey> {
        let hub = self.hub.upgrade()?;
        let generation = hub.current_generation();
        if generation & 1 == 0 {
            return None;
        }
        if self.pinned_gen.is_some_and(|p| p != generation) {
            return None;
        }
        Some(RetainedKey { id: self.id, generation })
    }

    /// Whether the target region is currently mounted and this token's generation fence still holds.
    #[inline]
    pub fn is_live(&self) -> bool {
        self.key().is_some()
    }

    /// Enqueues an isolated rebuild of the target region in deterministic ingress order and wakes
    /// its host window.
    ///
    /// Safe to call from any thread. Returns `false` (no-op) if the region is unmounted, dropped,
    /// or its pinned mount generation has ended.
    pub fn invalidate(&self) -> bool {
        self.hub
            .upgrade()
            .is_some_and(|hub| hub.invalidate(self.pinned_gen))
    }

    /// Runs `f` only if this token is still live under its generation fence.
    ///
    /// Returns `Some(result)` when executed, or `None` after logical unmount or remount under a
    /// newer generation.
    #[inline]
    pub fn run_if_live<R>(&self, f: impl FnOnce() -> R) -> Option<R> {
        self.is_live().then(f)
    }
}

impl fmt::Debug for RegionToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegionToken")
            .field("id", &self.id)
            .field("pinned_gen", &self.pinned_gen)
            .field("live", &self.is_live())
            .finish()
    }
}

#[doc(hidden)] pub type RetainedBuilderFn = Rc<dyn Fn(StatesRef<'_>, CxCore) -> (El, CxCore)>;

/// Descriptor stored inside `ElCold::retained` on a mounted region's host container element.
#[doc(hidden)] pub struct RetainedSpec {
    pub id: u64,
    #[doc(hidden)] pub hub: Weak<RegionHub>,
    pub provided: Option<Rc<ScopeNode>>,
    #[doc(hidden)] pub builder: RetainedBuilderFn,
}

/// Unique owner handle of an opt-in keyed retained reactive boundary (`Send + Sync`).
///
/// Store one `RetainedRegion` on app state (for example `status_region: RetainedRegion`) and mount
/// it inside `view()` via [`view`](Self::view), [`view_from`](Self::view_from),
/// [`view_erased`](Self::view_erased), [`El::retained`], or [`El::retained_erased`]. Dropping the
/// `RetainedRegion` immediately disconnects its sink and executes any attached
/// [`on_unmount`](Self::on_unmount) cleanups without waiting for the next commit.
pub struct RetainedRegion {
    hub: Arc<RegionHub>,
}

impl Default for RetainedRegion {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for RetainedRegion {
    fn drop(&mut self) {
        self.hub.disconnect(None);
    }
}

impl fmt::Debug for RetainedRegion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RetainedRegion")
            .field("id", &self.hub.id)
            .field("generation", &self.hub.current_generation())
            .field("mounted", &self.hub.is_mounted())
            .finish()
    }
}

impl RetainedRegion {
    /// Creates a new unmounted [`RetainedRegion`] handle with a unique monotonic id.
    pub fn new() -> Self {
        crate::el::used::mark_retained_region();
        Self { hub: Arc::new(RegionHub::new()) }
    }

    /// Unique, never-reused monotonic identifier of this handle.
    #[inline]
    pub fn id(&self) -> u64 {
        self.hub.id
    }

    /// Current generation (`0` or even while unmounted; odd while mounted).
    #[inline]
    pub fn generation(&self) -> u64 {
        self.hub.current_generation()
    }

    /// Whether this region is currently logically mounted in a window's committed live tree.
    #[inline]
    pub fn is_mounted(&self) -> bool {
        self.hub.is_mounted()
    }

    /// The current live [`RetainedKey`], or `None` while unmounted.
    #[inline]
    pub fn key(&self) -> Option<RetainedKey> {
        let generation = self.hub.current_generation();
        (generation & 1 == 1).then_some(RetainedKey { id: self.hub.id, generation })
    }

    /// Number of active subscriptions bound to this handle (1 window sink while mounted plus any
    /// armed [`on_unmount`](Self::on_unmount) cleanups; `0` while unmounted).
    #[inline]
    pub fn live_subscriptions(&self) -> usize {
        self.hub.live_subscriptions()
    }

    /// Enqueues an isolated rebuild of this region in deterministic ingress order and wakes its
    /// host window. Returns `false` if not currently mounted.
    #[inline]
    pub fn invalidate(&self) -> bool {
        self.hub.invalidate(None)
    }

    /// Returns a weak, `Send + Sync` [`RegionToken`] that tracks the active mount and stamps its
    /// current generation onto each queued invalidation.
    pub fn token(&self) -> RegionToken {
        RegionToken {
            id: self.hub.id,
            pinned_gen: None,
            hub: Arc::downgrade(&self.hub),
        }
    }

    /// Returns a weak, `Send + Sync` [`RegionToken`] permanently pinned to the **current** mount
    /// generation, or `None` if unmounted. Once this mount logically unmounts, the returned token
    /// stays permanently dead even if this [`RetainedRegion`] later remounts.
    pub fn mount_token(&self) -> Option<RegionToken> {
        let key = self.key()?;
        Some(RegionToken {
            id: key.id,
            pinned_gen: Some(key.generation),
            hub: Arc::downgrade(&self.hub),
        })
    }

    /// Attaches a teardown callback that runs immediately when the current mount logically
    /// unmounts (even while visual exit animations continue) or when this [`RetainedRegion`]
    /// drops.
    ///
    /// Returns `None` (dropping `cleanup` without calling it) if not currently mounted or if
    /// this mount already holds the bounded cleanup cap (`256`).
    pub fn on_unmount(&self, cleanup: impl FnOnce() + Send + 'static) -> Option<RegionSubscription> {
        self.hub.add_cleanup(Box::new(cleanup))
    }

    /// Builds a keyed host container element whose child is produced by the owned repeatable
    /// builder `build`.
    ///
    /// Chain fixed-footprint sizing (such as `.size(w, h)` or `.w_full().h(32.0)`) on the returned
    /// [`El`] so isolated updates keep stable outer layout bounds and skip root `view()`.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn view<S: 'static>(
        &self,
        key: impl Into<String>,
        build: impl Fn(&S, &mut Cx<S>) -> El + 'static,
    ) -> El {
        let key: String = key.into();
        crate::el().key(key).retained(self, build)
    }

    /// Like [`view`](Self::view), projecting a narrower read-only `&I` input from fresh `&S` on
    /// every invocation without storing any render-stack borrow.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn view_from<S: 'static, I: ?Sized + 'static>(
        &self,
        key: impl Into<String>,
        project: impl for<'a> Fn(&'a S) -> &'a I + 'static,
        build: impl Fn(&I, &mut Cx<S>) -> El + 'static,
    ) -> El {
        let builder: RetainedBuilderFn = Rc::new(move |states, core| {
            let state = downcast_ref::<S>(states);
            let input = project(state);
            let mut cx = Cx::<S>::from_core(core);
            let el = build(input, &mut cx);
            (el, cx.core)
        });
        let key: String = key.into();
        crate::el().key(key).attach_retained(self, builder)
    }

    /// Type-erased counterpart to [`view`](Self::view), delivering the active window's state via
    /// [`StateRef`] and an erased [`Cx<()>`](crate::Cx) so non-generic component builders can
    /// mount a [`RetainedRegion`] without naming `S`.
    ///
    /// Accepts any [`IntoMemoKey`] (including `&str`, `String`, `Cow<'_, str>`, and `Rc<str>`) so
    /// short keys stay inline with zero heap allocation, and shares the exact same `RetainedSpec`
    /// storage, `Provided` scope capture, `USED_RETAINED_REGION` latch, and `CommitKind::Retained`
    /// isolated-splice fast path as [`view`](Self::view). Call [`StateRef::cast`] inside `build`
    /// to handle a dropped playground stage without panicking, or [`StateRef::downcast`] to
    /// require `S`.
    ///
    /// Chain fixed-footprint sizing (such as `.size(w, h)` or `.w_full().h(32.0)`) on the returned
    /// [`El`] so isolated updates keep stable outer layout bounds and skip root `view()`.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn view_erased(
        &self,
        key: impl IntoMemoKey,
        build: impl Fn(StateRef<'_>, &mut Cx<()>) -> El + 'static,
    ) -> El {
        crate::el().key(key).retained_erased(self, build)
    }

    fn make_spec(&self, builder: RetainedBuilderFn) -> Rc<RetainedSpec> {
        crate::el::used::mark_retained_region();
        crate::memo::note_retained_seen();
        Rc::new(RetainedSpec {
            id: self.hub.id,
            hub: Arc::downgrade(&self.hub),
            provided: capture_provided(),
            builder,
        })
    }
}

impl El {
    fn attach_retained(mut self, region: &RetainedRegion, builder: RetainedBuilderFn) -> Self {
        self.cold_mut().retained = Some(region.make_spec(builder));
        self.flags.set(crate::el::ElFlags::HAS_RETAINED, true);
        self
    }

    /// Marks this element as the keyed host container of `region`, whose child is built by the
    /// owned repeatable builder `build` on both full rebuilds and isolated region splices.
    ///
    /// Use this when you need a specific host container (such as `row()` or `col()`); otherwise
    /// prefer [`RetainedRegion::view`], [`RetainedRegion::view_from`], or
    /// [`RetainedRegion::view_erased`]. Do not add separate static `.child(...)` items on the same
    /// container; containers with extra static children automatically fall back to full `view()`
    /// rebuilds.
    pub fn retained<S: 'static>(
        self,
        region: &RetainedRegion,
        build: impl Fn(&S, &mut Cx<S>) -> El + 'static,
    ) -> Self {
        let builder: RetainedBuilderFn = Rc::new(move |states, core| {
            let state = downcast_ref::<S>(states);
            let mut cx = Cx::<S>::from_core(core);
            let el = build(state, &mut cx);
            (el, cx.core)
        });
        self.attach_retained(region, builder)
    }

    /// Type-erased counterpart to [`El::retained`], delivering the active window's state via
    /// [`StateRef`] and an erased [`Cx<()>`](crate::Cx) so non-generic component builders can
    /// mount a [`RetainedRegion`] on a custom host container without naming `S`.
    ///
    /// Shares the exact same `RetainedSpec` storage, `Provided` scope capture,
    /// `USED_RETAINED_REGION` latch, and `CommitKind::Retained` isolated-splice fast path as
    /// [`El::retained`], with zero extra `Rc` wrapping. Call [`StateRef::cast`] inside `build`
    /// to handle a dropped playground stage without panicking, or [`StateRef::downcast`] to
    /// require `S`.
    pub fn retained_erased(
        self,
        region: &RetainedRegion,
        build: impl Fn(StateRef<'_>, &mut Cx<()>) -> El + 'static,
    ) -> Self {
        let builder: RetainedBuilderFn = Rc::new(move |states, core| {
            let mut cx = Cx::<()>::from_core(core);
            let el = build(StateRef::new(states), &mut cx);
            (el, cx.core)
        });
        self.attach_retained(region, builder)
    }
}
