//! Web (`wasm32`) panic hook: chains cleanly with any previously installed panic hook, logs panics
//! (with JS stack traces) to `console.error`, latches the web host dead on fatal panics so no
//! further frames run, marks active canvases with `data-rune-panicked="true"` (and the attributed
//! island's canvas with `data-rune-panic-source="true"`), dispatches a bubbling, cancelable
//! `runepanic` DOM `CustomEvent` (`detail: { message, location, phase, island }`), disconnects all
//! registered JS and winit observers/listeners/timers so restarting in place leaves no callbacks
//! firing into the dead instance, and invokes any reachable `App::on_panic` callback before wasm
//! aborts.
//!
//! When built with `panic = "unwind"` and an opt-in recovery (`catch_unwind`) scope is active on
//! the panicking stack, fatal module-wide teardown is deferred so the recovery scope contains the
//! panic to its single island while sibling islands continue running.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::panic::PanicHookInfo;
use std::rc::Weak;
#[cfg(not(rune_strip_panics))]
use std::sync::Once;
use std::sync::{Arc, atomic::Ordering};

use wasm_bindgen::JsValue;

use crate::app::SharedCore;

use super::web_math::panic::{
    ActiveIsland, ActiveIslandStack, CleanupRegistry, PanicTargetMeta, PanicTeardownEffect,
    PanicTeardownEvent, PanicTeardownState, normalize_island_id, resolve_panic_dispatch,
    step_panic_teardown,
};
#[cfg(not(rune_strip_panics))]
use super::web_math::panic::should_defer_fatal_teardown;
use super::{Running, health, web_math};

struct PanicTarget {
    id: u64,
    canvas_id: Option<String>,
    canvas: Option<web_sys::HtmlCanvasElement>,
    is_webgpu: bool,
    shared: Arc<SharedCore>,
    running: Weak<RefCell<Option<Running>>>,
}

#[derive(Default)]
struct PanicRegistry {
    next_id: u64,
    targets: Vec<PanicTarget>,
    cleanups: CleanupRegistry,
}

thread_local! {
    static GATE: web_math::panic::PanicGate = const { web_math::panic::PanicGate::new() };
    static TEARDOWN: Cell<PanicTeardownState> = const { Cell::new(PanicTeardownState::Live) };
    static PHASE: Cell<crate::PanicPhase> = const { Cell::new(crate::PanicPhase::Update) };
    static ACTIVE_ISLAND: ActiveIslandStack = const { ActiveIslandStack::new() };
    static REGISTRY: RefCell<PanicRegistry> = RefCell::default();
}

/// Lightweight cloneable handle identifying a registered primary or sibling island target for
/// O(1) active-island attribution without borrowing [`REGISTRY`].
#[derive(Clone, Debug)]
pub(super) struct TargetRef {
    pub(super) id: u64,
    pub(super) canvas_id: Option<String>,
}

impl TargetRef {
    /// Pushes this island onto [`ACTIVE_ISLAND`] for the duration of the returned RAII guard.
    pub(super) fn enter(&self) -> IslandScopeGuard {
        ACTIVE_ISLAND.with(|stack| {
            stack.push(Some(ActiveIsland::new(self.id, self.canvas_id.clone())));
        });
        IslandScopeGuard
    }
}

/// RAII registration handle removing a web host or island canvas from [`REGISTRY`] on clean drop.
pub(super) struct TargetGuard {
    id: u64,
    canvas_id: Option<String>,
}

impl TargetGuard {
    pub(super) fn target_ref(&self) -> TargetRef {
        TargetRef {
            id: self.id,
            canvas_id: self.canvas_id.clone(),
        }
    }
}

impl Drop for TargetGuard {
    fn drop(&mut self) {
        let id = self.id;
        REGISTRY
            .try_with(|reg| {
                if let Ok(mut reg) = reg.try_borrow_mut() {
                    reg.targets.retain(|target| target.id != id);
                }
            })
            .ok();
    }
}

/// RAII handle removing a JS-only panic cleanup hook on normal clean shutdown so it only fires on
/// fatal panics or explicit `rune::web::shutdown()` (including panics while `Running`'s `RefCell`
/// is borrowed on the active stack).
pub(super) struct CleanupGuard(u64);

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        let id = self.0;
        REGISTRY
            .try_with(|reg| {
                if let Ok(mut reg) = reg.try_borrow_mut() {
                    reg.cleanups.unregister(id);
                }
            })
            .ok();
    }
}

