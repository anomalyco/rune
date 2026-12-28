//! Lazy per-window instrumentation slots (`IdleMeterSlot`, `CommitMeterSlot`,
//! `InteractionTrackerSlot`, and [`CommitWatch`]) owned by `RuntimeCore`.
//!
//! Each slot is zero-sized when its instrumentation feature/profile is compiled out, and lazily
//! allocates its boxed backend through `super::get()` only on first active use.

#![forbid(unsafe_code)]

use std::any::Any;
#[cfg(debug_assertions)]
use std::panic::Location;
use std::sync::Arc;
use std::time::Duration;

use crate::time::Instant;

#[cfg(any(debug_assertions, feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
use super::get;

/// What a debug frame drew, as far as [`IdleMeterSlot`] needs to tell consecutive frames apart.
#[cfg(debug_assertions)]
#[doc(hidden)] pub struct Drawn<'a> {
    #[doc(hidden)] pub instances: &'a [u8],
    #[doc(hidden)] pub key: u64,
    #[doc(hidden)] pub opaque: bool,
}

/// Type-erased debug idle-frame / idle-poll meter backed by `tooling::perf_warn::IdleMeter`.
#[cfg(debug_assertions)]
#[doc(hidden)] pub trait IdleMeterBackend {
    fn polled(&mut self, changed: bool) -> bool;
    fn begins(&mut self, quiet: bool, timer: bool, live: bool);
    fn ends(
        &mut self,
        clock: f64,
        animating: bool,
        drawn: Drawn<'_>,
        name: &dyn Fn() -> Option<String>,
    );
}

/// Per-window idle meter slot; zero-sized in release builds and lazily allocated in debug builds.
#[derive(Default)]
#[doc(hidden)] pub struct IdleMeterSlot {
    #[cfg(debug_assertions)]
    inner: Option<Box<dyn IdleMeterBackend>>,
}

impl IdleMeterSlot {
    #[cfg(debug_assertions)]
    #[inline]
    fn get_or_init(&mut self) -> Option<&mut (dyn IdleMeterBackend + 'static)> {
        if self.inner.is_none()
            && let Some(hooks) = get()
        {
            self.inner = Some((hooks.new_idle_meter)());
        }
        self.inner.as_deref_mut()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn polled(&mut self, changed: bool) -> bool {
        #[cfg(debug_assertions)]
        if changed && let Some(meter) = self.get_or_init() {
            return meter.polled(true);
        }
        changed
    }

    #[cfg(debug_assertions)]
    #[inline]
    #[doc(hidden)] pub fn begins(&mut self, quiet: bool, timer: bool, live: bool) {
        if let Some(meter) = self.get_or_init() {
            meter.begins(quiet, timer, live);
        }
    }

    #[cfg(debug_assertions)]
    #[inline]
    #[doc(hidden)] pub fn ends(
        &mut self,
        clock: f64,
        animating: bool,
        drawn: Drawn<'_>,
        name: impl Fn() -> Option<String>,
    ) {
        if let Some(meter) = self.inner.as_deref_mut() {
            meter.ends(clock, animating, drawn, &name);
        }
    }
}

/// Type-erased debug commit-cause meter backed by `tooling::perf_warn::CommitMeter`.
#[cfg(debug_assertions)]
#[doc(hidden)] pub trait CommitMeterBackend {
    fn poll(&mut self);
    fn handler(
        &mut self,
        name: &'static str,
        path: Option<&str>,
        at: Option<&'static Location<'static>>,
    );
    fn read(&mut self, key: &str, at: Option<&'static Location<'static>>);
    fn wants_noop_check(&self) -> bool;
    fn rebuild_done(&mut self, unchanged: bool);
    fn frame_ends(&mut self, scrolling: bool, committed: bool, instant: Option<&str>);
}

/// Per-window commit meter slot; zero-sized in release builds and lazily allocated in debug builds.
#[derive(Default)]
#[doc(hidden)] pub struct CommitMeterSlot {
    #[cfg(debug_assertions)]
    inner: Option<Box<dyn CommitMeterBackend>>,
}

