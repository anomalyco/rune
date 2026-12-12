//! macOS desktop pointer observation via non-consuming `NSEvent` global + local mouse monitors.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering};

use objc2::MainThreadMarker;
use objc2_app_kit::{NSEvent, NSEventMask, NSEventType};

use crate::PointerButton;
use crate::platform::macos::{MouseMonitors, primary_screen_height, run_later};

use super::{DesktopPointerError, DesktopPointerEvent, DesktopPointerKind, SampleSink};

/// Opaque generation handle for a main-thread-owned macOS `MouseMonitors` pair.
///
/// The underlying Objective-C monitor tokens never leave the main thread; cross-thread teardown
/// marshals removal onto the main run loop via `platform::macos::run_later`.
pub(crate) struct MacMonitorHandle {
    generation: u64,
}

static WANTED_GENERATION: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static MONITORS: RefCell<Option<(u64, MouseMonitors)>> = const { RefCell::new(None) };
    static IN_CALLBACK: Cell<bool> = const { Cell::new(false) };
}

struct InCallbackGuard(bool);

impl InCallbackGuard {
    fn enter() -> Self {
        let prev = IN_CALLBACK.with(|c| c.replace(true));
        Self(prev)
    }
}

impl Drop for InCallbackGuard {
    fn drop(&mut self) {
        IN_CALLBACK.with(|c| c.set(self.0));
    }
}

fn pointer_mask() -> NSEventMask {
    NSEventMask::MouseMoved
        | NSEventMask::LeftMouseDragged
        | NSEventMask::RightMouseDragged
        | NSEventMask::OtherMouseDragged
        | NSEventMask::LeftMouseDown
        | NSEventMask::LeftMouseUp
        | NSEventMask::RightMouseDown
        | NSEventMask::RightMouseUp
        | NSEventMask::OtherMouseDown
        | NSEventMask::OtherMouseUp
}

fn event_kind(ev: &NSEvent) -> Option<DesktopPointerKind> {
    match ev.r#type() {
        NSEventType::MouseMoved
        | NSEventType::LeftMouseDragged
        | NSEventType::RightMouseDragged
        | NSEventType::OtherMouseDragged => Some(DesktopPointerKind::Move),
        NSEventType::LeftMouseDown => Some(DesktopPointerKind::Down(PointerButton::Primary)),
        NSEventType::LeftMouseUp => Some(DesktopPointerKind::Up(PointerButton::Primary)),
        NSEventType::RightMouseDown => Some(DesktopPointerKind::Down(PointerButton::Secondary)),
        NSEventType::RightMouseUp => Some(DesktopPointerKind::Up(PointerButton::Secondary)),
        NSEventType::OtherMouseDown => {
            Some(DesktopPointerKind::Down(super::macos_button(ev.buttonNumber())))
        }
        NSEventType::OtherMouseUp => {
            Some(DesktopPointerKind::Up(super::macos_button(ev.buttonNumber())))
        }
        _ => None,
    }
}

fn event_screen_point(ev: &NSEvent, mtm: MainThreadMarker) -> Option<(f32, f32)> {
    let primary_h = primary_screen_height(mtm)?;
    let pt = ev.window(mtm).map_or_else(
        || ev.locationInWindow(),
        |w| w.convertPointToScreen(ev.locationInWindow()),
    );
    Some(super::flip_appkit_y(pt.x, pt.y, primary_h))
}

fn handle_ns_event(ev: &NSEvent, on_sample: &SampleSink) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(kind) = event_kind(ev) else { return };
    let Some((x, y)) = event_screen_point(ev, mtm) else { return };
    let _guard = InCallbackGuard::enter();
    on_sample(DesktopPointerEvent { x, y, kind });
}

fn install_on_main(
    generation: u64,
    on_sample: SampleSink,
) -> Result<MacMonitorHandle, DesktopPointerError> {
    if !super::global_is_running() {
        return Err(DesktopPointerError::NotRunning);
    }
    if WANTED_GENERATION.load(Ordering::Acquire) != generation {
        return Ok(MacMonitorHandle { generation });
    }
    let global_sink = on_sample.clone();
    let local_sink = on_sample;
    let monitors = MouseMonitors::install(
        pointer_mask(),
        move |ev| handle_ns_event(ev, &global_sink),
        move |ev| handle_ns_event(ev, &local_sink),
    );
    if !monitors.both_installed() {
        drop(monitors);
        return Err(DesktopPointerError::Backend(
            "NSEvent mouse monitor installation returned nil".into(),
        ));
    }
    MONITORS.with(|slot| *slot.borrow_mut() = Some((generation, monitors)));
    Ok(MacMonitorHandle { generation })
}

fn remove_on_main(generation: u64) {
    let removed = MONITORS.with(|slot| {
        let mut borrow = slot.borrow_mut();
        if borrow.as_ref().is_some_and(|(g, _)| *g == generation) {
            borrow.take()
        } else {
            None
        }
    });
    drop(removed);
}

pub(crate) fn start(
    generation: u64,
    on_sample: SampleSink,
) -> Result<MacMonitorHandle, DesktopPointerError> {
    WANTED_GENERATION.store(generation, Ordering::Release);
    if MainThreadMarker::new().is_some() {
        install_on_main(generation, on_sample)
    } else {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        run_later("desktop pointer monitor install", move || {
            let _ = tx.send(install_on_main(generation, on_sample));
        });
        rx.recv().unwrap_or(Err(DesktopPointerError::NotRunning))
    }
}

pub(crate) fn stop(handle: MacMonitorHandle) {
    let generation = handle.generation;
    let _ = WANTED_GENERATION.compare_exchange(generation, 0, Ordering::AcqRel, Ordering::Acquire);
    if MainThreadMarker::new().is_some() && !IN_CALLBACK.with(Cell::get) {
        remove_on_main(generation);
    } else {
        run_later("desktop pointer monitor removal", move || remove_on_main(generation));
    }
}