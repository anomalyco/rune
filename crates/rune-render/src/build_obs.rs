//! Opt-in zero-cost observer hooks for GPU pipeline compilations (`DevicePipelineCache` misses,
//! custom `El::shader` pipelines, and off-UI `EffectWarm` builds) and offscreen layer-target
//! texture allocations/reuses.
//!
//! Installed once per process alongside `HostObservability` / `FrameGate`. When no hook is
//! installed, every call exits after one `OnceLock::get()` load with zero clock reads, zero TLS
//! lookups, and zero heap traffic. When installed and `FrameGate` is disabled, UI-thread calls
//! exit after one TLS `bool` load (`obs_active()`) and warm-thread calls exit after one relaxed
//! atomic load (`any_gate_enabled()`).

use std::cell::Cell;
use std::sync::OnceLock;

use rune_present::timing::build::{LayerTargetAllocEvent, PipelineBuildEvent};

/// Installed process-wide callbacks routing build events into `rune-present`'s `FrameObservation`.
#[derive(Clone, Copy)]
struct BuildObsHooks {
    obs_active: fn() -> bool,
    any_gate_enabled: fn() -> bool,
    emit_pipeline: fn(PipelineBuildEvent),
    emit_layer_target: fn(LayerTargetAllocEvent),
    push_background_pipeline: fn(PipelineBuildEvent),
}

static HOOKS: OnceLock<BuildObsHooks> = OnceLock::new();

