#![forbid(unsafe_code)]
//! Explicit lifecycle state machine ([`CompactGlyphState`]) and non-blocking native background
//! pipeline compilation for the `24 B` compact gray-glyph stream.

#[cfg(not(target_arch = "wasm32"))]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

use super::CompactGlyphPlan;
use super::gpu::CompactGlyphGpu;
#[cfg(not(target_arch = "wasm32"))]
use super::pipeline::{get_or_build_base, get_or_build_pipeline, try_get_cached_pipeline};
#[cfg(not(target_arch = "wasm32"))]
use crate::pipelines::cache::UberKey;

/// Completed compact-glyph pipelines returned by the native background compiler thread.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct CompactGlyphBuildOutput {
    pub(super) uber_key: UberKey,
    pub(super) style_bgl: wgpu::BindGroupLayout,
    pub(super) primary: (wgpu::TextureFormat, wgpu::RenderPipeline),
    pub(super) extra: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
}

/// Non-blocking poll result for [`CompactGlyphBuilding`].
#[cfg(not(target_arch = "wasm32"))]
pub(super) enum BuildPoll {
    Pending,
    Failed,
    Ready(CompactGlyphBuildOutput),
}

/// Owned state of an in-flight native background compact-glyph pipeline compilation.
/// Dropping sets `cancel` so a superseded worker stops before compiling remaining formats.
#[cfg(not(target_arch = "wasm32"))]
pub struct CompactGlyphBuilding {
    pub plan: CompactGlyphPlan,
    cancel: Arc<AtomicBool>,
    done: mpsc::Receiver<Option<CompactGlyphBuildOutput>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for CompactGlyphBuilding {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl CompactGlyphBuilding {
    pub(super) fn poll(&mut self) -> BuildPoll {
        match self.done.try_recv() {
            Ok(Some(built)) => {
                if let Some(thread) = self.thread.take()
                    && thread.is_finished()
                {
                    thread.join().ok();
                }
                BuildPoll::Ready(built)
            }
            Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                if let Some(thread) = self.thread.take()
                    && thread.is_finished()
                {
                    thread.join().ok();
                }
                BuildPoll::Failed
            }
            Err(mpsc::TryRecvError::Empty) => BuildPoll::Pending,
        }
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
    /// A background pipeline compilation started on native for the active uber layout/formats.
    #[cfg(not(target_arch = "wasm32"))]
    BuildStarted(Box<CompactGlyphBuilding>),
    /// All required pipelines are ready and GPU buffers were constructed.
    Activated(Box<CompactGlyphGpu>),
    /// Device limits are insufficient or shader/pipeline compilation failed.
    Failed,
    /// Hidden rest (`give_back(true)`) releases GPU buffers and cancels any in-flight build
    /// while keeping [`CompactGlyphState::Unsupported`] sticky.
    ResetToInactive,
    /// The uber bind-group layout changed (`Classic -> Windfoil`): cancel any stale build and
    /// re-evaluate hardware support.
    UberChanged { supported: bool },
}

/// Side effect returned by [`CompactGlyphState::step`] for the caller to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompactLifecycleEffect {
    /// No follow-up work required.
    None,
    /// Active GPU buffers were dropped while holding non-empty `wide_skipped` ranges; caller
    /// must forget the wide instance upload baseline so the next `prepare` repopulates them.
    ForgetInstances,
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
    /// Compact pipeline and GPU buffers are built and active.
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
            _ => None,
        }
    }

    #[inline]
    pub fn active_mut(&mut self) -> Option<&mut CompactGlyphGpu> {
        match self {
            Self::Active(cg) => Some(cg),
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
            matches!(self, Self::Building(_))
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

    /// Pure lifecycle transition function enforcing single-state invariants and wide-repair
    /// effects whenever an active compact stream with `wide_skipped` ranges is torn down.
    pub fn step(&mut self, event: CompactLifecycleEvent) -> CompactLifecycleEffect {
        match event {
            #[cfg(not(target_arch = "wasm32"))]
            CompactLifecycleEvent::BuildStarted(job) => {
                if matches!(self, Self::Unsupported) {
                    return CompactLifecycleEffect::None;
                }
                match std::mem::replace(self, Self::Building(job)) {
                    Self::Active(cg) if !cg.wide_skipped.is_empty() => {
                        CompactLifecycleEffect::ForgetInstances
                    }
                    _ => CompactLifecycleEffect::None,
                }
            }
            CompactLifecycleEvent::Activated(gpu) => {
                if matches!(self, Self::Unsupported) {
                    return CompactLifecycleEffect::None;
                }
                *self = Self::Active(gpu);
                CompactLifecycleEffect::None
            }
            CompactLifecycleEvent::Failed => match std::mem::replace(self, Self::Unsupported) {
                Self::Active(cg) if !cg.wide_skipped.is_empty() => {
                    CompactLifecycleEffect::ForgetInstances
                }
                _ => CompactLifecycleEffect::None,
            },
            CompactLifecycleEvent::ResetToInactive => {
                if matches!(self, Self::Unsupported) {
                    return CompactLifecycleEffect::None;
                }
                match std::mem::replace(self, Self::Inactive(CompactGlyphPlan::default())) {
                    Self::Active(cg) if !cg.wide_skipped.is_empty() => {
                        CompactLifecycleEffect::ForgetInstances
                    }
                    _ => CompactLifecycleEffect::None,
                }
            }
            CompactLifecycleEvent::UberChanged { supported } => match self {
                Self::Unsupported if supported => {
                    *self = Self::Inactive(CompactGlyphPlan::default());
                    CompactLifecycleEffect::None
                }
                Self::Inactive(_) if !supported => {
                    *self = Self::Unsupported;
                    CompactLifecycleEffect::None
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
                    if let Self::Inactive(dst) = self {
                        let mut plan = std::mem::take(&mut job.plan);
                        plan.clear();
                        *dst = plan;
                    }
                    CompactLifecycleEffect::None
                }
                Self::Active(_) if !supported => match std::mem::replace(self, Self::Unsupported) {
                    Self::Active(cg) if !cg.wide_skipped.is_empty() => {
                        CompactLifecycleEffect::ForgetInstances
                    }
                    _ => CompactLifecycleEffect::None,
                },
                _ => CompactLifecycleEffect::None,
            },
        }
    }

    /// Drops active GPU buffers back to [`Self::Inactive`] (preserving [`Self::Unsupported`]),
    /// returning whether any wide-skipped ranges were held.
    pub fn reset_to_inactive(&mut self) -> bool {
        self.step(CompactLifecycleEvent::ResetToInactive) == CompactLifecycleEffect::ForgetInstances
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn collect_extra_formats(
    primary: wgpu::TextureFormat,
    extra: &[(wgpu::TextureFormat, wgpu::RenderPipeline)],
    additional: Option<wgpu::TextureFormat>,
) -> Vec<wgpu::TextureFormat> {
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
    device: &wgpu::Device,
    uber_key: UberKey,
    uber_bgl: &wgpu::BindGroupLayout,
    primary: wgpu::TextureFormat,
    extra_formats: &[wgpu::TextureFormat],
    cancel: &AtomicBool,
) -> Option<CompactGlyphBuildOutput> {
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    let mut base = get_or_build_base(device, uber_key, uber_bgl);
    let primary_pipe = get_or_build_pipeline(device, uber_key, &mut base, primary)?;
    let mut extra = Vec::with_capacity(extra_formats.len());
    for &fmt in extra_formats {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        if fmt == primary || extra.iter().any(|(f, _)| *f == fmt) {
            continue;
        }
        let p = get_or_build_pipeline(device, uber_key, &mut base, fmt)?;
        extra.push((fmt, p));
    }
    Some(CompactGlyphBuildOutput {
        uber_key,
        style_bgl: base.style_bgl,
        primary: (primary, primary_pipe),
        extra,
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn spawn_compact_glyph_build(
    device: &wgpu::Device,
    uber_key: UberKey,
    uber_bgl: &wgpu::BindGroupLayout,
    primary: wgpu::TextureFormat,
    extra_formats: Vec<wgpu::TextureFormat>,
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
            let built = run_compact_glyph_build(
                &device,
                uber_key,
                &uber_bgl,
                primary,
                &extra_formats,
                &worker_cancel,
            );
            if worker_cancel.load(Ordering::Acquire) {
                return;
            }
            sent.send(built).ok();
            if let Some(wake) = frame_wake {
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
    device: &wgpu::Device,
    uber_key: UberKey,
    format: wgpu::TextureFormat,
    built: &CompactGlyphBuildOutput,
) -> Option<wgpu::RenderPipeline> {
    if built.primary.0 == format {
        return Some(built.primary.1.clone());
    }
    if let Some((_, p)) = built.extra.iter().find(|(f, _)| *f == format) {
        return Some(p.clone());
    }
    try_get_cached_pipeline(device, uber_key, format)
}
