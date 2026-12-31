//! Non-blocking retirement of GPU resources a resting window or a hidden or parked overlay gives
//! back.
//!
//! Dropping GPU textures or a renderer on a shared device polls once with `PollType::Poll` so
//! already-finished submissions retire immediately without waiting on the UI thread. When work
//! is still in flight on the queue, `Retire` arms a work-done flag on that queue and schedules
//! non-blocking retries on later event-loop turns with bounded backoff until that submission
//! retires (via a retry poll or another surface's submit) or the device is lost or dropped.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use crate::machine::Effects;
use crate::render::residency::{LayerSurfacePools, ResidencyDetail};
use crate::render::{Gpu, Renderer};
use crate::runtime::RuntimeCore;
use crate::time::Instant;

/// First retry interval after a non-blocking poll finds work still in flight.
#[doc(hidden)] pub const INITIAL_RETRY: Duration = Duration::from_millis(16);
/// Upper bound on the backoff while waiting for a busy or stalled GPU.
#[doc(hidden)] pub const MAX_RETRY: Duration = Duration::from_millis(250);

/// Post-trim polling action for visible idle rest (`give_back(false)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum VisibleRestPoll {
    /// Skip polling and leave any existing `Retire` state untouched.
    None,
    /// Clear any pending `Retire` state because the device is lost after a drop.
    ClearLost,
    /// Issue one non-blocking `PollType::Poll` without arming deferred retry (empty visible rest
    /// on macOS or when recyclable oversized uploads are in flight).
    PollOnce,
    /// Issue one non-blocking `PollType::Poll` via `Retire::retire_now`, arming deferred retry if
    /// GPU work is still in flight.
    RetireNow,
}

/// Plans the single post-trim poll action for visible idle rest (`give_back(false)`), coalescing
/// the macOS / oversized-upload idle poll with drop-triggered retirement so `PollType::Poll` runs
/// at most once per call.
#[doc(hidden)] pub const fn plan_visible_rest_poll(
    gpu_lost: bool,
    is_macos: bool,
    oversized_in_flight: bool,
    released_damage: bool,
    dropped_resources: bool,
) -> VisibleRestPoll {
    if released_damage || dropped_resources {
        if gpu_lost { VisibleRestPoll::ClearLost } else { VisibleRestPoll::RetireNow }
    } else if !gpu_lost
        && crate::window::rest::should_poll_on_idle_rest(is_macos, oversized_in_flight)
    {
        VisibleRestPoll::PollOnce
    } else {
        VisibleRestPoll::None
    }
}

/// Whether `trim_unused` should issue a single post-trim non-blocking `PollType::Poll`.
///
/// Coalesces the macOS / oversized-upload poll, in-flight staging chunks above the idle floor
/// (`rune_staging::IDLE_KEEP_CHUNKS`), backend-specific renderer-drop polling (DX12/Vulkan), and
/// explicit compositor drops (`extra_dropped`, including on GL and Metal) into one decision so
/// `PollType::Poll` runs at most once per call.
#[doc(hidden)] pub const fn should_poll_trim_unused(
    gpu_lost: bool,
    is_macos: bool,
    oversized_in_flight: bool,
    staging_in_flight_above_idle: bool,
    backend: rune_gpu::Backend,
    vendor: u32,
    renderer_dropped: bool,
    extra_dropped: bool,
) -> bool {
    !gpu_lost
        && (extra_dropped
            || staging_in_flight_above_idle
            || crate::window::rest::should_poll_on_idle_rest(is_macos, oversized_in_flight)
            || crate::window::rest::should_poll_after_resource_drop(
                backend,
                vendor,
                renderer_dropped,
            ))
}

/// Returns `true` when either staging ring holds more in-flight chunks than `IDLE_KEEP_CHUNKS`.
#[doc(hidden)] pub fn has_staging_in_flight_above_idle(renderer: &Renderer) -> bool {
    let uploads = &renderer.core.uploads;
    uploads
        .staging
        .as_ref()
        .is_some_and(|s| s.in_flight_chunks() > rune_staging::IDLE_KEEP_CHUNKS)
        || uploads
            .frame_writes
            .as_ref()
            .is_some_and(|s| s.in_flight_chunks() > rune_staging::IDLE_KEEP_CHUNKS)
}

