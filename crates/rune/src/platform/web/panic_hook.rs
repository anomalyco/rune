//! Web (`wasm32`) panic hook: chains cleanly with any previously installed panic hook, logs panics
//! (with JS stack traces) to `console.error`, latches the web host dead so no further frames run,
//! marks active canvases with `data-rune-panicked="true"`, dispatches a bubbling, cancelable
//! `runepanic` DOM `CustomEvent` (`detail: { message, location, phase }`), and invokes any
//! reachable `App::on_panic` callback before wasm aborts.

use std::cell::{Cell, RefCell};
use std::panic::PanicHookInfo;
use std::rc::Weak;
use std::sync::{Arc, Once, atomic::Ordering};

use crate::app::SharedCore;

use super::{Running, health, web_math};

struct PanicTarget {
    id: u64,
    primary: bool,
    canvas: Option<web_sys::HtmlCanvasElement>,
    shared: Arc<SharedCore>,
    running: Weak<RefCell<Option<Running>>>,
}

#[derive(Default)]
struct PanicRegistry {
    next_id: u64,
    targets: Vec<PanicTarget>,
}

thread_local! {
    static GATE: web_math::panic::PanicGate = const { web_math::panic::PanicGate::new() };
    static PHASE: Cell<crate::PanicPhase> = const { Cell::new(crate::PanicPhase::Update) };
    static REGISTRY: RefCell<PanicRegistry> = RefCell::default();
}

/// RAII registration handle removing a web host or island canvas from [`REGISTRY`] on clean drop.
pub(super) struct TargetGuard(u64);

impl Drop for TargetGuard {
    fn drop(&mut self) {
        let id = self.0;
        REGISTRY.try_with(|reg| {
            if let Ok(mut reg) = reg.try_borrow_mut() {
                reg.targets.retain(|target| target.id != id);
            }
        }).ok();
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

/// Clears [`GATE`]'s active-hook flag when [`handle_panic`] exits.
struct ActiveHookGuard;

impl Drop for ActiveHookGuard {
    fn drop(&mut self) {
        GATE.with(web_math::panic::PanicGate::leave);
    }
}

/// Installs Rune's web panic hook once per module, chaining any hook previously installed via
/// `std::panic::set_hook`.
pub(super) fn install() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            handle_panic(info, prev.as_ref());
        }));
    });
}

/// Whether the web host has already latched a panic and should stop scheduling frames or running
/// callbacks.
pub(super) fn is_panicked() -> bool {
    GATE.with(web_math::panic::PanicGate::is_panicked)
}

/// Temporarily sets the active [`crate::PanicPhase`] for the current scope.
pub(super) fn enter_phase(phase: crate::PanicPhase) -> PhaseGuard {
    let prev = PHASE.with(|slot| slot.replace(phase));
    PhaseGuard(prev)
}

/// Registers a primary web app or mounted island so the panic hook can mark its canvas
/// (`data-rune-panicked="true"`), dispatch `runepanic`, stop scheduling, and invoke `App::on_panic`.
pub(super) fn register_target(
    primary: bool,
    canvas: Option<web_sys::HtmlCanvasElement>,
    shared: Arc<SharedCore>,
    running: Weak<RefCell<Option<Running>>>,
) -> TargetGuard {
    let id = REGISTRY.with(|reg| {
        let mut reg = reg.borrow_mut();
        let id = reg.next_id.wrapping_add(1).max(1);
        reg.next_id = id;
        reg.targets.push(PanicTarget { id, primary, canvas, shared, running });
        id
    });
    TargetGuard(id)
}

/// Updates the `<canvas>` attached to a previously registered target once `resumed` creates it.
pub(super) fn set_target_canvas(guard: &TargetGuard, canvas: Option<web_sys::HtmlCanvasElement>) {
    let id = guard.0;
    REGISTRY.with(|reg| {
        if let Ok(mut reg) = reg.try_borrow_mut()
            && let Some(target) = reg.targets.iter_mut().find(|t| t.id == id)
        {
            target.canvas = canvas;
        }
    });
}

fn handle_panic(
    info: &PanicHookInfo<'_>,
    prev: &(dyn Fn(&PanicHookInfo<'_>) + Sync + Send),
) {
    let status = GATE.with(web_math::panic::PanicGate::enter_status);
    if status == web_math::panic::PanicEnterStatus::Reentrant {
        return;
    }
    let _hook_guard = ActiveHookGuard;

    let phase = PHASE.with(Cell::get);
    let panic_info = web_math::panic::WebPanicInfo::from_hook_info(info, phase);

    // Always report the panic and JS stack trace to `console.error`.
    console_error_panic_hook::hook(info);

    let runnings = if status == web_math::panic::PanicEnterStatus::First {
        let console_msg = panic_info.console_message();
        let targets = REGISTRY.with(|reg| {
            let Ok(reg) = reg.try_borrow() else {
                return Vec::new();
            };
            reg.targets
                .iter()
                .map(|t| (t.primary, t.canvas.clone(), t.shared.clone(), t.running.clone()))
                .collect::<Vec<_>>()
        });

        let mut event_canvas: Option<web_sys::HtmlCanvasElement> = None;
        for (primary, canvas, shared, _) in &targets {
            shared.quitting.store(true, Ordering::Release);
            shared.try_set_window_error(Some(console_msg.clone()));
            if let Some(c) = canvas {
                c.set_attribute(
                    web_math::panic::PANIC_DOM_ATTR,
                    web_math::panic::PANIC_DOM_ATTR_VALUE,
                )
                .ok();
                if *primary || event_canvas.is_none() {
                    event_canvas = Some(c.clone());
                }
            }
        }

        health::dispatch_panic(
            event_canvas.as_ref(),
            &panic_info.message,
            panic_info.location.as_deref(),
            panic_info.phase.as_str(),
        );

        targets.into_iter().map(|(_, _, _, running)| running).collect::<Vec<_>>()
    } else {
        Vec::new()
    };

    // Invoke the chained previous panic hook before `App::on_panic` so browser console errors,
    // `data-rune-panicked`, `runepanic`, and any prior hook have all fired even if `App::on_panic`
    // triggers a nested borrow panic (for example in `APP_DRAG` or app code) and aborts wasm.
    prev(info);

    for weak_running in &runnings {
        let Some(rc) = weak_running.upgrade() else {
            continue;
        };
        let Ok(mut slot) = rc.try_borrow_mut() else {
            continue;
        };
        let Some(r) = slot.as_mut() else {
            continue;
        };
        let clock = r.app.rt().now_clock();
        let report = panic_info.into_report(clock);
        r.app.try_invoke_on_panic(&report);
    }
}
