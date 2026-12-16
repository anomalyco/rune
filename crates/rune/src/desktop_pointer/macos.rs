//! macOS desktop pointer observation via non-consuming `NSEvent` global + local mouse monitors.

use std::cell::{Cell, RefCell};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;

use rune_objc::app_kit::{NSEvent, NSEventMask, NSEventType};
use rune_objc::foundation::NSThread;

use crate::PointerButton;
use crate::platform::macos::{MouseMonitors, primary_screen_height, run_later};

use super::{DesktopPointerError, DesktopPointerEvent, DesktopPointerKind, SampleSink};

/// Opaque generation handle for a main-thread-owned macOS `MouseMonitors` pair.
///
/// The underlying Objective-C monitor tokens never leave the main thread; cross-thread teardown
/// marshals removal onto the main run loop via `platform::macos::run_later`, while `shutdown()`
/// flushes and removes all live or deferred monitors synchronously on the main thread.
pub(crate) struct MacMonitorHandle {
    generation: u64,
}

struct PendingInstall {
    generation: u64,
    on_sample: SampleSink,
    reply: SyncSender<Result<MacMonitorHandle, DesktopPointerError>>,
}

static WANTED_GENERATION: AtomicU64 = AtomicU64::new(0);
static PENDING_INSTALL: Mutex<Option<PendingInstall>> = Mutex::new(None);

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
    match ev.event_type() {
        NSEventType::MouseMoved
        | NSEventType::LeftMouseDragged
        | NSEventType::RightMouseDragged
        | NSEventType::OtherMouseDragged => Some(DesktopPointerKind::Move),
        NSEventType::LeftMouseDown => Some(DesktopPointerKind::Down(PointerButton::Primary)),
        NSEventType::LeftMouseUp => Some(DesktopPointerKind::Up(PointerButton::Primary)),
        NSEventType::RightMouseDown => Some(DesktopPointerKind::Down(PointerButton::Secondary)),
        NSEventType::RightMouseUp => Some(DesktopPointerKind::Up(PointerButton::Secondary)),
        NSEventType::OtherMouseDown => {
            Some(DesktopPointerKind::Down(super::macos_button(ev.button_number())))
        }
        NSEventType::OtherMouseUp => {
            Some(DesktopPointerKind::Up(super::macos_button(ev.button_number())))
        }
        _ => None,
    }
}

#[allow(unsafe_code)]
fn event_screen_point(ev: &NSEvent) -> Option<(f32, f32)> {
    // TODO(rune-objc): call `primary_screen_height()` directly once `platform::macos::geometry` migrates.
    // SAFETY: Caller verified execution on the main thread via `NSThread::is_main_thread()`.
    let mtm = unsafe { objc2::MainThreadMarker::new_unchecked() };
    let primary_h = primary_screen_height(mtm)?;
    let pt = ev.window().map_or_else(
        || ev.location_in_window(),
        |w| w.convert_point_to_screen(ev.location_in_window()),
    );
    Some(super::flip_appkit_y(pt.x, pt.y, primary_h))
}

fn handle_ns_event(ev: &NSEvent, on_sample: &SampleSink) {
    if !NSThread::is_main_thread() {
        return;
    }
    let Some(kind) = event_kind(ev) else { return };
    let Some((x, y)) = event_screen_point(ev) else { return };
    let _guard = InCallbackGuard::enter();
    on_sample(DesktopPointerEvent { x, y, kind });
}

#[allow(unsafe_code)]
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
    // TODO(rune-objc): pass `pointer_mask()` directly once `platform::macos::MouseMonitors` migrates.
    let mask = objc2_app_kit::NSEventMask(pointer_mask().bits());
    let monitors = MouseMonitors::install(
        mask,
        move |ev| {
            // SAFETY: `objc2_app_kit::NSEvent` and `rune_objc::app_kit::NSEvent` are both align-1
            // ZST `#[repr(C)]` wrappers over `objc_object`; `ev` is a live borrowed `+0` event.
            let ev = unsafe { &*std::ptr::from_ref(ev).cast::<NSEvent>() };
            handle_ns_event(ev, &global_sink);
        },
        move |ev| {
            // SAFETY: `objc2_app_kit::NSEvent` and `rune_objc::app_kit::NSEvent` are both align-1
            // ZST `#[repr(C)]` wrappers over `objc_object`; `ev` is a live borrowed `+0` event.
            let ev = unsafe { &*std::ptr::from_ref(ev).cast::<NSEvent>() };
            handle_ns_event(ev, &local_sink);
        },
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

fn remove_all_on_main() {
    let removed = MONITORS.with(|slot| slot.borrow_mut().take());
    drop(removed);
}

pub(crate) fn is_main_thread() -> bool {
    NSThread::is_main_thread()
}

/// Drives any pending off-thread install directly on the AppKit main thread.
pub(crate) fn drive_pending_on_main() -> bool {
    if !NSThread::is_main_thread() {
        return false;
    }
    let job = crate::sync::lock_unpoisoned(&PENDING_INSTALL).take();
    if let Some(job) = job {
        let res = install_on_main(job.generation, job.on_sample);
        job.reply.send(res).ok();
        true
    } else {
        false
    }
}

pub(crate) fn start(
    generation: u64,
    on_sample: SampleSink,
) -> Result<MacMonitorHandle, DesktopPointerError> {
    if NSThread::is_main_thread() {
        WANTED_GENERATION.store(generation, Ordering::Release);
        return install_on_main(generation, on_sample);
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    {
        let mut slot = crate::sync::lock_unpoisoned(&PENDING_INSTALL);
        if !super::global_is_running() {
            return Err(DesktopPointerError::NotRunning);
        }
        WANTED_GENERATION.store(generation, Ordering::Release);
        *slot = Some(PendingInstall { generation, on_sample, reply: tx });
    }
    run_later("desktop pointer monitor install", || {
        drive_pending_on_main();
    });
    rx.recv().unwrap_or(Err(DesktopPointerError::NotRunning))
}

pub(crate) fn stop(handle: MacMonitorHandle) {
    let generation = handle.generation;
    WANTED_GENERATION
        .compare_exchange(generation, 0, Ordering::AcqRel, Ordering::Acquire)
        .ok();
    if NSThread::is_main_thread() && !IN_CALLBACK.with(Cell::get) {
        remove_on_main(generation);
    } else {
        run_later("desktop pointer monitor removal", move || remove_on_main(generation));
    }
}

/// Cancels any pending off-thread install and synchronously removes all live or deferred
/// `NSEvent` monitors on the main thread before `App::on_display_close`.
pub(crate) fn shutdown() {
    let cancelled = {
        let mut slot = crate::sync::lock_unpoisoned(&PENDING_INSTALL);
        WANTED_GENERATION.store(0, Ordering::Release);
        slot.take()
    };
    if let Some(job) = cancelled {
        job.reply.send(Err(DesktopPointerError::NotRunning)).ok();
    }
    if NSThread::is_main_thread() {
        remove_all_on_main();
    } else {
        run_later("desktop pointer monitor shutdown", remove_all_on_main);
    }
}