/// Returns `true` when any GPU texture or buffer kind shrank in bytes or allocation count.
#[doc(hidden)] pub fn gpu_resources_dropped(
    before: &crate::render::GpuResourceUsage,
    after: &crate::render::GpuResourceUsage,
) -> bool {
    before
        .kinds
        .iter()
        .zip(&after.kinds)
        .any(|(b, a)| a.bytes < b.bytes || a.count < b.count)
}

/// Republishes residency after a give-back or trim into `rt` and the process ledger from one walk,
/// returning the `LayerSurfaces` breakdown when `detail` asks for it.
fn republish_residency(
    renderer: &Renderer,
    rt: &RuntimeCore,
    detail: ResidencyDetail,
    usage: Option<crate::render::GpuResourceUsage>,
) -> Option<LayerSurfacePools> {
    let wid = rt.residency_window_id();
    let sample = renderer.residency_sample(wid, Some(&rt.text.atlas), Some(&rt.images), detail);
    rt.set_gpu_residency(Some(sample.residency()));
    let usage = usage.unwrap_or_else(|| renderer.gpu_resource_usage_for(wid));
    rt.set_gpu_resource_usage(Some(usage));
    crate::render::residency::publish_window_residency(sample.residency());
    sample.layer_pools()
}

/// State of deferred non-blocking GPU retirement for a window or an overlay.
#[derive(Default)]
#[doc(hidden)] pub enum Retire<G = Weak<Gpu>> {
    /// Nothing is waiting for the GPU to finish.
    #[default]
    Idle,
    /// Work submitted before a hide or park is still in flight on `gpu`.
    /// `done` flips true once wgpu triages that submission (either on our retry poll or on
    /// another surface's submit).
    Pending {
        gpu: G,
        done: Arc<AtomicBool>,
        due: Instant,
        delay: Duration,
    },
}

#[doc(hidden)] pub enum RetireEvent<G = Weak<Gpu>> {
    /// An immediate non-blocking poll after dropping resources found work still in flight.
    Busy { gpu: G, done: Arc<AtomicBool>, now: Instant },
    /// A retry deadline may have arrived.
    Due { now: Instant },
    /// The due poll ran and found the work still in flight (`done` still false).
    StillBusy { now: Instant },
    /// The work retired, the device was lost, or the device was dropped.
    Finished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum RetireEffect {
    /// Perform one non-blocking `PollType::Poll` on the pending device and feed back
    /// `Finished` or `StillBusy`.
    PollNow,
}

