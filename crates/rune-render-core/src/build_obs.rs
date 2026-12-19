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

use rune_present::timing::build::{LayerTargetAllocEvent, ObserverSession, PipelineBuildEvent};

/// Process-wide callbacks routing build events into `rune-present`'s `FrameObservation`.
#[derive(Clone, Copy)]
pub struct BuildObsHooks {
    pub obs_active: fn() -> bool,
    pub current_observer_id: fn() -> Option<u64>,
    pub current_observer_session: fn() -> Option<ObserverSession>,
    pub active_observer_session: fn(Option<u64>) -> Option<ObserverSession>,
    pub is_session_active: fn(ObserverSession) -> bool,
    pub emit_pipeline: fn(PipelineBuildEvent),
    pub emit_layer_target: fn(LayerTargetAllocEvent),
    pub push_background_pipeline: fn(ObserverSession, PipelineBuildEvent),
}

static HOOKS: OnceLock<BuildObsHooks> = OnceLock::new();

rune_core::tls::thread_local! {
    /// Nesting depth marking background pipeline-warming threads (`EffectWarm`,
    /// `rune-element-shader`) so builds on those threads tag `warm_thread: true` and route through
    /// the session-tagged background queue instead of UI-thread TLS.
    static WARM_THREAD_DEPTH: Cell<u32> = const { Cell::new(0) };
    /// Originating window's `observer_id` captured on the UI thread when spawning/enqueuing a
    /// background pipeline build, ensuring cross-window attribution stays exact.
    static WARM_OBSERVER_ID: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Installs custom build-observation callbacks. The first installation wins; later calls are a
/// no-op.
pub fn install(hooks: BuildObsHooks) {
    let _ = HOOKS.get_or_init(|| hooks);
}

/// Installs the standard `rune-present` build-observation hooks, once per process.
pub fn install_default() {
    install(BuildObsHooks {
        obs_active: rune_present::timing::stage::obs_active,
        current_observer_id: rune_present::timing::stage::current_observer_id,
        current_observer_session: rune_present::timing::stage::current_observer_session,
        active_observer_session: rune_present::timing::build::active_observer_session,
        is_session_active: rune_present::timing::build::is_observer_session_active,
        emit_pipeline: rune_present::timing::stage::emit_pipeline_built,
        emit_layer_target: rune_present::timing::stage::emit_layer_target_allocated,
        push_background_pipeline: rune_present::timing::build::push_background_pipeline_build,
    });
}

/// Captures the active UI-thread observer ID (when observation is currently open on this thread)
/// so spawned background workers (`EffectWarm`, `rune-element-shader`) attribute builds strictly
/// to their originating window. Costs one `OnceLock` + TLS `bool` load when inactive.
#[inline(always)]
pub fn current_observer_id() -> Option<u64> {
    let hooks = HOOKS.get()?;
    (hooks.current_observer_id)()
}

/// RAII guard marking the current thread as an off-UI pipeline-warming thread (`warm_thread: true`)
/// optionally bound to an originating window's `observer_id`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub struct WarmThreadGuard {
    prev_observer: Option<u64>,
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[doc(hidden)]
pub fn enter_warm_thread_for(observer_id: Option<u64>) -> WarmThreadGuard {
    WARM_THREAD_DEPTH.with(|d| d.set(d.get().saturating_add(1)));
    let prev_observer = WARM_OBSERVER_ID.with(|id| {
        let prev = id.get();
        id.set(observer_id);
        prev
    });
    WarmThreadGuard { prev_observer }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[inline]
pub(crate) fn enter_warm_thread() -> WarmThreadGuard {
    enter_warm_thread_for(None)
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for WarmThreadGuard {
    #[inline]
    fn drop(&mut self) {
        WARM_OBSERVER_ID.with(|id| id.set(self.prev_observer));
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
        (hooks.active_observer_session)(WARM_OBSERVER_ID.get()).is_some()
    } else {
        (hooks.current_observer_session)().is_some()
    }
}

/// Captured start state for an in-flight timed pipeline build.
pub(crate) struct PipelineBuildToken {
    start: rune_core::time::Instant,
    session: ObserverSession,
    warm_thread: bool,
}

/// Starts timing a pipeline compilation if observation is active on this thread, returning `None`
/// with zero clock reads when inactive.
#[inline]
pub(crate) fn begin_pipeline_build() -> Option<PipelineBuildToken> {
    let hooks = HOOKS.get()?;
    if is_warm_thread() {
        let session = (hooks.active_observer_session)(WARM_OBSERVER_ID.get())?;
        Some(PipelineBuildToken {
            start: rune_core::time::now(),
            session,
            warm_thread: true,
        })
    } else {
        let session = (hooks.current_observer_session)()?;
        Some(PipelineBuildToken {
            start: rune_core::time::now(),
            session,
            warm_thread: false,
        })
    }
}

/// Completes a timed pipeline build started by [`begin_pipeline_build`] and emits
/// `FrameObservation::PipelineBuilt`.
///
/// Rechecks that the originating `(observer_id, epoch)` session is still active on both UI-thread
/// and warm-thread builds so builds started before a gate disable or disable/re-enable cycle are
/// dropped cleanly and never leak into a later session.
#[cold]
#[inline(never)]
pub(crate) fn finish_pipeline_build(
    key: &'static str,
    token: PipelineBuildToken,
    precompiled: bool,
) {
    let Some(hooks) = HOOKS.get() else {
        return;
    };
    if !(hooks.is_session_active)(token.session) {
        return;
    }
    let completed_at = rune_core::time::now();
    let duration = completed_at.saturating_duration_since(token.start);
    let event = PipelineBuildEvent {
        key,
        completed_at,
        duration,
        warm_thread: token.warm_thread,
        precompiled,
        seq: None,
    };
    if token.warm_thread {
        (hooks.push_background_pipeline)(token.session, event);
    } else if (hooks.current_observer_session)() == Some(token.session) {
        (hooks.emit_pipeline)(event);
    }
}

/// Runs `build`, capturing wall-clock duration and emitting `FrameObservation::PipelineBuilt` only
/// when build observation is active on this thread. Evaluates `precompiled` lazily only when
/// active; zero clock reads when disabled.
#[inline(always)]
pub(crate) fn observe_pipeline_build<T>(
    label: Option<&str>,
    precompiled: impl FnOnce() -> bool,
    build: impl FnOnce() -> T,
) -> T {
    let token = begin_pipeline_build();
    let out = build();
    if let Some(token) = token {
        finish_pipeline_build(
            crate::pipelines::cache::pipeline_label_key(label),
            token,
            precompiled(),
        );
    }
    out
}

/// Emits `FrameObservation::LayerTargetAllocated` on UI-thread offscreen layer-target allocations
/// and spare-pool reuses when observation is active. Zero format/byte work when disabled.
#[inline(always)]
#[doc(hidden)]
pub fn emit_layer_target_allocated(
    size: [u32; 2],
    format: rune_gpu::TextureFormat,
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
    format: rune_gpu::TextureFormat,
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
            let mut precompiled_evaluated = false;
            let val = observe_pipeline_build(
                Some("uber"),
                || {
                    precompiled_evaluated = true;
                    true
                },
                || 42u32,
            );
            assert_eq!(val, 42);
            assert!(!precompiled_evaluated, "disabled path must not evaluate precompiled closure");
            emit_layer_target_allocated([512, 256], rune_gpu::TextureFormat::Bgra8UnormSrgb, false);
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
        {
            let obs_id = obs.observer_id();
            std::thread::spawn(move || {
                let _warm = enter_warm_thread_for(obs_id);
                assert!(is_warm_thread());
                assert!(is_active());
                observe_pipeline_build(Some("element shader"), || false, || ());
            })
            .join()
            .expect("warm thread join");
        }

        {
            let mut scope = obs.enter_frame(&mut reports);
            assert!(is_active());
            observe_pipeline_build(Some("uber"), || true, || ());
            emit_layer_target_allocated([512, 256], rune_gpu::TextureFormat::Bgra8UnormSrgb, false);
            emit_layer_target_allocated([256, 128], rune_gpu::TextureFormat::Rgba16Float, true);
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

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn in_flight_warm_build_is_dropped_after_disable_and_reenable() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        install_default();
        clear_background_pipeline_builds();

        let gate = FrameGate::new(true);
        let pipes = Rc::new(RefCell::new(Vec::<&'static str>::new()));
        let sink = Rc::clone(&pipes);
        let obs = HostObservability::new(
            WindowObservability {
                on_frame_observation: Some(ObservationRegistration {
                    gate: gate.clone(),
                    hook: Box::new(move |ev| {
                        if let FrameObservation::PipelineBuilt(p) = ev {
                            sink.borrow_mut().push(p.key);
                        }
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

        // Start an off-UI build under the initial enabled epoch.
        let token = {
            let _warm = enter_warm_thread_for(obs.observer_id());
            begin_pipeline_build().expect("active warm session at start")
        };

        // Disable and re-enable the gate while the build is still in flight.
        gate.set_enabled(false);
        gate.set_enabled(true);

        // Finishing the stale build must drop it immediately rather than leaking into the new epoch.
        finish_pipeline_build("stale_in_flight", token, false);
        assert!(!rune_present::timing::build::has_pending_background_pipeline_builds());

        // A new build started under the re-enabled epoch IS delivered.
        {
            let _warm = enter_warm_thread_for(obs.observer_id());
            observe_pipeline_build(Some("backdrop blur"), || true, || ());
        }
        {
            let mut scope = obs.enter_frame(&mut reports);
            scope.end();
            reports.end_attempt(scope.saved_attempt());
        }
        assert_eq!(*pipes.borrow(), vec!["backdrop blur"]);

        gate.set_enabled(false);
    }

    #[test]
    fn ui_build_is_dropped_after_disable_and_reenable_and_untagged_warm_build_is_dropped() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        install_default();
        clear_background_pipeline_builds();

        let gate = FrameGate::new(true);
        let pipes = Rc::new(RefCell::new(Vec::<&'static str>::new()));
        let sink = Rc::clone(&pipes);
        let obs = HostObservability::new(
            WindowObservability {
                on_frame_observation: Some(ObservationRegistration {
                    gate: gate.clone(),
                    hook: Box::new(move |ev| {
                        if let FrameObservation::PipelineBuilt(p) = ev {
                            sink.borrow_mut().push(p.key);
                        }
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

        // Untagged warm thread must NEVER steal the sole active observer.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _warm = enter_warm_thread();
            assert!(!is_active(), "untagged warm thread must not attach to sole observer");
            assert!(begin_pipeline_build().is_none());
        }

        // Start a UI-thread build under epoch 1, then disable & re-enable before finishing it.
        let stale_ui_token = {
            let mut scope = obs.enter_frame(&mut reports);
            let tok = begin_pipeline_build().expect("UI session active at start");
            gate.set_enabled(false);
            gate.set_enabled(true);
            // Even while still inside frame 0's scope, epoch 1 is no longer active.
            finish_pipeline_build("stale_ui_same_scope", tok, false);
            let tok2 = begin_pipeline_build().expect("frame 0 scope latched epoch 1");
            scope.end();
            reports.end_attempt(scope.saved_attempt());
            tok2
        };

        // Entering frame 1 under the new epoch must also reject the stale UI token.
        {
            let mut scope = obs.enter_frame(&mut reports);
            finish_pipeline_build("stale_ui_new_session", stale_ui_token, false);
            observe_pipeline_build(Some("uber"), || true, || ());
            scope.end();
            reports.end_attempt(scope.saved_attempt());
        }

        assert_eq!(*pipes.borrow(), vec!["uber"]);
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
        assert_eq!(texture_format_name(rune_gpu::TextureFormat::Bgra8UnormSrgb), "Bgra8UnormSrgb");
        assert_eq!(texture_format_name(rune_gpu::TextureFormat::Rgba16Float), "Rgba16Float");
        assert_eq!(texture_format_name(rune_gpu::TextureFormat::Rgba8UnormSrgb), "Rgba8UnormSrgb");
    }
}
