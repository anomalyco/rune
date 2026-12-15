//! Pipeline compilation and offscreen layer-target allocation records carried through
//! [`super::stage::FrameObservation`].
//!
//! Zero GPU or windowing dependencies: pure data structures and bounded cross-thread handoff
//! shared between `rune`, `rune-render`, and `rune-perf-monitor` across native and `wasm32`
//! targets.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// Hard upper bound on queued off-UI-thread pipeline builds waiting to be drained by the next
/// observed UI frame. Prevents unbounded heap growth if a `FrameGate` stays enabled while no UI
/// window draws.
const MAX_PENDING_BACKGROUND_BUILDS: usize = 256;

static PENDING_BACKGROUND_COUNT: AtomicUsize = AtomicUsize::new(0);
static PENDING_BACKGROUND_BUILDS: Mutex<Vec<PipelineBuildEvent>> = Mutex::new(Vec::new());

/// One GPU render pipeline compilation recorded on a `DevicePipelineCache` miss, custom
/// element-shader build, or background `EffectWarm` compile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PipelineBuildEvent {
    /// Stable static pipeline key or label identifying what was compiled (for example `"uber"`,
    /// `"element shader"`, or `"layer gaussian"`).
    pub key: &'static str,
    /// Wall-clock duration spent creating the pipeline on the compiling thread.
    pub duration: Duration,
    /// `true` when compiled off the UI thread (for example on `EffectWarm` or the custom
    /// element-shader background worker); `false` when compiled synchronously on the UI thread.
    pub warm_thread: bool,
    /// `true` when built from precompiled shader bytecode (DXBC/metallib) or a GPU pipeline cache
    /// rather than compiling WGSL from scratch.
    pub precompiled: bool,
    /// Active per-window frame sequence number when compiled inside a UI-thread frame, or `None`
    /// for out-of-frame and background-thread compiles.
    pub seq: Option<u64>,
}

/// One offscreen layer-target texture allocation or spare-pool reuse recorded during layer
/// preparation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LayerTargetAllocEvent {
    /// Allocated or reused texture dimensions `(width, height)` in physical pixels.
    pub size: (u32, u32),
    /// Stable static texture format label (for example `"Bgra8UnormSrgb"` or `"Rgba16Float"`).
    pub format: &'static str,
    /// Backing GPU texture size in bytes (`width * height * bytes_per_pixel`).
    pub bytes: u64,
    /// `true` when satisfied by reusing an existing texture from the spare pool; `false` when a
    /// fresh GPU texture was allocated on a pool miss.
    pub reused_pool: bool,
    /// Active per-window frame sequence number when recorded inside a frame, or `None` outside a
    /// frame scope.
    pub seq: Option<u64>,
}

/// Returns `true` when at least one off-UI-thread [`PipelineBuildEvent`] is queued for delivery.
/// Costs a single acquire atomic load on the empty steady-state fast path.
#[inline(always)]
pub fn has_pending_background_pipeline_builds() -> bool {
    PENDING_BACKGROUND_COUNT.load(Ordering::Acquire) > 0
}

/// Queues a [`PipelineBuildEvent`] produced on a background thread (`EffectWarm`, element-shader
/// worker) for delivery to the next observed UI frame.
///
/// Bounded to [`MAX_PENDING_BACKGROUND_BUILDS`]: if the queue is full, the oldest queued build is
/// evicted so background compilation can never grow memory unboundedly.
pub fn push_background_pipeline_build(event: PipelineBuildEvent) {
    let mut queue = PENDING_BACKGROUND_BUILDS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if queue.len() >= MAX_PENDING_BACKGROUND_BUILDS {
        queue.remove(0);
    }
    queue.push(event);
    PENDING_BACKGROUND_COUNT.store(queue.len(), Ordering::Release);
}

/// Drains all queued off-UI-thread [`PipelineBuildEvent`]s in FIFO order, invoking `f` outside
/// the queue lock. Costs one atomic load when the queue is empty.
pub fn drain_background_pipeline_builds(mut f: impl FnMut(PipelineBuildEvent)) {
    if !has_pending_background_pipeline_builds() {
        return;
    }
    let drained = {
        let mut queue = PENDING_BACKGROUND_BUILDS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let out = std::mem::take(&mut *queue);
        PENDING_BACKGROUND_COUNT.store(0, Ordering::Release);
        out
    };
    for ev in drained {
        f(ev);
    }
}

/// Drops any queued off-UI-thread [`PipelineBuildEvent`]s and releases their buffer. Called when
/// the last enabled [`super::stage::FrameGate`] turns off so stale events never leak into a later
/// recording session.
pub fn clear_background_pipeline_builds() {
    if !has_pending_background_pipeline_builds() {
        return;
    }
    let mut queue = PENDING_BACKGROUND_BUILDS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *queue = Vec::new();
    PENDING_BACKGROUND_COUNT.store(0, Ordering::Release);
}
