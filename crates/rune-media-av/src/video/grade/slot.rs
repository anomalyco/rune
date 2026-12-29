//! Per-[`Player`](super::super::Player) grading configuration slot with lock-free active/temporal
//! flags and the process-wide active-player counter.

use super::super::control::Shared;
use super::super::player::Clock;
use super::sanitize_output_scale;
use super::temporal::{CadenceClock, GradeCadence};
use crate::grade::GradeChain;
use crate::lock::lock;
use crate::native_surface::{ImportedSurface, NativeSurface, SurfaceFrameOverride};
use rune_core::time::Instant;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Conditional `Send` bound matching `SurfaceRendererBackend`'s cross-thread contract: required on
/// non-Apple native targets and relaxed on Apple and `wasm32`.
#[cfg(not(any(target_vendor = "apple", target_arch = "wasm32")))]
#[doc(hidden)]
pub trait GraderSend: Send {}

#[cfg(not(any(target_vendor = "apple", target_arch = "wasm32")))]
impl<T: Send + ?Sized> GraderSend for T {}

#[cfg(any(target_vendor = "apple", target_arch = "wasm32"))]
#[doc(hidden)]
pub trait GraderSend {}

#[cfg(any(target_vendor = "apple", target_arch = "wasm32"))]
impl<T: ?Sized> GraderSend for T {}

/// Type-erased [`PlayerGrader`](super::PlayerGrader) interface returned by [`new_player_grader`],
/// so `rune-host`'s surface renderer never statically references `PlayerGrader`, `GradeRunner`, or
/// grading WGSL shaders unless an app calls [`Player::set_grade_chain`](super::super::Player::set_grade_chain).
#[doc(hidden)]
pub trait PlayerGraderBackend: GraderSend {
    fn begin_prepare(&mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue);
    fn prepare_surface(
        &mut self,
        surface: &NativeSurface,
        imported: &ImportedSurface,
    ) -> Option<SurfaceFrameOverride>;
    fn end_prepare(&mut self);
    fn clear_entries(&mut self);
    fn encode(&mut self, encoder: &mut rune_gpu::CommandEncoder);
    fn note_submitted(&mut self);
    fn trim_unused(&mut self);
    fn residency(&self) -> (u64, u64, u32);
}

type GraderFactory = fn(&rune_gpu::Device, &rune_gpu::Queue) -> Box<dyn PlayerGraderBackend>;

/// Populated on the first non-identity [`Player::set_grade_chain`](super::super::Player::set_grade_chain)
/// so apps that never grade video dead-strip `PlayerGrader` and `GradeRunner`.
static GRADER_FACTORY: OnceLock<GraderFactory> = OnceLock::new();

/// Process-wide count of live `Player` instances holding a non-identity [`GradeChain`].
static ACTIVE_GRADED_PLAYERS: AtomicUsize = AtomicUsize::new(0);

/// Returns `true` when at least one live `Player` currently has a non-identity [`GradeChain`].
#[doc(hidden)]
#[inline]
pub fn any_grade_active() -> bool {
    ACTIVE_GRADED_PLAYERS.load(Ordering::Acquire) > 0
}

/// Constructs a [`PlayerGraderBackend`] once at least one [`Player`](super::super::Player) has
/// attached a non-identity [`GradeChain`]. Returns `None` if grading has never been activated.
#[doc(hidden)]
#[must_use]
pub fn new_player_grader(
    device: &rune_gpu::Device,
    queue: &rune_gpu::Queue,
) -> Option<Box<dyn PlayerGraderBackend>> {
    GRADER_FACTORY.get().map(|factory| factory(device, queue))
}

#[cfg(test)]
pub(in crate::video) fn grader_factory_registered() -> bool {
    GRADER_FACTORY.get().is_some()
}

struct GradeSlotInner {
    chain: Option<Arc<GradeChain>>,
    output_scale: f32,
    cadence: GradeCadence,
    cadence_clock: CadenceClock,
    flush_epoch: u64,
    revision: u64,
}

impl Default for GradeSlotInner {
    fn default() -> Self {
        Self {
            chain: None,
            output_scale: 1.0,
            cadence: GradeCadence::PerFrame,
            cadence_clock: CadenceClock::default(),
            flush_epoch: 0,
            revision: 0,
        }
    }
}

#[derive(Clone)]
pub(in crate::video) struct ActiveGrade {
    pub(super) chain: Arc<GradeChain>,
    pub(super) output_scale: f32,
    pub(super) flush_epoch: u64,
    pub(super) phase: f32,
    pub(super) revision: u64,
}