/// RAII guard tagging the active [`crate::PanicPhase`] while a frame, input handler, or update
/// runs on the web main thread.
pub(super) struct PhaseGuard(crate::PanicPhase);

impl Drop for PhaseGuard {
    fn drop(&mut self) {
        let prev = self.0;
        PHASE.try_with(|phase| phase.set(prev)).ok();
    }
}

/// RAII guard popping an active-island attribution frame from [`ACTIVE_ISLAND`] on drop (including
/// unwinds).
pub(super) struct IslandScopeGuard;

impl Drop for IslandScopeGuard {
    fn drop(&mut self) {
        ACTIVE_ISLAND.try_with(ActiveIslandStack::pop).ok();
    }
}

/// Clears [`GATE`]'s active-hook flag and advances [`TEARDOWN`] when [`handle_panic`] exits.
struct ActiveHookGuard;

impl Drop for ActiveHookGuard {
    fn drop(&mut self) {
        GATE.with(web_math::panic::PanicGate::leave);
        TEARDOWN.with(|slot| {
            let mut state = slot.get();
            let _ = step_panic_teardown(&mut state, PanicTeardownEvent::Finished);
            slot.set(state);
        });
    }
}

/// Installs Rune's web panic hook once per module, chaining any hook previously installed via
/// `std::panic::set_hook`.
///
/// Under `--cfg rune_strip_panics`, `rune strip-panics` rewrites diverging panic-entry functions
/// to call `__rune_panic_notify` directly before trapping, so `install` retains that entry point
/// without pulling `std::panic::set_hook` or `PanicHookInfo` formatting into the binary.
pub(super) fn install() {
    #[cfg(not(rune_strip_panics))]
    {
        static INSTALLED: Once = Once::new();
        INSTALLED.call_once(|| {
            let prev = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                handle_panic(info, prev.as_ref());
            }));
        });
    }
    #[cfg(rune_strip_panics)]
    {
        std::hint::black_box(health::__rune_panic_notify as extern "C" fn());
    }
}

/// Whether the web host has already latched a fatal panic or explicit shutdown and should stop
/// scheduling frames or running callbacks.
pub(super) fn is_panicked() -> bool {
    GATE.with(web_math::panic::PanicGate::is_panicked)
}

/// Temporarily sets the active [`crate::PanicPhase`] for the current scope.
pub(super) fn enter_phase(phase: crate::PanicPhase) -> PhaseGuard {
    let prev = PHASE.with(|slot| slot.replace(phase));
    PhaseGuard(prev)
}

/// Explicitly clears active-island attribution for non-island work (such as `AppHandle::update`)
/// for the duration of the returned guard, even when nested inside an outer island scope.
pub(super) fn enter_no_island() -> IslandScopeGuard {
    ACTIVE_ISLAND.with(|stack| stack.push(None));
    IslandScopeGuard
}

/// Runs `body` inside `r`'s active-island attribution scope and `phase`. When opt-in panic
/// recovery (`App::recover_panics`) is enabled on a `panic = "unwind"` build, catches panics
/// escaping commit, layout, paint, render, settle, or input handling so the failure is contained
/// to this island's fallback UI while sibling islands keep running.
#[inline]
pub(super) fn run_with_island_recovery<R>(
    r: &mut Running,
    window: &rune_window::window::Window,
    phase: crate::PanicPhase,
    body: impl FnOnce(&mut Running) -> R,
) -> Option<R> {
    let mut out = None;
    let mut body = Some(body);
    run_with_island_recovery_dyn(r, window, phase, &mut |running: &mut Running| {
        if let Some(f) = body.take() {
            out = Some(f(running));
        }
    });
    out
}