impl<G> Retire<G> {
    #[doc(hidden)] pub fn step(&mut self, event: RetireEvent<G>) -> Effects<RetireEffect> {
        match event {
            RetireEvent::Busy { gpu, done, now } => {
                *self = Retire::Pending { gpu, done, due: now + INITIAL_RETRY, delay: INITIAL_RETRY };
                Effects::none()
            }
            RetireEvent::Due { now } => match self {
                Retire::Idle => Effects::none(),
                Retire::Pending { done, .. } if done.load(Ordering::Acquire) => {
                    *self = Retire::Idle;
                    Effects::none()
                }
                Retire::Pending { due, .. } if *due <= now => Effects::one(RetireEffect::PollNow),
                Retire::Pending { .. } => Effects::none(),
            },
            RetireEvent::StillBusy { now } => {
                match self {
                    Retire::Pending { done, .. } if done.load(Ordering::Acquire) => {
                        *self = Retire::Idle;
                    }
                    Retire::Pending { due, delay, .. } => {
                        *delay = (*delay * 2).min(MAX_RETRY);
                        *due = now + *delay;
                    }
                    Retire::Idle => {}
                }
                Effects::none()
            }
            RetireEvent::Finished => {
                *self = Retire::Idle;
                Effects::none()
            }
        }
    }

    #[doc(hidden)] pub fn deadline(&self) -> Option<Instant> {
        match self {
            Retire::Idle => None,
            Retire::Pending { done, due, .. } => (!done.load(Ordering::Acquire)).then_some(*due),
        }
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        self.step(RetireEvent::Finished);
    }

    /// Runs a single non-blocking `PollType::Poll` via `poll` and arms deferred retry via
    /// `on_work_done` when `PollStatus::Poll` reports work still in flight. Never polls a second
    /// time after registering `on_work_done`: if work drained in that window without firing
    /// synchronously, the next due `poll_due` clears it instead of double-polling.
    #[doc(hidden)] pub fn retire_now_with(
        &mut self,
        gpu_lost: bool,
        gpu_ref: impl FnOnce() -> G,
        now: Instant,
        mut poll: impl FnMut(rune_gpu::PollType) -> Option<rune_gpu::PollStatus>,
        on_work_done: impl FnOnce(Arc<AtomicBool>),
    ) {
        if gpu_lost {
            self.clear();
            return;
        }
        match poll(rune_gpu::PollType::Poll) {
            Some(rune_gpu::PollStatus::Poll) => {
                let done = Arc::new(AtomicBool::new(false));
                on_work_done(done.clone());
                if done.load(Ordering::Acquire) {
                    self.clear();
                } else {
                    self.step(RetireEvent::Busy { gpu: gpu_ref(), done, now });
                }
            }
            Some(rune_gpu::PollStatus::QueueEmpty | rune_gpu::PollStatus::WaitSucceeded) | None => {
                self.clear();
            }
        }
    }

    /// Executes `plan` via injected `poll` / `on_work_done` hooks (at most one `PollType::Poll`,
    /// preserving `ClearLost` clearing) and returns `true` whenever `PollType::Poll` ran so the
    /// caller trims any staging chunks returned during the poll (including `<= 128 KiB` chunks).
    #[doc(hidden)] pub fn run_visible_rest_poll(
        &mut self,
        plan: VisibleRestPoll,
        gpu_ref: impl FnOnce() -> G,
        now: Instant,
        mut poll: impl FnMut(rune_gpu::PollType) -> Option<rune_gpu::PollStatus>,
        on_work_done: impl FnOnce(Arc<AtomicBool>),
    ) -> bool {
        match plan {
            VisibleRestPoll::None => false,
            VisibleRestPoll::ClearLost => {
                self.clear();
                false
            }
            VisibleRestPoll::PollOnce => {
                poll(rune_gpu::PollType::Poll);
                true
            }
            VisibleRestPoll::RetireNow => {
                self.retire_now_with(false, gpu_ref, now, poll, on_work_done);
                true
            }
        }
    }
}