/// Per-player storage for an optional [`GradeChain`] with lock-free active/temporal flags.
#[derive(Default)]
pub(in crate::video) struct GradeSlot {
    active: AtomicBool,
    temporal: AtomicBool,
    inner: Mutex<GradeSlotInner>,
}

impl GradeSlot {
    #[inline]
    pub(in crate::video) fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    #[inline]
    pub(in crate::video) fn is_temporal(&self) -> bool {
        self.temporal.load(Ordering::Acquire)
    }

    pub(super) fn set_chain(&self, chain: Option<GradeChain>) -> bool {
        let mut inner = lock(&self.inner);
        if inner.chain.as_deref() == chain.as_ref() {
            return false;
        }
        let next_active = chain.as_ref().is_some_and(|c| !c.is_identity());
        let next_temporal = next_active && chain.as_ref().is_some_and(GradeChain::is_temporal);
        inner.chain = chain.map(Arc::new);
        inner.revision = inner.revision.wrapping_add(1);
        let prev_temporal = self.temporal.swap(next_temporal, Ordering::AcqRel);
        if prev_temporal && !next_temporal {
            inner.flush_epoch = inner.flush_epoch.wrapping_add(1);
            inner.cadence_clock.reset();
        }
        if next_active {
            // Register before publishing `ACTIVE_GRADED_PLAYERS` so any renderer observing
            // `any_grade_active() == true` is guaranteed to see the factory.
            let _ = GRADER_FACTORY.get_or_init(|| super::new_boxed_player_grader);
        }
        let prev_active = self.active.swap(next_active, Ordering::AcqRel);
        match (prev_active, next_active) {
            (false, true) => {
                ACTIVE_GRADED_PLAYERS.fetch_add(1, Ordering::AcqRel);
            }
            (true, false) => {
                ACTIVE_GRADED_PLAYERS.fetch_sub(1, Ordering::AcqRel);
            }
            _ => {}
        }
        true
    }

    pub(super) fn chain(&self) -> Option<GradeChain> {
        lock(&self.inner).chain.as_deref().cloned()
    }

    pub(super) fn set_output_scale(&self, scale: f32) -> bool {
        let clean = sanitize_output_scale(scale);
        let mut inner = lock(&self.inner);
        if inner.output_scale.to_bits() == clean.to_bits() {
            return false;
        }
        inner.output_scale = clean;
        inner.revision = inner.revision.wrapping_add(1);
        self.active.load(Ordering::Acquire)
    }

    pub(super) fn output_scale(&self) -> f32 {
        lock(&self.inner).output_scale
    }

    pub(super) fn set_cadence(&self, cadence: GradeCadence) -> bool {
        let clean = cadence.normalized();
        let mut inner = lock(&self.inner);
        if inner.cadence == clean {
            return false;
        }
        inner.cadence = clean;
        if clean == GradeCadence::PerFrame {
            inner.cadence_clock.phase = 1.0;
        }
        inner.revision = inner.revision.wrapping_add(1);
        self.temporal.load(Ordering::Acquire)
    }

    pub(super) fn cadence(&self) -> GradeCadence {
        lock(&self.inner).cadence
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::video) fn step_cadence(
        &self,
        clock: Clock,
        frame_id: Option<u64>,
        playing: bool,
        rate: f32,
        frame_step: f64,
        ctl_disc: u64,
        due: Option<Instant>,
    ) -> (Option<Instant>, bool) {
        let mut inner = lock(&self.inner);
        let cadence = inner.cadence;
        let disc = ctl_disc.wrapping_add(inner.flush_epoch.rotate_left(32));
        inner.cadence_clock.step(cadence, clock, frame_id, playing, rate, frame_step, disc, due)
    }

    pub(in crate::video) fn active_snapshot(&self) -> Option<ActiveGrade> {
        if !self.is_active() {
            return None;
        }
        let inner = lock(&self.inner);
        let chain = inner.chain.as_ref().filter(|c| !c.is_identity())?.clone();
        Some(ActiveGrade {
            chain,
            output_scale: inner.output_scale,
            flush_epoch: inner.flush_epoch,
            phase: inner.cadence_clock.phase,
            revision: inner.revision,
        })
    }
}

impl Drop for GradeSlot {
    fn drop(&mut self) {
        if *self.active.get_mut() {
            ACTIVE_GRADED_PLAYERS.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Shared {
    /// Returns `true` when this player currently has a non-identity [`GradeChain`] attached.
    #[doc(hidden)]
    #[inline]
    pub fn has_active_grade(&self) -> bool {
        self.grade.is_active()
    }
}