#[inline(never)]
fn run_with_island_recovery_dyn(
    r: &mut Running,
    window: &rune_window::window::Window,
    phase: crate::PanicPhase,
    body: &mut dyn FnMut(&mut Running),
) {
    let _island = r.panic_target.enter();
    let _phase = enter_phase(phase);
    if !r.app.rt().panic_recovery_enabled() {
        body(r);
        return;
    }
    let was_panicked = r.app.rt().is_panicked();
    let capture_loc = r.app.rt().panic_location_capture_enabled();
    let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(capture_loc);
    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(r))) {
        let mut payload = Some(payload);
        r.app.with_driver(&mut |core, driver| {
            if let Some(p) = payload.take() {
                core.handle_caught_panic(driver, phase, p);
            }
        });
        let is_repeat = r
            .app
            .rt()
            .panic_report()
            .is_some_and(crate::PanicReport::is_repeat);
        r.last_presented = None;
        r.frame_touch.mark_full();
        if web_math::panic::should_redraw_after_recovered_panic(was_panicked, is_repeat) {
            r.request_redraw(window);
        }
    }
}

/// Registers a primary web app or mounted island so the panic hook can attribute panics to its
/// canvas, mark it `data-rune-panicked="true"`, dispatch `runepanic`, stop scheduling, unconfigure
/// WebGPU surfaces, and invoke `App::on_panic`.
pub(super) fn register_target(
    canvas_id: Option<String>,
    canvas: Option<web_sys::HtmlCanvasElement>,
    shared: Arc<SharedCore>,
    running: Weak<RefCell<Option<Running>>>,
) -> TargetGuard {
    let resolved_id = normalize_island_id(canvas_id)
        .or_else(|| canvas.as_ref().and_then(|c| normalize_island_id(Some(c.id()))));
    let id = REGISTRY.with(|reg| {
        let mut reg = reg.borrow_mut();
        let id = reg.next_id.wrapping_add(1).max(1);
        reg.next_id = id;
        reg.targets.push(PanicTarget {
            id,
            canvas_id: resolved_id.clone(),
            canvas,
            is_webgpu: false,
            shared,
            running,
        });
        id
    });
    TargetGuard { id, canvas_id: resolved_id }
}

/// Updates the `<canvas>` attached to a previously registered target once `resumed` creates it.
pub(super) fn set_target_canvas(
    guard: &mut TargetGuard,
    canvas: Option<web_sys::HtmlCanvasElement>,
) {
    let id = guard.id;
    let discovered_id = guard
        .canvas_id
        .clone()
        .or_else(|| canvas.as_ref().and_then(|c| normalize_island_id(Some(c.id()))));
    guard.canvas_id = discovered_id.clone();
    REGISTRY.with(|reg| {
        if let Ok(mut reg) = reg.try_borrow_mut()
            && let Some(target) = reg.targets.iter_mut().find(|t| t.id == id)
        {
            target.canvas = canvas;
            if target.canvas_id.is_none() {
                target.canvas_id = discovered_id;
            }
        }
    });
}

/// Records whether `target_id`'s canvas is locked to a WebGPU context so fatal teardown can safely
/// call `GPUCanvasContext.unconfigure()` even while `Running` is borrowed on the panicking stack.
pub(super) fn set_target_webgpu(target_id: u64, is_webgpu: bool) {
    REGISTRY.with(|reg| {
        if let Ok(mut reg) = reg.try_borrow_mut()
            && let Some(target) = reg.targets.iter_mut().find(|t| t.id == target_id)
        {
            target.is_webgpu = is_webgpu;
        }
    });
}

/// Registers a JS-only observer/listener/timer/device disposal hook invoked during fatal panic
/// teardown or `rune::web::shutdown()` even when `Running`'s `RefCell` is currently borrowed on
/// the panicking stack.
pub(super) fn register_cleanup(dispose: impl FnOnce() + 'static) -> CleanupGuard {
    let id = REGISTRY.with(|reg| reg.borrow_mut().cleanups.register(Box::new(dispose)));
    CleanupGuard(id)
}

/// Registers panic/shutdown-time destruction of a `wgpu::Device` (skipped when the returned guard
/// is dropped cleanly on normal exit).
pub(super) fn register_gpu_device(device: rune_gpu::Device) -> CleanupGuard {
    register_cleanup(move || {
        device.destroy();
    })
}

fn run_registered_cleanups() {
    let cleanups = REGISTRY.with(|reg| {
        let Ok(mut reg) = reg.try_borrow_mut() else {
            return Vec::new();
        };
        reg.cleanups.take_all()
    });
    for dispose in cleanups {
        dispose();
    }
}