impl Retire<Weak<Gpu>> {
    /// Polls `gpu` once without waiting. When work is still in flight, arms a deferred
    /// non-blocking retry so dropped textures and renderer resources still retire once that work
    /// ends, even if every surface on the device is idle afterwards.
    #[doc(hidden)] pub fn retire_now(&mut self, gpu: &Arc<Gpu>, now: Instant) {
        self.retire_now_with(
            gpu.is_lost(),
            || Arc::downgrade(gpu),
            now,
            |kind| rune_gpu::health::poll(&gpu.device, kind).ok(),
            |flag| gpu.queue.on_submitted_work_done(move || flag.store(true, Ordering::Release)),
        );
    }

    /// Runs a due non-blocking poll, clearing once the tracked submission has retired or backing
    /// off while it is still in flight. Also clears immediately if the tracked device has already
    /// dropped. Returns `true` when a pending retirement finishes.
    #[doc(hidden)] pub fn poll_due(&mut self, now: Instant) -> bool {
        let was_pending = matches!(self, Retire::Pending { .. });
        if matches!(self, Retire::Pending { gpu, .. } if gpu.strong_count() == 0) {
            self.clear();
            return true;
        }
        for effect in self.step(RetireEvent::Due { now }) {
            match effect {
                RetireEffect::PollNow => {
                    let (gpu, done) = match self {
                        Retire::Pending { gpu, done, .. } => (gpu.upgrade(), done.clone()),
                        Retire::Idle => return was_pending,
                    };
                    let Some(gpu) = gpu.filter(|gpu| !gpu.is_lost()) else {
                        self.clear();
                        return true;
                    };
                    let still_busy = matches!(
                        rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll),
                        Ok(rune_gpu::PollStatus::Poll)
                    ) && !done.load(Ordering::Acquire);
                    drop(gpu);
                    if still_busy && self.is_active() {
                        self.step(RetireEvent::StillBusy { now });
                    } else {
                        self.clear();
                    }
                }
            }
        }
        was_pending && matches!(self, Retire::Idle)
    }

    /// Gives back what a resting renderer holds on `gpu` (`all`: out of sight, what the last
    /// frame used and the staging chunks too) without waiting on the GPU: one non-blocking poll
    /// retires finished submissions, and work still in flight retires on a later turn
    /// (`poll_due`) instead of blocking the UI thread with `wait_indefinitely()`. Returns the
    /// `LayerSurfaces` breakdown at `detail`, from the walk that republished the owners.
    #[doc(hidden)] pub fn give_back(
        &mut self,
        gpu: &Arc<Gpu>,
        renderer: &mut Renderer,
        rt: &mut RuntimeCore,
        all: bool,
        now: Instant,
        detail: ResidencyDetail,
    ) -> Option<LayerSurfacePools> {
        self.give_back_with_drop(gpu, renderer, rt, all, now, detail, false)
    }

    #[doc(hidden)] pub fn give_back_with_drop(
        &mut self,
        gpu: &Arc<Gpu>,
        renderer: &mut Renderer,
        rt: &mut RuntimeCore,
        all: bool,
        now: Instant,
        detail: ResidencyDetail,
        extra_dropped: bool,
    ) -> Option<LayerSurfacePools> {
        let wid = rt.residency_window_id();
        let lost_before = gpu.is_lost();
        let before = (!all && !lost_before && !extra_dropped).then(|| renderer.gpu_resource_usage_for(wid));
        let oversized_in_flight = !all && !lost_before && renderer.has_oversized_uploads_in_flight();
        renderer.core.sync_outline_used_rows(rt.text.atlas.outlines.rows());
        renderer.core.sync_atlas_used_rows(&rt.text.atlas);
        let released_damage = renderer.give_back(all, &mut rt.text.atlas.resident_caches, &rt.images);
        let mut after = (!all).then(|| renderer.gpu_resource_usage_for(wid));
        if all {
            // Poll once so completed submissions retire and hand back staging chunks before
            // trimming; what is still in flight retires on a later turn.
            self.retire_now(gpu, now);
            renderer.trim_uploads();
        } else {
            let dropped_resources = extra_dropped
                || before
                    .as_ref()
                    .zip(after.as_ref())
                    .is_some_and(|(b, a)| gpu_resources_dropped(b, a));
            // Coalesce the macOS / oversized-upload idle poll with drop-triggered retirement into
            // at most one post-trim non-blocking poll (avoiding both double-polling on macOS /
            // oversized uploads and the 4-9 ms Iris Xe post-poll penalty on empty rests).
            let plan = plan_visible_rest_poll(
                gpu.is_lost(),
                cfg!(target_os = "macos"),
                oversized_in_flight,
                released_damage,
                dropped_resources,
            );
            if self.run_visible_rest_poll(
                plan,
                || Arc::downgrade(gpu),
                now,
                |kind| rune_gpu::health::poll(&gpu.device, kind).ok(),
                |flag| gpu.queue.on_submitted_work_done(move || flag.store(true, Ordering::Release)),
            ) {
                renderer.core.uploads.trim_oversized();
                renderer.sync_staging_cpu_gauge();
                after = None;
            }
        }
        republish_residency(renderer, rt, detail, after)
    }

    /// Periodic soft give-back during sustained active drawing (`RestEffect::TrimUnused`): uses
    /// the same non-blocking poll guard as visible idle rest and keeps the warm 1 MiB SDR / 2 MiB HDR (4-target) spare layer
    /// pool and recently-closed `El::cache` targets resident without blocking the UI thread.
    /// Coalesces the macOS / oversized-upload poll, DX12/Vulkan renderer-drop polling, and explicit
    /// compositor cache drops (across all live backends, including GL) into at most one post-trim
    /// non-blocking `PollType::Poll` so deferred destructions enter triage promptly without
    /// double-polling. Returns the `LayerSurfaces` breakdown at `detail`, as [`Self::give_back`]
    /// does.
    #[doc(hidden)] pub fn trim_unused(
        &mut self,
        gpu: &Arc<Gpu>,
        renderer: &mut Renderer,
        rt: &mut RuntimeCore,
        detail: ResidencyDetail,
    ) -> Option<LayerSurfacePools> {
        self.trim_unused_with_drop(gpu, renderer, rt, detail, false)
    }

    pub(crate) fn trim_unused_with_drop(
        &mut self,
        gpu: &Arc<Gpu>,
        renderer: &mut Renderer,
        rt: &mut RuntimeCore,
        detail: ResidencyDetail,
        extra_dropped: bool,
    ) -> Option<LayerSurfacePools> {
        let wid = rt.residency_window_id();
        let lost_before = gpu.is_lost();
        let watch_resource_drop = !lost_before
            && !extra_dropped
            && crate::window::rest::should_poll_after_resource_drop(
                gpu.backend(),
                gpu.vendor(),
                true,
            );
        let before = watch_resource_drop.then(|| renderer.gpu_resource_usage_for(wid));
        let oversized_in_flight = !lost_before && renderer.has_oversized_uploads_in_flight();
        let staging_in_flight_above_idle = !lost_before && has_staging_in_flight_above_idle(renderer);
        renderer.core.sync_outline_used_rows(rt.text.atlas.outlines.rows());
        renderer.core.sync_atlas_used_rows(&rt.text.atlas);
        renderer.trim_unused(&mut rt.text.atlas.resident_caches, &rt.images);
        let after = renderer.gpu_resource_usage_for(wid);
        let renderer_dropped = before
            .as_ref()
            .is_some_and(|b| gpu_resources_dropped(b, &after));
        let mut usage = Some(after);
        if should_poll_trim_unused(
            gpu.is_lost(),
            cfg!(target_os = "macos"),
            oversized_in_flight,
            staging_in_flight_above_idle,
            gpu.backend(),
            gpu.vendor(),
            renderer_dropped,
            extra_dropped,
        ) {
            rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll).ok();
            renderer.core.uploads.trim_oversized();
            renderer.sync_staging_cpu_gauge();
            usage = None;
        }
        republish_residency(renderer, rt, detail, usage)
    }

    /// Post-close spare layer trim (`Tx::request_cold_trim`): trims `Layers::spare` down to the
    /// warm floor (`<= 1 MiB` SDR / `<= 2 MiB` HDR, `<= 4` targets discrete or `<= 2` on iGPUs),
    /// polls once non-blockingly on DX12/Vulkan if GPU targets dropped, and republishes residency.
    #[doc(hidden)] pub fn trim_spare_to_warm(
        &mut self,
        gpu: &Arc<Gpu>,
        renderer: &mut Renderer,
        rt: &mut RuntimeCore,
        detail: ResidencyDetail,
    ) -> Option<LayerSurfacePools> {
        let wid = rt.residency_window_id();
        let watch_resource_drop = !gpu.is_lost()
            && crate::window::rest::should_poll_after_resource_drop(
                gpu.backend(),
                gpu.vendor(),
                true,
            );
        let before = watch_resource_drop.then(|| renderer.gpu_resource_usage_for(wid));
        renderer.trim_spare_to_warm();
        let after = renderer.gpu_resource_usage_for(wid);
        let dropped_resources = before
            .as_ref()
            .is_some_and(|b| gpu_resources_dropped(b, &after));
        if !gpu.is_lost()
            && crate::window::rest::should_poll_after_resource_drop(
                gpu.backend(),
                gpu.vendor(),
                dropped_resources,
            )
        {
            rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll).ok();
        }
        republish_residency(renderer, rt, detail, Some(after))
    }

    /// Upgrades and clears any pending shared device for one last non-blocking poll on drop.
    #[doc(hidden)] pub fn take_gpu(&mut self) -> Option<Arc<Gpu>> {
        match std::mem::take(self) {
            Retire::Pending { gpu, done, .. } if !done.load(Ordering::Acquire) => gpu.upgrade(),
            _ => None,
        }
    }
}

