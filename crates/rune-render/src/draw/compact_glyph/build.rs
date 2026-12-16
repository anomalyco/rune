#![forbid(unsafe_code)]
//! Explicit lifecycle state machine ([`CompactGlyphState`]), joinable worker drain
//! ([`WorkerDrain`]), and non-blocking native background pipeline compilation for the `24 B`
//! compact gray-glyph stream.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::JoinHandle;

use rune_core::machine::Effects;

use super::CompactGlyphPlan;
use super::gpu::CompactGlyphGpu;
#[cfg(not(target_arch = "wasm32"))]
use super::gpu::CompactLcdPipeline;
#[cfg(not(target_arch = "wasm32"))]
use super::pipeline::{
    get_or_build_base_cancellable, get_or_build_lcd_gray_pipeline_cancellable,
    get_or_build_lcd_pipeline_cancellable, get_or_build_lcd_unfaded_pipeline_cancellable,
    get_or_build_pipeline_cancellable, get_or_build_unfaded_pipeline_cancellable,
    supports_compact_lcd_glyphs, try_get_cached_lcd_pipeline, try_get_cached_lcd_unfaded_pipeline,
    try_get_cached_pipeline, try_get_cached_unfaded_pipeline,
};
#[cfg(not(target_arch = "wasm32"))]
use crate::pipelines::cache::{CompactGlyphBase, UberKey};