fn unconfigure_registered_webgpu_canvases() {
    let canvases: Vec<web_sys::HtmlCanvasElement> = REGISTRY.with(|reg| {
        let Ok(reg) = reg.try_borrow() else {
            return Vec::new();
        };
        reg.targets
            .iter()
            .filter(|t| t.is_webgpu)
            .filter_map(|t| t.canvas.clone())
            .collect()
    });
    for canvas in canvases {
        health::unconfigure_webgpu_canvas(&canvas);
    }
}

/// Disconnects all Rune and winit web observers, DOM listeners, timers, rAF callbacks, GPU watches,
/// and WebGPU swap buffers without borrowing `Running` or winit's `Canvas`/`Runner` `RefCell`s.
fn disconnect_all_observers_and_listeners() {
    super::platform::dispose_all_viewports();
    super::platform::dispose_all_clipboard_writes();
    super::platform::dispose_all_idle_tasks();
    super::input::shutdown_warmup();
    health::dispose_all_gpu_watches();
    unconfigure_registered_webgpu_canvases();
    run_registered_cleanups();
    rune_window::platform::web::detach_all_web_listeners();
    super::page::clear_for_shutdown();
}

/// Explicit idempotent teardown for `rune::web::shutdown()`: latches the module stopped, marks all
/// targets quitting, detaches every Rune and winit observer/listener/timer, unconfigures WebGPU
/// canvases, and drops any unborrowed `Running` instances.
pub(super) fn run_shutdown() {
    GATE.with(web_math::panic::PanicGate::latch_shutdown);
    let runnings = REGISTRY.with(|reg| {
        let Ok(reg) = reg.try_borrow() else {
            return Vec::new();
        };
        for target in &reg.targets {
            target.shared.quitting.store(true, Ordering::Release);
        }
        reg.targets.iter().map(|t| t.running.clone()).collect::<Vec<_>>()
    });
    disconnect_all_observers_and_listeners();
    for weak_running in runnings {
        let Some(rc) = weak_running.upgrade() else {
            continue;
        };
        let Ok(mut slot) = rc.try_borrow_mut() else {
            continue;
        };
        if let Some(r) = slot.take() {
            r.panic_teardown();
        }
    }
}

/// Writes `header` with a captured JavaScript `Error().stack` trace to `console.error`.
fn log_panic_message_to_console(mut msg: String) {
    // Embed the JS stack directly inside the message body so hosts whose `console.error` omits
    // traces (or Firefox's console, which rewrites attached Rust stack frames) still show it.
    msg.push_str("\n\nStack:\n\n");
    let err = js_sys::Error::new("");
    if let Some(stack) = js_sys::Reflect::get(&err, &JsValue::from_str("stack"))
        .ok()
        .and_then(|value| value.as_string())
    {
        msg.push_str(&stack);
    }
    // Trailing blank lines keep Safari DevTools from rewriting the formatted message contents.
    msg.push_str("\n\n");
    web_sys::console::error_1(&JsValue::from_str(&msg));
}