impl<T> Retire<Weak<T>> {
    fn is_active(&self) -> bool {
        matches!(
            self,
            Retire::Pending { gpu, done, .. }
                if gpu.strong_count() > 0 && !done.load(Ordering::Acquire)
        )
    }

    fn live_deadline(&self) -> Option<Instant> {
        match self {
            Retire::Pending { gpu, done, due, .. }
                if gpu.strong_count() > 0 && !done.load(Ordering::Acquire) =>
            {
                Some(*due)
            }
            _ => None,
        }
    }

    fn tracks(&self, target: &Arc<T>) -> bool {
        match self {
            Retire::Idle => false,
            Retire::Pending { gpu, .. } => {
                gpu.strong_count() > 0 && std::ptr::eq(gpu.as_ptr(), Arc::as_ptr(target))
            }
        }
    }
}

/// Whether a dropped window host should poll `gpu` (or arm deferred non-blocking retirement) after
/// dropping its own surface, compositor holds, readback staging buffers, and renderers: only when
/// at least one sibling owner keeps the device alive (`strong_count > 1`) and it is not lost.
/// When `strong_count <= 1`, dropping the last `Arc<Gpu>` destroys the `wgpu::Device` itself;
/// polling a lost device is skipped so teardown never stalls.
#[doc(hidden)] pub const fn should_poll_dropped_gpu(strong_count: usize, gpu_lost: bool) -> bool {
    strong_count > 1 && !gpu_lost
}