/// Non-blocking drain queue for finished or cancelled background shader compiler threads.
///
/// Reaped opportunistically during frame polls and active trims without blocking the UI thread,
/// and joined synchronously on [`Drop`] ahead of GPU handles on `Renderer` / `WarmRenderer`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub struct WorkerDrain {
    handles: Vec<JoinHandle<()>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl WorkerDrain {
    /// Joins `handle` immediately if already finished, else queues it to reap later (and join on
    /// `Drop`), then reaps any previously queued finished handles.
    pub fn push_and_reap(&mut self, handle: JoinHandle<()>) {
        if handle.is_finished() {
            handle.join().ok();
        } else {
            self.handles.push(handle);
        }
        self.reap_finished();
    }

    /// Non-blockingly joins and removes any worker threads that have already exited.
    pub fn reap_finished(&mut self) {
        let mut i = 0;
        while i < self.handles.len() {
            if self.handles[i].is_finished() {
                self.handles.swap_remove(i).join().ok();
            } else {
                i += 1;
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for WorkerDrain {
    fn drop(&mut self) {
        for handle in self.handles.drain(..) {
            handle.join().ok();
        }
    }
}

/// Completed compact-glyph pipelines returned by the native background compiler thread.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct CompactGlyphBuildOutput {
    pub(super) uber_key: UberKey,
    pub(super) base: CompactGlyphBase,
    pub(super) primary: (rune_gpu::TextureFormat, rune_gpu::RenderPipeline),
    pub(super) primary_unfaded: Option<rune_gpu::RenderPipeline>,
    pub(super) extra: Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
    pub(super) extra_unfaded: Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
    /// `None` when LCD was not requested; `Some(Some((fmt, pipe)))` on build success;
    /// `Some(None)` when LCD was requested but unsupported or refused.
    pub(super) lcd: Option<Option<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>>,
    pub(super) lcd_unfaded: Option<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
    /// Single-source grayscale fallbacks (`fs_glyph_compact_lcd_gray`) prebuilt for `extra`
    /// secondary formats whenever `lcd` built cleanly.
    pub(super) lcd_gray_extra: Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
}

/// Non-blocking poll result for [`CompactGlyphBuilding`].
#[cfg(not(target_arch = "wasm32"))]
pub(super) enum BuildPoll {
    Pending,
    Failed,
    Ready(CompactGlyphBuildOutput),
}

/// Owned state of an in-flight native background compact-glyph pipeline compilation.
///
/// UI-thread transitions retire `thread` into [`WorkerDrain`] via [`Self::retire`] so the UI
/// thread never blocks; dropping directly (e.g. `Renderer::drop`) cancels and joins `thread`
/// ahead of GPU handles.
#[cfg(not(target_arch = "wasm32"))]
pub struct CompactGlyphBuilding {
    pub plan: CompactGlyphPlan,
    cancel: Arc<AtomicBool>,
    done: mpsc::Receiver<Option<CompactGlyphBuildOutput>>,
    thread: Option<JoinHandle<()>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for CompactGlyphBuilding {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl CompactGlyphBuilding {
    pub(super) fn poll(&mut self) -> BuildPoll {
        match self.done.try_recv() {
            Ok(Some(built)) => BuildPoll::Ready(built),
            Ok(None) | Err(mpsc::TryRecvError::Disconnected) => BuildPoll::Failed,
            Err(mpsc::TryRecvError::Empty) => BuildPoll::Pending,
        }
    }

    /// Marks the worker cancelled and detaches its `JoinHandle` for non-blocking retirement into
    /// [`WorkerDrain`] so [`Drop`] will not block the UI thread.
    pub(super) fn retire(&mut self) -> Option<JoinHandle<()>> {
        self.cancel.store(true, Ordering::Release);
        self.thread.take()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub(super) fn join_worker(&mut self) {
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }

    #[cfg(test)]
    pub(crate) fn test_stub(plan: CompactGlyphPlan, cancel: Arc<AtomicBool>) -> Self {
        let (_tx, done) = mpsc::channel();
        Self {
            plan,
            cancel,
            done,
            thread: None,
        }
    }
}

/// Input events driving [`CompactGlyphState::step`].
pub enum CompactLifecycleEvent {
    /// A background pipeline compilation started on native (no active GPU buffers to preserve).
    #[cfg(not(target_arch = "wasm32"))]
    BuildStarted(Box<CompactGlyphBuilding>),
    /// A background format compilation started while keeping an active [`CompactGlyphGpu`] and
    /// its `wide_skipped` guard intact for already-prepared frames (`set_format` / `add_format`).
    #[cfg(not(target_arch = "wasm32"))]
    FormatBuildStarted(Box<CompactGlyphBuilding>),
    /// The background format build on [`CompactGlyphState::ActiveBuilding`] completed and its
    /// pipelines were installed in-place on the retained [`CompactGlyphGpu`].
    #[cfg(not(target_arch = "wasm32"))]
    FormatBuildFinished,
    /// Transitions [`CompactGlyphState::ActiveBuilding`] -> [`CompactGlyphState::Building`] after
    /// `sync_compact_and_flush_wide` repaired `gpu.wide_skipped` into `Renderer::instances`.
    #[cfg(not(target_arch = "wasm32"))]
    DemoteActiveToBuilding,
    /// All required pipelines are ready and GPU buffers were constructed.
    Activated(Box<CompactGlyphGpu>),
    /// Device limits are insufficient or shader/pipeline compilation failed.
    Failed,
    /// Hidden rest (`give_back(true)`) releases GPU buffers and cancels any in-flight build
    /// while keeping [`CompactGlyphState::Unsupported`] sticky.
    ResetToInactive,
    /// The uber bind-group layout changed (`Classic -> Windfoil`): cancel any stale build, drop
    /// stale-uber pipelines, and transition to `Inactive` when `supported` or `Unsupported`.
    UberChanged { supported: bool },
}

/// Side effect returned by [`CompactGlyphState::step`] for the caller to run.
#[derive(Debug)]
pub enum CompactLifecycleEffect {
    /// Active GPU buffers were dropped while holding non-empty `wide_skipped` ranges; caller
    /// must forget the wide instance upload baseline so the next `prepare` repopulates them.
    ForgetInstances,
    /// A background worker finished or was cancelled; retire its `JoinHandle` into
    /// [`WorkerDrain`] without blocking the UI thread.
    #[cfg(not(target_arch = "wasm32"))]
    DrainWorker(JoinHandle<()>),
}

#[inline]
fn forget_effect(forget: bool) -> Effects<CompactLifecycleEffect> {
    if forget {
        Effects::one(CompactLifecycleEffect::ForgetInstances)
    } else {
        Effects::none()
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn drain_effect(thread: Option<JoinHandle<()>>) -> Effects<CompactLifecycleEffect> {
    match thread {
        Some(h) => Effects::one(CompactLifecycleEffect::DrainWorker(h)),
        None => Effects::none(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn teardown_effects(
    forget: bool,
    thread: Option<JoinHandle<()>>,
) -> Effects<CompactLifecycleEffect> {
    match (forget, thread) {
        (true, Some(h)) => Effects::two(
            CompactLifecycleEffect::ForgetInstances,
            CompactLifecycleEffect::DrainWorker(h),
        ),
        (true, None) => Effects::one(CompactLifecycleEffect::ForgetInstances),
        (false, Some(h)) => Effects::one(CompactLifecycleEffect::DrainWorker(h)),
        (false, None) => Effects::none(),
    }
}

/// Explicit per-renderer lifecycle state of the `24 B` compact gray-glyph stream.
pub enum CompactGlyphState {
    /// Not yet allocated on the GPU; holds a reusable CPU planning scratch so frames with zero
    /// eligible runs (e.g. all-LCD or outline text) allocate nothing.
    Inactive(CompactGlyphPlan),
    /// Pipeline(s) are compiling on a native background thread while frames fall back cleanly to
    /// the pixel-identical wide `128 B` stream.
    #[cfg(not(target_arch = "wasm32"))]
    Building(Box<CompactGlyphBuilding>),
    /// Compact GPU buffers stay live for previously built formats (preserving `wide_skipped` for
    /// already-prepared draws) while additional/promoted formats compile on a background thread.
    #[cfg(not(target_arch = "wasm32"))]
    ActiveBuilding {
        gpu: Box<CompactGlyphGpu>,
        building: Box<CompactGlyphBuilding>,
    },
    /// Compact pipeline and GPU buffers are built and active for all current formats.
    Active(Box<CompactGlyphGpu>),
    /// Device limits are insufficient or shader/pipeline compilation failed for the active uber
    /// layout; stays on the wide `128 B` stream without retrying every frame.
    Unsupported,
}

impl Default for CompactGlyphState {
    fn default() -> Self {
        Self::Inactive(CompactGlyphPlan::default())
    }
}

impl CompactGlyphState {
    #[inline]
    pub fn active(&self) -> Option<&CompactGlyphGpu> {
        match self {
            Self::Active(cg) => Some(cg),
            #[cfg(not(target_arch = "wasm32"))]
            Self::ActiveBuilding { gpu, .. } => Some(gpu),
            _ => None,
        }
    }

    #[inline]
    pub fn active_mut(&mut self) -> Option<&mut CompactGlyphGpu> {
        match self {
            Self::Active(cg) => Some(cg),
            #[cfg(not(target_arch = "wasm32"))]
            Self::ActiveBuilding { gpu, .. } => Some(gpu),
            _ => None,
        }
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Active(_))
    }

    #[inline]
    pub fn is_building(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            matches!(self, Self::Building(_) | Self::ActiveBuilding { .. })
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    #[inline]
    pub fn is_unsupported(&self) -> bool {
        matches!(self, Self::Unsupported)
    }

    #[cfg(not(any(feature = "uber-shaders", test)))]
    #[inline]
    pub(crate) fn flat_shadows(&self) -> Option<&crate::draw::flat_shadows::FlatShadows> {
        match self {
            Self::Inactive(p) => p.flat_shadows.as_ref(),
            Self::Active(cg) => cg.plan.flat_shadows.as_ref(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Building(job) => job.plan.flat_shadows.as_ref(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::ActiveBuilding { gpu, .. } => gpu.plan.flat_shadows.as_ref(),
            Self::Unsupported => None,
        }
    }

    #[cfg(not(any(feature = "uber-shaders", test)))]
    #[inline]
    pub(crate) fn sync_flat_shadows(&mut self, device: &rune_gpu::Device, staging: &rune_staging::Staging, instances: &[crate::Instance]) {
        let slot = match self {
            Self::Inactive(p) => &mut p.flat_shadows,
            Self::Active(cg) => &mut cg.plan.flat_shadows,
            #[cfg(not(target_arch = "wasm32"))]
            Self::Building(job) => &mut job.plan.flat_shadows,
            #[cfg(not(target_arch = "wasm32"))]
            Self::ActiveBuilding { gpu, .. } => &mut gpu.plan.flat_shadows,
            Self::Unsupported => return,
        };
        crate::draw::flat_shadows::sync_slot(slot, device, staging, instances);
    }

    /// Pure lifecycle transition function enforcing single-state invariants, non-blocking worker
    /// retirement, and wide-repair effects whenever active `wide_skipped` ranges are torn down.
    pub fn step(&mut self, event: CompactLifecycleEvent) -> Effects<CompactLifecycleEffect> {
        match event {
            #[cfg(not(target_arch = "wasm32"))]
            CompactLifecycleEvent::BuildStarted(mut job) => {
                if matches!(self, Self::Unsupported) {
                    return drain_effect(job.retire());
                }
                match std::mem::replace(self, Self::Building(job)) {
                    Self::Active(cg) => forget_effect(!cg.wide_skipped.is_empty()),
                    Self::Building(mut old) => drain_effect(old.retire()),
                    Self::ActiveBuilding { gpu, mut building } => {
                        teardown_effects(!gpu.wide_skipped.is_empty(), building.retire())
                    }
                    Self::Inactive(_) | Self::Unsupported => Effects::none(),
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            CompactLifecycleEvent::FormatBuildStarted(mut job) => {
                if matches!(self, Self::Unsupported) {
                    return drain_effect(job.retire());
                }
                match std::mem::replace(self, Self::Inactive(CompactGlyphPlan::default())) {
                    Self::Active(gpu) => {
                        *self = Self::ActiveBuilding { gpu, building: job };
                        Effects::none()
                    }
                    Self::ActiveBuilding { gpu, mut building } => {
                        let thread = building.retire();
                        *self = Self::ActiveBuilding { gpu, building: job };
                        drain_effect(thread)
                    }
                    Self::Building(mut old) => {
                        let thread = old.retire();
                        *self = Self::Building(job);
                        drain_effect(thread)
                    }
                    Self::Inactive(_) => {
                        *self = Self::Building(job);
                        Effects::none()
                    }
                    Self::Unsupported => unreachable!(),
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            CompactLifecycleEvent::FormatBuildFinished => {
                if !matches!(self, Self::ActiveBuilding { .. }) {
                    return Effects::none();
                }
                let Self::ActiveBuilding { gpu, mut building } =
                    std::mem::replace(self, Self::Inactive(CompactGlyphPlan::default()))
                else {
                    unreachable!()
                };
                *self = Self::Active(gpu);
                drain_effect(building.retire())
            }
            #[cfg(not(target_arch = "wasm32"))]
            CompactLifecycleEvent::DemoteActiveToBuilding => {
                if !matches!(self, Self::ActiveBuilding { .. }) {
                    return Effects::none();
                }
                let Self::ActiveBuilding { gpu, building } =
                    std::mem::replace(self, Self::Inactive(CompactGlyphPlan::default()))
                else {
                    unreachable!()
                };
                *self = Self::Building(building);
                forget_effect(!gpu.wide_skipped.is_empty())
            }
            CompactLifecycleEvent::Activated(gpu) => {
                if matches!(self, Self::Unsupported) {
                    return Effects::none();
                }
                match std::mem::replace(self, Self::Active(gpu)) {
                    Self::Active(old) => forget_effect(!old.wide_skipped.is_empty()),
                    #[cfg(not(target_arch = "wasm32"))]
                    Self::Building(mut old) => drain_effect(old.retire()),
                    #[cfg(not(target_arch = "wasm32"))]
                    Self::ActiveBuilding {
                        gpu: old,
                        mut building,
                    } => teardown_effects(!old.wide_skipped.is_empty(), building.retire()),
                    Self::Inactive(_) | Self::Unsupported => Effects::none(),
                }
            }
            CompactLifecycleEvent::Failed => match std::mem::replace(self, Self::Unsupported) {
                Self::Active(cg) => forget_effect(!cg.wide_skipped.is_empty()),
                #[cfg(not(target_arch = "wasm32"))]
                Self::Building(mut old) => drain_effect(old.retire()),
                #[cfg(not(target_arch = "wasm32"))]
                Self::ActiveBuilding { gpu, mut building } => {
                    teardown_effects(!gpu.wide_skipped.is_empty(), building.retire())
                }
                Self::Inactive(_) | Self::Unsupported => Effects::none(),
            },
            CompactLifecycleEvent::ResetToInactive => {
                if matches!(self, Self::Unsupported) {
                    return Effects::none();
                }
                match std::mem::replace(self, Self::Inactive(CompactGlyphPlan::default())) {
                    Self::Active(cg) => forget_effect(!cg.wide_skipped.is_empty()),
                    #[cfg(not(target_arch = "wasm32"))]
                    Self::Building(mut old) => drain_effect(old.retire()),
                    #[cfg(not(target_arch = "wasm32"))]
                    Self::ActiveBuilding { gpu, mut building } => {
                        teardown_effects(!gpu.wide_skipped.is_empty(), building.retire())
                    }
                    Self::Inactive(_) | Self::Unsupported => Effects::none(),
                }
            }
            CompactLifecycleEvent::UberChanged { supported } => match self {
                Self::Unsupported if supported => {
                    *self = Self::Inactive(CompactGlyphPlan::default());
                    Effects::none()
                }
                Self::Inactive(_) if !supported => {
                    *self = Self::Unsupported;
                    Effects::none()
                }
                #[cfg(not(target_arch = "wasm32"))]
                Self::Building(_) => {
                    let next = if supported {
                        Self::Inactive(CompactGlyphPlan::default())
                    } else {
                        Self::Unsupported
                    };
                    let Self::Building(mut job) = std::mem::replace(self, next) else {
                        unreachable!()
                    };
                    let thread = job.retire();
                    if let Self::Inactive(dst) = self {
                        let mut plan = std::mem::take(&mut job.plan);
                        plan.clear();
                        *dst = plan;
                    }
                    drain_effect(thread)
                }
                #[cfg(not(target_arch = "wasm32"))]
                Self::ActiveBuilding { .. } => {
                    let next = if supported {
                        Self::Inactive(CompactGlyphPlan::default())
                    } else {
                        Self::Unsupported
                    };
                    let Self::ActiveBuilding { gpu, mut building } = std::mem::replace(self, next)
                    else {
                        unreachable!()
                    };
                    teardown_effects(!gpu.wide_skipped.is_empty(), building.retire())
                }
                Self::Active(_) => {
                    let next = if supported {
                        Self::Inactive(CompactGlyphPlan::default())
                    } else {
                        Self::Unsupported
                    };
                    let Self::Active(cg) = std::mem::replace(self, next) else {
                        unreachable!()
                    };
                    forget_effect(!cg.wide_skipped.is_empty())
                }
                _ => Effects::none(),
            },
        }
    }

    /// Drops active GPU buffers back to [`Self::Inactive`] (preserving [`Self::Unsupported`]),
    /// joining any retired worker handle synchronously and returning whether any wide-skipped
    /// ranges were held.
    pub fn reset_to_inactive(&mut self) -> bool {
        let mut forget = false;
        for effect in self.step(CompactLifecycleEvent::ResetToInactive) {
            match effect {
                CompactLifecycleEffect::ForgetInstances => forget = true,
                #[cfg(not(target_arch = "wasm32"))]
                CompactLifecycleEffect::DrainWorker(handle) => {
                    handle.join().ok();
                }
            }
        }
        forget
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn collect_extra_formats(
    primary: rune_gpu::TextureFormat,
    extra: &[(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)],
    additional: Option<rune_gpu::TextureFormat>,
) -> Vec<rune_gpu::TextureFormat> {
    let mut out = Vec::with_capacity(extra.len() + usize::from(additional.is_some()));
    for &(fmt, _) in extra {
        if fmt != primary && !out.contains(&fmt) {
            out.push(fmt);
        }
    }
    if let Some(fmt) = additional
        && fmt != primary
        && !out.contains(&fmt)
    {
        out.push(fmt);
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
fn run_compact_glyph_build(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    uber_bgl: &rune_gpu::BindGroupLayout,
    primary: rune_gpu::TextureFormat,
    extra_formats: &[rune_gpu::TextureFormat],
    want_lcd: bool,
    cancel: &AtomicBool,
) -> Option<CompactGlyphBuildOutput> {
    let is_cancelled = || cancel.load(Ordering::Acquire);
    if is_cancelled() {
        return None;
    }
    let mut base = get_or_build_base_cancellable(device, uber_key, uber_bgl, false, &is_cancelled)?;
    let primary_pipe = get_or_build_pipeline_cancellable(
        device,
        uber_key,
        &mut base,
        primary,
        false,
        &is_cancelled,
    )?;
    let primary_unfaded = get_or_build_unfaded_pipeline_cancellable(
        device,
        uber_key,
        &mut base,
        primary,
        false,
        &is_cancelled,
    );
    if is_cancelled() {
        return None;
    }
    let mut extra = Vec::with_capacity(extra_formats.len());
    let mut extra_unfaded = Vec::with_capacity(extra_formats.len());
    for &fmt in extra_formats {
        if is_cancelled() {
            return None;
        }
        if fmt == primary || extra.iter().any(|(f, _)| *f == fmt) {
            continue;
        }
        let p = get_or_build_pipeline_cancellable(
            device,
            uber_key,
            &mut base,
            fmt,
            false,
            &is_cancelled,
        )?;
        extra.push((fmt, p));
        if let Some(u) = get_or_build_unfaded_pipeline_cancellable(
            device,
            uber_key,
            &mut base,
            fmt,
            false,
            &is_cancelled,
        ) {
            extra_unfaded.push((fmt, u));
        }
    }
    let (lcd, lcd_unfaded) = if want_lcd {
        if !supports_compact_lcd_glyphs(device) {
            (Some(None), None)
        } else {
            let p = get_or_build_lcd_pipeline_cancellable(
                device,
                uber_key,
                &mut base,
                primary,
                false,
                &is_cancelled,
            );
            if is_cancelled() {
                return None;
            }
            let u = if p.is_some() {
                get_or_build_lcd_unfaded_pipeline_cancellable(
                    device,
                    uber_key,
                    &mut base,
                    primary,
                    false,
                    &is_cancelled,
                )
                .map(|pipe| (primary, pipe))
            } else {
                None
            };
            if is_cancelled() {
                return None;
            }
            (Some(p.map(|pipe| (primary, pipe))), u)
        }
    } else {
        (None, None)
    };
    let mut lcd_gray_extra = Vec::new();
    if lcd.as_ref().is_some_and(Option::is_some) {
        for &(fmt, _) in &extra {
            if is_cancelled() {
                return None;
            }
            if let Some(p) = get_or_build_lcd_gray_pipeline_cancellable(
                device,
                uber_key,
                &mut base,
                fmt,
                false,
                &is_cancelled,
            ) {
                lcd_gray_extra.push((fmt, p));
            }
        }
    }
    if is_cancelled() {
        return None;
    }
    Some(CompactGlyphBuildOutput {
        uber_key,
        base,
        primary: (primary, primary_pipe),
        primary_unfaded,
        extra,
        extra_unfaded,
        lcd,
        lcd_unfaded,
        lcd_gray_extra,
    })
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_compact_glyph_build(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    uber_bgl: &rune_gpu::BindGroupLayout,
    primary: rune_gpu::TextureFormat,
    extra_formats: Vec<rune_gpu::TextureFormat>,
    want_lcd: bool,
    frame_wake: Option<Arc<rune_core::live::Wake>>,
    mut plan: CompactGlyphPlan,
) -> Option<Box<CompactGlyphBuilding>> {
    plan.clear();
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);
    let (sent, done) = mpsc::channel();
    let (device, uber_bgl) = (device.clone(), uber_bgl.clone());
    let thread = std::thread::Builder::new()
        .name("rune-compact-glyph".into())
        .spawn(move || {
            #[cfg(target_vendor = "apple")]
            let built = rune_objc::autoreleasepool(|| {
                run_compact_glyph_build(
                    &device,
                    uber_key,
                    &uber_bgl,
                    primary,
                    &extra_formats,
                    want_lcd,
                    &worker_cancel,
                )
            });
            #[cfg(not(target_vendor = "apple"))]
            let built = run_compact_glyph_build(
                &device,
                uber_key,
                &uber_bgl,
                primary,
                &extra_formats,
                want_lcd,
                &worker_cancel,
            );
            if worker_cancel.load(Ordering::Acquire) {
                return;
            }
            if sent.send(built).is_ok()
                && let Some(wake) = frame_wake
            {
                wake.notify();
            }
        })
        .ok()?;
    Some(Box::new(CompactGlyphBuilding {
        plan,
        cancel,
        done,
        thread: Some(thread),
    }))
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn take_pipeline_for(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    format: rune_gpu::TextureFormat,
    built: &CompactGlyphBuildOutput,
) -> Option<rune_gpu::RenderPipeline> {
    if built.primary.0 == format {
        return Some(built.primary.1.clone());
    }
    if let Some((_, p)) = built.extra.iter().find(|(f, _)| *f == format) {
        return Some(p.clone());
    }
    try_get_cached_pipeline(device, uber_key, format)
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn take_unfaded_pipeline_for(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    format: rune_gpu::TextureFormat,
    built: &CompactGlyphBuildOutput,
) -> Option<rune_gpu::RenderPipeline> {
    if built.primary.0 == format {
        return built.primary_unfaded.clone();
    }
    if let Some((_, p)) = built.extra_unfaded.iter().find(|(f, _)| *f == format) {
        return Some(p.clone());
    }
    try_get_cached_unfaded_pipeline(device, uber_key, format)
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn take_lcd_pipeline_for(
    device: &rune_gpu::Device,
    uber_key: UberKey,
    format: rune_gpu::TextureFormat,
    built: &CompactGlyphBuildOutput,
) -> (CompactLcdPipeline, Option<rune_gpu::RenderPipeline>) {
    match &built.lcd {
        None => (CompactLcdPipeline::Unbuilt, None),
        Some(None) => (CompactLcdPipeline::Unsupported, None),
        Some(Some((fmt, pipe))) if *fmt == format => {
            let u = built
                .lcd_unfaded
                .as_ref()
                .filter(|(uf, _)| *uf == format)
                .map(|(_, p)| p.clone())
                .or_else(|| try_get_cached_lcd_unfaded_pipeline(device, uber_key, format));
            (CompactLcdPipeline::Built(pipe.clone()), u)
        }
        Some(Some(_)) => match try_get_cached_lcd_pipeline(device, uber_key, format) {
            Some(p) => (
                CompactLcdPipeline::Built(p),
                try_get_cached_lcd_unfaded_pipeline(device, uber_key, format),
            ),
            None => (CompactLcdPipeline::Unbuilt, None),
        },
    }
}