impl CommitMeterSlot {
    #[cfg(debug_assertions)]
    #[inline]
    fn get_or_init(&mut self) -> Option<&mut (dyn CommitMeterBackend + 'static)> {
        if self.inner.is_none()
            && let Some(hooks) = get()
        {
            self.inner = Some((hooks.new_commit_meter)());
        }
        self.inner.as_deref_mut()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn poll(&mut self) {
        #[cfg(debug_assertions)]
        if let Some(meter) = self.get_or_init() {
            meter.poll();
        }
    }

    #[cfg(debug_assertions)]
    #[inline]
    #[doc(hidden)] pub fn handler(
        &mut self,
        name: &'static str,
        path: Option<&str>,
        at: Option<&'static Location<'static>>,
    ) {
        if let Some(meter) = self.get_or_init() {
            meter.handler(name, path, at);
        }
    }

    #[cfg(debug_assertions)]
    #[inline]
    #[doc(hidden)] pub fn read(&mut self, key: &str, at: Option<&'static Location<'static>>) {
        if let Some(meter) = self.get_or_init() {
            meter.read(key, at);
        }
    }

    #[cfg(debug_assertions)]
    #[inline]
    #[doc(hidden)] pub fn wants_noop_check(&self) -> bool {
        self.inner.as_deref().is_some_and(CommitMeterBackend::wants_noop_check)
    }

    #[cfg(debug_assertions)]
    #[inline]
    #[doc(hidden)] pub fn rebuild_done(&mut self, unchanged: bool) {
        if let Some(meter) = self.inner.as_deref_mut() {
            meter.rebuild_done(unchanged);
        }
    }

    #[cfg(debug_assertions)]
    #[inline]
    #[doc(hidden)] pub fn frame_ends(&mut self, scrolling: bool, committed: bool, instant: Option<&str>) {
        if (self.inner.is_some() || scrolling || (committed && instant.is_some()))
            && let Some(meter) = self.get_or_init()
        {
            meter.frame_ends(scrolling, committed, instant);
        }
    }
}

/// Interned route/control name carried inline by [`InteractionNote`].
#[doc(hidden)] pub struct InteractionName {
    #[doc(hidden)] pub hash: u64,
    #[doc(hidden)] pub text: Arc<str>,
}

/// Inline action note handed back to [`InteractionTrackerSlot::ran`] after a timed handler runs
/// (zero heap allocation, matching `tooling::interaction::Note` without importing it).
#[doc(hidden)] pub struct InteractionNote {
    #[doc(hidden)] pub route: InteractionName,
    #[doc(hidden)] pub control: InteractionName,
    #[doc(hidden)] pub action: &'static str,
    #[doc(hidden)] pub rank: u8,
}

/// Callback computing the largest rebuilt keyed subtrees for a slow interaction trace.
#[doc(hidden)] pub type RebuiltSubtreesFn<'a> = &'a mut dyn FnMut(
    &[(usize, usize)],
    &mut dyn FnMut(&str) -> Arc<str>,
) -> Vec<(Arc<str>, usize)>;