/// Deduplicates `candidates` by pointer identity—dropping duplicate internal references first so
/// `Arc::strong_count` reflects only *external* sibling owners—and yields every distinct healthy
/// handle kept alive outside `candidates`.
#[doc(hidden)] pub fn dedup_shared_arcs<T, const N: usize>(
    candidates: [Option<Arc<T>>; N],
    is_lost: impl Fn(&T) -> bool,
) -> impl Iterator<Item = Arc<T>> {
    let mut unique: [Option<Arc<T>>; N] = std::array::from_fn(|_| None);
    let mut len = 0usize;
    for candidate in candidates.into_iter().flatten() {
        if !unique[..len].iter().flatten().any(|seen| Arc::ptr_eq(seen, &candidate)) {
            unique[len] = Some(candidate);
            len += 1;
        }
    }
    unique
        .into_iter()
        .flatten()
        .filter(move |arc| should_poll_dropped_gpu(Arc::strong_count(arc), is_lost(arc)))
}

/// One-shot GPU slot teardown shared by `Host::release_gpu_for_drop` and `Drop for Host`.
///
/// Drops `initial_gpu`, `parked_gpu`'s renderer (and duplicate `Arc<Gpu>`), and `active_gpu`'s
/// renderer, runs `terminal_loss.prepare_clean_gpu_drop` once with exact external-owner
/// `Arc::strong_count` detection (upgrading `retire` strictly afterwards so its weak handle never
/// inflates `is_last`), and invokes `on_shared` once for each distinct healthy `Arc<Gpu>` still
/// owned by a sibling window or overlay.
#[doc(hidden)] pub fn drain_host_gpus_for_drop(
    gpu_dropped: &mut bool,
    initial_gpu: &mut Option<Arc<Gpu>>,
    parked_gpu: &mut Option<(Arc<Gpu>, Renderer)>,
    active_gpu: &mut Option<(Arc<Gpu>, Renderer)>,
    retire: &mut Retire,
    terminal_loss: &crate::render::loss_latch::TerminalLoss,
    mut on_shared: impl FnMut(Arc<Gpu>),
) {
    if *gpu_dropped {
        return;
    }
    *gpu_dropped = true;
    *initial_gpu = None;

    let parked = parked_gpu.take().and_then(|(gpu, renderer)| {
        drop(renderer);
        let dup = active_gpu.as_ref().is_some_and(|(active, _)| Arc::ptr_eq(active, &gpu));
        (!dup).then_some(gpu)
    });
    let active = active_gpu.take().map(|(gpu, renderer)| {
        if gpu.is_lost() {
            crate::render::residency::purge_lost_device_epoch(renderer.device_key().as_u64());
        }
        terminal_loss.prepare_clean_gpu_drop(Some(&gpu));
        drop(renderer);
        gpu
    });
    if active.is_none() {
        match parked.as_ref() {
            Some(gpu) if Arc::strong_count(gpu) == 1 => {
                if let Some(latch) = terminal_loss.latch()
                    && !latch.is_failed()
                {
                    gpu.callbacks.mark_clean_drop();
                    if latch.attached_gpus() == 0 {
                        latch.detach();
                    }
                }
            }
            Some(_) => {}
            None => terminal_loss.prepare_clean_gpu_drop(None),
        }
    }
    // Upgrade `retire` strictly after `prepare_clean_gpu_drop` so its weak reference never
    // inflates `Arc::strong_count(&gpu)` when determining `is_last` for a terminal latch.
    let pending_retire = retire.take_gpu();

    for gpu in dedup_shared_arcs([active, parked, pending_retire], Gpu::is_lost) {
        on_shared(gpu);
    }
}

