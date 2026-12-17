//! Lazy `OnceLock` dispatch table for native overlay queuing and event-loop host connection
//! (`OverlaySpec::new`, `App::overlay`, `AppHandle::overlay`, `OverlayHost::new` / `from_shared`,
//! `make_pending_overlay`).
//!
//! When an application never constructs or queues an overlay, Thin LTO folds `OVERLAY_HOOK.get()`
//! to `None` and dead-strips `AnyHost::has_pending_overlays`, `AnyHost::take_pending_overlays`,
//! and `Windows` overlay connection / batch-draining paths automatically with zero feature-flag
//! friction.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use winit::event_loop::{ActiveEventLoop, EventLoopProxy};

use crate::app::SharedCore;
use crate::overlay::{OverlayDefaults, PendingOverlay};
use crate::render::Gpu;
use crate::runtime::hooks::HookSlot;
use crate::window::{AnyHost, WakeEvent, WakeGate};

#[path = "../window/host/events/shell_presenters.rs"]
#[doc(hidden)] pub mod shell_presenters;

/// Dispatch table for pending overlay draining and event-loop overlay connection.
#[allow(clippy::type_complexity)]
#[doc(hidden)] pub struct OverlayHooks {
    #[doc(hidden)] pub has_pending_overlays: fn(&SharedCore) -> bool,
    #[doc(hidden)] pub take_pending_overlays:
        fn(&SharedCore, &OverlayDefaults) -> Vec<Box<dyn PendingOverlay>>,
    #[doc(hidden)] pub connect_overlay_batch: fn(
        Vec<Box<dyn PendingOverlay>>,
        &mut Vec<Option<Box<dyn AnyHost>>>,
        &mut Vec<usize>,
        &EventLoopProxy<WakeEvent>,
        &Rc<RefCell<Weak<Gpu>>>,
        &mut dyn FnMut(&ActiveEventLoop),
        bool,
        &ActiveEventLoop,
    ),
}

static OVERLAY_HOOK: HookSlot<OverlayHooks> = HookSlot::new();

fn has_pending_overlays_impl(shared: &SharedCore) -> bool {
    shared.has_overlays()
}

fn take_pending_overlays_impl(
    shared: &SharedCore,
    defaults: &OverlayDefaults,
) -> Vec<Box<dyn PendingOverlay>> {
    shared
        .take_overlays()
        .into_iter()
        .filter_map(|build| build(defaults))
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn connect_overlay_batch_impl(
    overlays: Vec<Box<dyn PendingOverlay>>,
    hosts: &mut Vec<Option<Box<dyn AnyHost>>>,
    free_overlay_slots: &mut Vec<usize>,
    proxy: &EventLoopProxy<WakeEvent>,
    gpu: &Rc<RefCell<Weak<Gpu>>>,
    poll_session_lock: &mut dyn FnMut(&ActiveEventLoop),
    inspect_active: bool,
    event_loop: &ActiveEventLoop,
) {
    for mut overlay in overlays {
        let reused = free_overlay_slots.pop();
        let slot = reused.unwrap_or(hosts.len());
        let proxy = proxy.clone();
        let frame_proxy = proxy.clone();
        #[cfg(target_os = "windows")]
        let ticket_proxy = proxy.clone();
        let app_woken = WakeGate::new();
        let wake = app_woken.waker(move || proxy.send_event(WakeEvent::App(slot)).is_ok());
        overlay.set_virtual_file_dialogs(shell_presenters::virtual_file_dialogs_for(
            crate::runtime::tooling_hooks::dev_tooling_enabled(),
            inspect_active,
        ));
        overlay.set_app_wake_gate(app_woken);
        #[cfg(target_os = "windows")]
        overlay.set_slot_wake_ticketed(Arc::new(move |ticket| {
            ticket_proxy
                .send_event(WakeEvent::FrameSlot(slot, ticket))
                .ok();
        }));
        overlay.connect(
            wake,
            Arc::new(move || {
                frame_proxy.send_event(WakeEvent::DisplayTick(slot)).ok();
            }),
            Arc::new(|| {}),
            gpu.clone(),
        );
        if hosts
            .iter()
            .flatten()
            .any(|host| host.has_active_file_dialog())
        {
            overlay.sync_file_dialog_suspension(event_loop, true);
        }
        if overlay.prepare_session_lock_app_wake() {
            poll_session_lock(event_loop);
        }
        overlay.resumed(event_loop);
        if let Some(slot) = reused {
            hosts[slot] = Some(overlay);
        } else {
            hosts.push(Some(overlay));
        }
    }
}

/// Registers the native overlay lifecycle hooks on first overlay spec or host construction.
#[inline]
#[doc(hidden)] pub fn register_overlay() {
    if OVERLAY_HOOK.get().is_some() {
        return;
    }
    register_overlay_cold();
}