thread_local! {
    /// Nesting depth marking background pipeline-warming threads (`EffectWarm`,
    /// `rune-element-shader`) so builds on those threads tag `warm_thread: true` and route through
    /// the thread-safe background queue instead of UI-thread TLS.
    static WARM_THREAD_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Installs custom build-observation callbacks. The first installation wins; later calls are a
/// no-op.
pub fn install(
    obs_active: fn() -> bool,
    any_gate_enabled: fn() -> bool,
    emit_pipeline: fn(PipelineBuildEvent),
    emit_layer_target: fn(LayerTargetAllocEvent),
    push_background_pipeline: fn(PipelineBuildEvent),
) {
    let _ = HOOKS.get_or_init(|| BuildObsHooks {
        obs_active,
        any_gate_enabled,
        emit_pipeline,
        emit_layer_target,
        push_background_pipeline,
    });
}

/// Installs the standard `rune-present` build-observation hooks, once per process.
pub fn install_default() {
    install(
        rune_present::timing::stage::obs_active,
        rune_present::timing::stage::any_gate_enabled,
        rune_present::timing::stage::emit_pipeline_built,
        rune_present::timing::stage::emit_layer_target_allocated,
        rune_present::timing::build::push_background_pipeline_build,
    );
}

/// RAII guard marking the current thread as an off-UI pipeline-warming thread (`warm_thread: true`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct WarmThreadGuard(());

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn enter_warm_thread() -> WarmThreadGuard {
    WARM_THREAD_DEPTH.with(|d| d.set(d.get().saturating_add(1)));
    WarmThreadGuard(())
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for WarmThreadGuard {
    #[inline]
    fn drop(&mut self) {
        WARM_THREAD_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

/// Returns `true` when the current thread is executing inside an off-UI pipeline-warming worker
/// (such as `EffectWarm` or the `El::shader` background compiler).
#[inline(always)]
pub fn is_warm_thread() -> bool {
    WARM_THREAD_DEPTH.with(|d| d.get() > 0)
}

/// Returns `true` when pipeline build observation is active on the current thread.
#[inline(always)]
pub fn is_active() -> bool {
    let Some(hooks) = HOOKS.get() else {
        return false;
    };
    if is_warm_thread() {
        (hooks.any_gate_enabled)()
    } else {
        (hooks.obs_active)()
    }
}

/// Starts timing a pipeline compilation if observation is active on this thread, returning `None`
/// with zero clock reads when inactive.
#[inline(always)]
pub(crate) fn begin_pipeline_build() -> Option<rune_core::time::Instant> {
    if is_active() {
        Some(rune_core::time::now())
    } else {
        None
    }
}

/// Completes a timed pipeline build started by [`begin_pipeline_build`] and emits
/// `FrameObservation::PipelineBuilt`.
#[cold]
#[inline(never)]
pub(crate) fn finish_pipeline_build(
    key: &'static str,
    start: rune_core::time::Instant,
    precompiled: bool,
) {
    let Some(hooks) = HOOKS.get() else {
        return;
    };
    let warm_thread = is_warm_thread();
    let event = PipelineBuildEvent {
        key,
        duration: start.elapsed(),
        warm_thread,
        precompiled,
        seq: None,
    };
    if warm_thread {
        (hooks.push_background_pipeline)(event);
    } else {
        (hooks.emit_pipeline)(event);
    }
}

/// Runs `build`, capturing wall-clock duration and emitting `FrameObservation::PipelineBuilt` only
/// when build observation is active on this thread. Zero clock reads when disabled.
#[inline(always)]
pub(crate) fn observe_pipeline_build<T>(
    label: Option<&str>,
    precompiled: bool,
    build: impl FnOnce() -> T,
) -> T {
    let start = begin_pipeline_build();
    let out = build();
    if let Some(start) = start {
        finish_pipeline_build(
            crate::pipelines::cache::pipeline_label_key(label),
            start,
            precompiled,
        );
    }
    out
}

/// Emits `FrameObservation::LayerTargetAllocated` on UI-thread offscreen layer-target allocations
/// and spare-pool reuses when observation is active. Zero format/byte work when disabled.
#[inline(always)]
pub(crate) fn emit_layer_target_allocated(
    size: [u32; 2],
    format: wgpu::TextureFormat,
    reused_pool: bool,
) {
    let Some(hooks) = HOOKS.get() else {
        return;
    };
    if !(hooks.obs_active)() {
        return;
    }
    emit_layer_target_allocated_slow(hooks, size, format, reused_pool);
}

#[cold]
#[inline(never)]
fn emit_layer_target_allocated_slow(
    hooks: &BuildObsHooks,
    size: [u32; 2],
    format: wgpu::TextureFormat,
    reused_pool: bool,
) {
    let bpp = u64::from(format.block_copy_size(None).unwrap_or(4));
    let bytes = u64::from(size[0])
        .saturating_mul(u64::from(size[1]))
        .saturating_mul(bpp);
    (hooks.emit_layer_target)(LayerTargetAllocEvent {
        size: (size[0], size[1]),
        format: crate::pipelines::cache::texture_format_name(format),
        bytes,
        reused_pool,
        seq: None,
    });
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Mutex;

    use rune_present::timing::build::{
        LayerTargetAllocEvent, PipelineBuildEvent, clear_background_pipeline_builds,
    };
    use rune_present::timing::encoded::FrameReports;
    use rune_present::timing::stage::{
        FrameGate, FrameObservation, HostObservability, ObservationRegistration,
        WindowObservability,
    };

    use super::*;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn disabled_gate_skips_pipeline_clock_and_layer_emission() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        install_default();
        clear_background_pipeline_builds();

        let gate = FrameGate::new(false);
        let seen = Rc::new(RefCell::new(0usize));
        let sink = Rc::clone(&seen);
        let obs = HostObservability::new(
            WindowObservability {
                on_frame_observation: Some(ObservationRegistration {
                    gate,
                    hook: Box::new(move |ev| match ev {
                        FrameObservation::PipelineBuilt(_)
                        | FrameObservation::LayerTargetAllocated(_) => {
                            *sink.borrow_mut() += 1;
                        }
                        _ => {}
                    }),
                }),
                ..Default::default()
            },
            Some("main"),
        );
        let mut reports = FrameReports::with_observability(
            None,
            obs.wants_stages(),
            obs.observation_slot(),
            Some("main"),
        );

        {
            let mut scope = obs.enter_frame(&mut reports);
            assert!(!is_active(), "disabled gate must keep build_obs inactive on UI thread");
            assert!(begin_pipeline_build().is_none());
            let val = observe_pipeline_build(Some("uber"), true, || 42u32);
            assert_eq!(val, 42);
            emit_layer_target_allocated([512, 256], wgpu::TextureFormat::Bgra8UnormSrgb, false);
            #[cfg(not(target_arch = "wasm32"))]
            {
                let _warm = enter_warm_thread();
                assert!(is_warm_thread());
                assert!(
                    !is_active(),
                    "disabled gate must keep build_obs inactive on warm thread"
                );
                assert!(begin_pipeline_build().is_none());
            }
            scope.end();
            reports.end_attempt(scope.saved_attempt());
        }

        assert_eq!(*seen.borrow(), 0);
    }

    #[test]
    fn enabled_gate_emits_ui_and_warm_thread_pipeline_and_layer_events() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        install_default();
        clear_background_pipeline_builds();

        let gate = FrameGate::new(true);
        let pipes = Rc::new(RefCell::new(Vec::<PipelineBuildEvent>::new()));
        let layers = Rc::new(RefCell::new(Vec::<LayerTargetAllocEvent>::new()));
        let p_sink = Rc::clone(&pipes);
        let l_sink = Rc::clone(&layers);

        let obs = HostObservability::new(
            WindowObservability {
                on_frame_observation: Some(ObservationRegistration {
                    gate: gate.clone(),
                    hook: Box::new(move |ev| match ev {
                        FrameObservation::PipelineBuilt(p) => p_sink.borrow_mut().push(*p),
                        FrameObservation::LayerTargetAllocated(l) => l_sink.borrow_mut().push(*l),
                        _ => {}
                    }),
                }),
                ..Default::default()
            },
            Some("main"),
        );
        let mut reports = FrameReports::with_observability(
            None,
            obs.wants_stages(),
            obs.observation_slot(),
            Some("main"),
        );

        #[cfg(not(target_arch = "wasm32"))]
        std::thread::spawn(|| {
            let _warm = enter_warm_thread();
            assert!(is_warm_thread());
            assert!(is_active());
            observe_pipeline_build(Some("element shader"), false, || ());
        })
        .join()
        .expect("warm thread join");

        {
            let mut scope = obs.enter_frame(&mut reports);
            assert!(is_active());
            observe_pipeline_build(Some("uber"), true, || ());
            emit_layer_target_allocated([512, 256], wgpu::TextureFormat::Bgra8UnormSrgb, false);
            emit_layer_target_allocated([256, 128], wgpu::TextureFormat::Rgba16Float, true);
            scope.end();
            reports.end_attempt(scope.saved_attempt());
        }

        let pipes = pipes.borrow();
        #[cfg(not(target_arch = "wasm32"))]
        {
            assert_eq!(pipes.len(), 2);
            assert_eq!(pipes[0].key, "uber");
            assert!(!pipes[0].warm_thread);
            assert!(pipes[0].precompiled);
            assert_eq!(pipes[0].seq, Some(0));
            assert_eq!(pipes[1].key, "element shader");
            assert!(pipes[1].warm_thread);
            assert!(!pipes[1].precompiled);
            assert_eq!(pipes[1].seq, None);
        }
        #[cfg(target_arch = "wasm32")]
        {
            assert_eq!(pipes.len(), 1);
            assert_eq!(pipes[0].key, "uber");
            assert!(!pipes[0].warm_thread);
            assert!(pipes[0].precompiled);
            assert_eq!(pipes[0].seq, Some(0));
        }

        let layers = layers.borrow();
        assert_eq!(layers.len(), 2);
        assert_eq!(layers[0].size, (512, 256));
        assert_eq!(layers[0].format, "Bgra8UnormSrgb");
        assert_eq!(layers[0].bytes, 512 * 256 * 4);
        assert!(!layers[0].reused_pool);
        assert_eq!(layers[0].seq, Some(0));

        assert_eq!(layers[1].size, (256, 128));
        assert_eq!(layers[1].format, "Rgba16Float");
        assert_eq!(layers[1].bytes, 256 * 128 * 8);
        assert!(layers[1].reused_pool);
        assert_eq!(layers[1].seq, Some(0));

        gate.set_enabled(false);
    }

    #[test]
    fn label_and_format_helpers_cover_builtin_keys() {
        use crate::pipelines::cache::{pipeline_label_key, texture_format_name};
        assert_eq!(pipeline_label_key(Some("uber")), "uber");
        assert_eq!(pipeline_label_key(Some("element shader")), "element shader");
        assert_eq!(pipeline_label_key(Some("backdrop blur")), "backdrop blur");
        assert_eq!(pipeline_label_key(Some("unknown dynamic")), "render pipeline");
        assert_eq!(pipeline_label_key(None), "render pipeline");
        assert_eq!(texture_format_name(wgpu::TextureFormat::Bgra8UnormSrgb), "Bgra8UnormSrgb");
        assert_eq!(texture_format_name(wgpu::TextureFormat::Rgba16Float), "Rgba16Float");
        assert_eq!(texture_format_name(wgpu::TextureFormat::Rgba8UnormSrgb), "Rgba8UnormSrgb");
    }
}