#[cfg(not(rune_strip_panics))]
fn handle_panic(
    info: &PanicHookInfo<'_>,
    prev: &(dyn Fn(&PanicHookInfo<'_>) + Sync + Send),
) {
    // When built with `panic = "unwind"` and executing inside an opt-in recovery (`catch_unwind`)
    // scope, keep the web host alive so the enclosing recovery scope contains the panic to its
    // island. Still log the stack trace and invoke the chained hook (for `capture_panic_location`).
    if should_defer_fatal_teardown(
        cfg!(panic = "unwind"),
        crate::runtime::panic_recovery::in_recovery_scope(),
    ) {
        log_panic_message_to_console(info.to_string());
        prev(info);
        return;
    }
    handle_fatal_panic(Some((info, prev)));
}

/// Runs fatal teardown and dispatches a generic `runepanic` event (without panic payload text or
/// source location) for builds rewritten by `rune strip-panics`.
#[cfg(rune_strip_panics)]
#[cold]
#[inline(never)]
pub(super) fn notify_stripped_panic() {
    handle_fatal_panic(None);
}

type ChainedHook<'a> = (&'a PanicHookInfo<'a>, &'a (dyn Fn(&PanicHookInfo<'_>) + Sync + Send));

fn handle_fatal_panic(chained: Option<ChainedHook<'_>>) {
    let status = GATE.with(web_math::panic::PanicGate::enter_status);
    if status == web_math::panic::PanicEnterStatus::Reentrant {
        return;
    }
    let effects = TEARDOWN.with(|slot| {
        let mut state = slot.get();
        let effects = step_panic_teardown(&mut state, PanicTeardownEvent::Enter);
        slot.set(state);
        effects
    });
    if effects.is_empty() {
        GATE.with(web_math::panic::PanicGate::leave);
        return;
    }
    let _hook_guard = ActiveHookGuard;

    let phase = PHASE.with(Cell::get);
    let active_island = ACTIVE_ISLAND.with(ActiveIslandStack::current);

    let targets = REGISTRY.with(|reg| {
        let Ok(reg) = reg.try_borrow() else {
            return Vec::new();
        };
        reg.targets
            .iter()
            .map(|t| {
                (
                    t.id,
                    t.canvas_id.clone(),
                    t.canvas.clone(),
                    t.shared.clone(),
                    t.running.clone(),
                )
            })
            .collect::<Vec<_>>()
    });

    let metas: Vec<PanicTargetMeta> = targets
        .iter()
        .map(|(id, canvas_id, canvas, _, _)| PanicTargetMeta {
            id: *id,
            has_canvas: canvas.is_some(),
            canvas_id: canvas_id.clone(),
        })
        .collect();
    let plan = resolve_panic_dispatch(&metas, active_island.as_ref());
    let (panic_info, log_header) = match chained {
        #[cfg(not(rune_strip_panics))]
        Some((info, _)) => (
            web_math::panic::WebPanicInfo::from_hook_info(info, phase, plan.island.clone()),
            info.to_string(),
        ),
        _ => (
            web_math::panic::WebPanicInfo {
                message: String::from("panic (details stripped)"),
                location: None,
                phase,
                island: plan.island.clone(),
            },
            String::from("rune panicked (details stripped)"),
        ),
    };

    // Always report the panic and JS stack trace to `console.error`.
    log_panic_message_to_console(log_header);

    for (_, _, _, shared, _) in &targets {
        shared.quitting.store(true, Ordering::Release);
    }
    let runnings: Vec<_> = targets
        .iter()
        .map(|(_, _, _, _, running)| running.clone())
        .collect();

    for effect in effects {
        match effect {
            PanicTeardownEffect::RunCleanupHooks => {
                // Detach every live Rune and winit observer/listener/timer BEFORE dispatching
                // `runepanic` so even a host listener that synchronously calls `releaseInstance()`
                // cannot race Rust observer teardown or leave callbacks firing into released Wasm.
                disconnect_all_observers_and_listeners();
            }
            PanicTeardownEffect::MarkAndDispatch => {
                let console_msg = panic_info.console_message();
                let mut event_canvas: Option<web_sys::HtmlCanvasElement> = None;
                for (id, _, canvas, shared, _) in &targets {
                    shared.try_set_window_error(Some(console_msg.clone()));
                    if let Some(c) = canvas {
                        c.set_attribute(
                            web_math::panic::PANIC_DOM_ATTR,
                            web_math::panic::PANIC_DOM_ATTR_VALUE,
                        )
                        .ok();
                        if plan.target_id == Some(*id) {
                            c.set_attribute(
                                web_math::panic::PANIC_SOURCE_DOM_ATTR,
                                web_math::panic::PANIC_DOM_ATTR_VALUE,
                            )
                            .ok();
                            event_canvas = Some(c.clone());
                        }
                    }
                }

                health::dispatch_panic(
                    event_canvas.as_ref(),
                    &panic_info.message,
                    panic_info.location.as_deref(),
                    panic_info.phase.as_str(),
                    plan.island.as_deref(),
                    plan.mark_document,
                );
            }
            PanicTeardownEffect::InvokeChainedHook => {
                if let Some((info, prev)) = chained {
                    prev(info);
                }
            }
            PanicTeardownEffect::InvokeAppOnPanicAndDrop => {
                for weak_running in &runnings {
                    let Some(rc) = weak_running.upgrade() else {
                        continue;
                    };
                    let Ok(mut slot) = rc.try_borrow_mut() else {
                        continue;
                    };
                    if let Some(r) = slot.as_mut() {
                        let clock = r.app.rt().now_clock();
                        let report = panic_info.into_report(clock);
                        r.app.try_invoke_on_panic(&report);
                    }
                    if let Some(r) = slot.take() {
                        r.panic_teardown();
                    }
                }
            }
        }
    }
}