/// Event-loop-owned pending GPU retirements handed off by permanently closed windows whose last
/// submission was still in flight when their `Host` dropped.
///
/// Stores only `Weak` references so closed windows never pin a device alive, deduplicates by
/// pointer identity (keeping at most one entry per live device), and drops completed or dead
/// entries immediately.
#[doc(hidden)] pub struct RetireSet<T = Gpu> {
    #[doc(hidden)] pub entries: Vec<Retire<Weak<T>>>,
}

impl<T> Default for RetireSet<T> {
    fn default() -> Self {
        Self { entries: Vec::new() }
    }
}

impl<T> RetireSet<T> {
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Earliest retry deadline across still-pending live entries (`None` when empty, completed,
    /// or every tracked device has already dropped).
    #[doc(hidden)] pub fn deadline(&self) -> Option<Instant> {
        self.entries.iter().filter_map(Retire::live_deadline).min()
    }

    /// Drops completed, idle, or already-deallocated device entries without polling.
    #[doc(hidden)] pub fn prune_inactive(&mut self) {
        self.entries.retain(Retire::is_active);
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        self.entries.clear();
    }
}

impl RetireSet<Gpu> {
    /// Polls `gpu` once without waiting and keeps a deferred non-blocking retry entry only while
    /// work remains in flight on `gpu`. Replaces any existing entry for the same `Gpu`.
    #[doc(hidden)] pub fn retire_now(&mut self, gpu: &Arc<Gpu>, now: Instant) {
        self.prune_inactive();
        if let Some(idx) = self.entries.iter().position(|entry| entry.tracks(gpu)) {
            self.entries[idx].retire_now(gpu, now);
            if !self.entries[idx].is_active() {
                self.entries.swap_remove(idx);
            }
            return;
        }
        let mut entry = Retire::default();
        entry.retire_now(gpu, now);
        if entry.is_active() {
            self.entries.push(entry);
        }
    }

    /// Polls every entry whose retry deadline has arrived and removes completed, lost, or dropped
    /// entries.
    #[doc(hidden)] pub fn poll_due(&mut self, now: Instant) {
        self.prune_inactive();
        self.entries.retain_mut(|entry| {
            entry.poll_due(now);
            entry.is_active()
        });
    }
}