/// Type-erased per-window interaction tracker backed by `tooling::interaction::Tracker`.
#[doc(hidden)] pub trait InteractionTrackerBackend {
    fn note(
        &mut self,
        action: &'static str,
        rank: u8,
        path: Option<&str>,
        page: Option<&str>,
        modal: Option<&str>,
    ) -> InteractionNote;
    fn frame_begins(&mut self, queued: bool, nodes_len: usize, rebuilt: RebuiltSubtreesFn<'_>);
    fn ran(
        &mut self,
        note: InteractionNote,
        at: Option<Instant>,
        started: Instant,
        handler: Duration,
    );
    fn set_reused(&mut self, spans: &mut dyn Iterator<Item = (usize, usize)>);
    fn committed(&mut self, why: u16);
    fn built_and_send(&mut self, shaped: u32, nodes_len: usize);
    fn finish_and_send(
        &mut self,
        submitted: Instant,
        presents_at: Option<Instant>,
        nodes_len: usize,
        rebuilt: RebuiltSubtreesFn<'_>,
    );
    fn flush_and_send(&mut self, nodes_len: usize, rebuilt: RebuiltSubtreesFn<'_>);
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

/// Per-window interaction tracker slot; zero-sized in lean builds without `tooling` or `devtools`.
#[derive(Default)]
#[doc(hidden)] pub struct InteractionTrackerSlot {
    #[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
    inner: Option<Box<dyn InteractionTrackerBackend>>,
}

impl InteractionTrackerSlot {
    #[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
    #[inline]
    fn get_or_init(&mut self) -> Option<&mut (dyn InteractionTrackerBackend + 'static)> {
        if self.inner.is_none()
            && let Some(hooks) = get()
        {
            self.inner = Some((hooks.new_interaction_tracker)());
        }
        self.inner.as_deref_mut()
    }

    #[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn note(
        &mut self,
        action: &'static str,
        rank: u8,
        path: Option<&str>,
        page: Option<&str>,
        modal: Option<&str>,
    ) -> Option<InteractionNote> {
        self.get_or_init()
            .map(|tracker| tracker.note(action, rank, path, page, modal))
    }

    #[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn frame_begins(
        &mut self,
        queued: bool,
        nodes_len: usize,
        rebuilt: RebuiltSubtreesFn<'_>,
    ) {
        if let Some(tracker) = self.get_or_init() {
            tracker.frame_begins(queued, nodes_len, rebuilt);
        }
    }

    #[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn ran(
        &mut self,
        note: InteractionNote,
        at: Option<Instant>,
        started: Instant,
        handler: Duration,
    ) {
        if let Some(tracker) = self.get_or_init() {
            tracker.ran(note, at, started, handler);
        }
    }

    #[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn set_reused(&mut self, spans: &mut dyn Iterator<Item = (usize, usize)>) {
        if let Some(tracker) = self.get_or_init() {
            tracker.set_reused(spans);
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn committed(&mut self, why: u16) {
        #[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
        if let Some(tracker) = self.get_or_init() {
            tracker.committed(why);
        }
        #[cfg(not(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers"))))]
        {
            let _ = why;
        }
    }

    #[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn built_and_send(&mut self, shaped: u32, nodes_len: usize) {
        if let Some(tracker) = self.get_or_init() {
            tracker.built_and_send(shaped, nodes_len);
        }
    }

    #[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn finish_and_send(
        &mut self,
        submitted: Instant,
        presents_at: Option<Instant>,
        nodes_len: usize,
        rebuilt: RebuiltSubtreesFn<'_>,
    ) {
        if let Some(tracker) = self.get_or_init() {
            tracker.finish_and_send(submitted, presents_at, nodes_len, rebuilt);
        }
    }

    #[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn flush_and_send(&mut self, nodes_len: usize, rebuilt: RebuiltSubtreesFn<'_>) {
        if let Some(tracker) = self.get_or_init() {
            tracker.flush_and_send(nodes_len, rebuilt);
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn as_any_mut(&mut self) -> &mut dyn Any {
        self.get_or_init()
            .expect("interaction tracker hooks must be registered in tests")
            .as_any_mut()
    }
}

/// A window's commit watch: `CommitWhy` bits for the commit underway plus lazy debug/interaction
/// instrumentation slots.
#[derive(Default)]
#[doc(hidden)] pub struct CommitWatch {
    /// `CommitWhy` bits for the commit underway; 0 for one outside a frame's checks.
    #[doc(hidden)] pub cause: u16,
    #[doc(hidden)] pub meter: CommitMeterSlot,
    /// Interaction timing slot, populated lazily only when interaction timing is enabled.
    #[doc(hidden)] pub interaction: InteractionTrackerSlot,
}