#[cold]
#[inline(never)]
fn register_overlay_cold() {
    rune_core::render_used::mark_layer_isolation();
    OVERLAY_HOOK.register(OverlayHooks {
        has_pending_overlays: has_pending_overlays_impl,
        take_pending_overlays: take_pending_overlays_impl,
        connect_overlay_batch: connect_overlay_batch_impl,
    });
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline(always)]
#[doc(hidden)] pub fn overlay() -> Option<&'static OverlayHooks> {
    OVERLAY_HOOK.get()
}

/// Returns whether any overlay entrypoint has registered the overlay lifecycle hooks.
#[inline(always)]
#[doc(hidden)] pub fn overlay_registered() -> bool {
    OVERLAY_HOOK.get().is_some()
}

/// Returns whether `shared` currently holds queued `AppHandle::overlay` builders.
#[inline]
#[doc(hidden)] pub fn has_pending_overlays(shared: &SharedCore) -> bool {
    let Some(h) = OVERLAY_HOOK.get() else {
        #[cfg(debug_assertions)]
        if shared.has_overlays() {
            // A background `AppHandle::overlay` may have registered the hook and pushed a builder
            // concurrently after our first `get()` read; re-check before asserting.
            if let Some(h) = OVERLAY_HOOK.get() {
                return (h.has_pending_overlays)(shared);
            }
            debug_assert!(
                false,
                "pending overlays queued without OVERLAY_HOOK registered"
            );
        }
        return false;
    };
    (h.has_pending_overlays)(shared)
}

/// Drains and constructs pending overlays queued on `shared` using `defaults`.
#[inline]
#[doc(hidden)] pub fn take_pending_overlays(
    shared: &SharedCore,
    defaults: &OverlayDefaults,
) -> Vec<Box<dyn PendingOverlay>> {
    let Some(h) = OVERLAY_HOOK.get() else {
        #[cfg(debug_assertions)]
        if shared.has_overlays() {
            if let Some(h) = OVERLAY_HOOK.get() {
                return (h.take_pending_overlays)(shared, defaults);
            }
            debug_assert!(
                false,
                "take_pending_overlays dispatched without OVERLAY_HOOK registered"
            );
        }
        return Vec::new();
    };
    (h.take_pending_overlays)(shared, defaults)
}

/// Connects a batch of pending overlays onto the shared desktop event loop.
#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn connect_overlay_batch(
    overlays: Vec<Box<dyn PendingOverlay>>,
    hosts: &mut Vec<Option<Box<dyn AnyHost>>>,
    free_overlay_slots: &mut Vec<usize>,
    proxy: &EventLoopProxy<WakeEvent>,
    gpu: &Rc<RefCell<Weak<Gpu>>>,
    poll_session_lock: &mut dyn FnMut(&ActiveEventLoop),
    inspect_active: bool,
    event_loop: &ActiveEventLoop,
) {
    let Some(h) = OVERLAY_HOOK.get() else {
        #[cfg(debug_assertions)]
        if !overlays.is_empty() {
            if let Some(h) = OVERLAY_HOOK.get() {
                (h.connect_overlay_batch)(
                    overlays,
                    hosts,
                    free_overlay_slots,
                    proxy,
                    gpu,
                    poll_session_lock,
                    inspect_active,
                    event_loop,
                );
                return;
            }
            debug_assert!(
                false,
                "connect_overlay_batch dispatched with overlays without OVERLAY_HOOK registered"
            );
        }
        return;
    };
    (h.connect_overlay_batch)(
        overlays,
        hosts,
        free_overlay_slots,
        proxy,
        gpu,
        poll_session_lock,
        inspect_active,
        event_loop,
    );
}
