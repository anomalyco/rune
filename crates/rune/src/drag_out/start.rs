//! Starting an OS drag from a window's or an overlay's pointer move.

use super::{DragImage, DragItem, DragOutStart};

/// Where a drag without its own image takes a picture of what it drags: the surface's last frame.
pub(crate) struct SnapshotSource<'a> {
    pub(crate) gpu: &'a crate::render::Gpu,
    pub(crate) renderer: &'a crate::render::Renderer,
    /// The drawable's physical size.
    pub(crate) size: (u32, u32),
    pub(crate) scale: f32,
}

#[allow(clippy::type_complexity)]
struct DragOutHooks {
    capture_and_notify:
        fn(&DragItem, [f32; 4], [f32; 4], Option<SnapshotSource<'_>>) -> Option<DragImage>,
    begin_from: fn(
        &winit::window::Window,
        &crate::runtime::RuntimeCore,
        DragOutStart,
        Option<SnapshotSource<'_>>,
        std::sync::Arc<dyn Fn() + Send + Sync>,
    ),
    #[cfg(target_os = "macos")]
    consume_macos_escape: fn(bool, bool) -> bool,
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    x11_pump: fn(),
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    x11_shutdown: fn(),
}

static DRAG_OUT_HOOK: crate::runtime::hooks::HookSlot<DragOutHooks> =
    crate::runtime::hooks::HookSlot::new();

#[cfg_attr(not(any(feature = "text-edit", test)), allow(dead_code))]
#[inline]
pub(super) fn register_drag_out() {
    if DRAG_OUT_HOOK.get().is_some() {
        return;
    }
    register_drag_out_cold();
}

#[cold]
#[inline(never)]
fn register_drag_out_cold() {
    DRAG_OUT_HOOK.register(DragOutHooks {
        capture_and_notify: capture_and_notify_impl,
        begin_from: begin_from_impl,
        #[cfg(target_os = "macos")]
        consume_macos_escape: rune_transfer::drag_out::macos::consume_escape,
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        x11_pump: crate::platform::x11::drag_source::pump,
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        x11_shutdown: crate::platform::x11::drag_source::shutdown,
    });
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    crate::platform::wayland::drag_source::file_transfer::schedule_initial_check();
}

/// Schedules the delayed Wayland Documents portal probe once drag-out has been latched on Linux
/// builds with `dbus` (including builds without `x11`, where `pump_x11` is not called before the
/// first drag).
#[cfg(all(target_os = "linux", feature = "dbus"))]
#[inline(always)]
pub(crate) fn ensure_portal_probe() {
    if DRAG_OUT_HOOK.get().is_none() && crate::el::used::drag_out_used() {
        register_drag_out_cold();
    }
}

#[inline(always)]
fn drag_out_hooks() -> Option<&'static DragOutHooks> {
    if let Some(h) = DRAG_OUT_HOOK.get() {
        return Some(h);
    }
    if crate::el::used::drag_out_used() {
        register_drag_out_cold();
        return DRAG_OUT_HOOK.get();
    }
    None
}

#[cfg(test)]
pub(super) fn drag_out_hook_registered() -> bool {
    DRAG_OUT_HOOK.get().is_some() || crate::el::used::drag_out_used()
}

/// Consumes a macOS Escape press/release belonging to an active OS drag-out session.
/// No-op returning `false` when no drag-out entrypoint was registered.
#[cfg(target_os = "macos")]
#[inline]
pub(crate) fn consume_macos_escape(pressed: bool, repeat: bool) -> bool {
    drag_out_hooks().is_some_and(|h| (h.consume_macos_escape)(pressed, repeat))
}

/// Pumps any active X11 XDND drag-out source session; no-op when drag-out is unregistered.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[inline]
pub(crate) fn pump_x11() {
    if let Some(h) = drag_out_hooks() {
        (h.x11_pump)();
    }
}

/// Tears down any X11 XDND drag-out source helper on event-loop exit; no-op when unregistered.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[inline]
pub(crate) fn shutdown_x11() {
    if let Some(h) = drag_out_hooks() {
        (h.x11_shutdown)();
    }
}

/// Captures an element snapshot from `source` when `item` carries no custom image, then notifies
/// [`DragItem::on_image`] with whichever picture the drag will show.
pub(crate) fn capture_and_notify(
    item: &DragItem,
    clear: [f32; 4],
    rect: [f32; 4],
    source: Option<SnapshotSource<'_>>,
) -> Option<DragImage> {
    let Some(h) = drag_out_hooks() else {
        debug_assert!(false, "drag_out::capture_and_notify dispatched without drag-out hook registered");
        return None;
    };
    (h.capture_and_notify)(item, clear, rect, source)
}

fn capture_and_notify_impl(
    item: &DragItem,
    clear: [f32; 4],
    rect: [f32; 4],
    source: Option<SnapshotSource<'_>>,
) -> Option<DragImage> {
    let image = source.filter(|_| item.drag_image().is_none()).and_then(|s| {
        super::snapshot(s.gpu, s.renderer, s.size, s.scale, clear, rect)
    });
    item.image_shown(image.as_ref());
    image
}

/// Starts the OS drag `start` armed on `window`: pictures what it drags from `source` unless the
/// item brings its own image, and when the drag ends queues its outcome for the runtime
/// (`drag_end_sink`) and calls `wake` so the host runs it.
pub(crate) fn begin_from(
    window: &winit::window::Window,
    rt: &crate::runtime::RuntimeCore,
    start: DragOutStart,
    source: Option<SnapshotSource<'_>>,
    wake: impl Fn() + Send + Sync + 'static,
) {
    let Some(h) = drag_out_hooks() else {
        debug_assert!(false, "drag_out::begin_from dispatched without drag-out hook registered");
        let sink = rt.drag_end_sink();
        sink.borrow_mut().push((start.path, super::DragOutcome::Cancelled));
        wake();
        return;
    };
    (h.begin_from)(window, rt, start, source, std::sync::Arc::new(wake));
}

fn begin_from_impl(
    window: &winit::window::Window,
    rt: &crate::runtime::RuntimeCore,
    start: DragOutStart,
    source: Option<SnapshotSource<'_>>,
    wake: std::sync::Arc<dyn Fn() + Send + Sync>,
) {
    let mut image = capture_and_notify(&start.item, rt.clear_color(), start.rect, source);
    if let Some(img) = image.as_mut() {
        img.align_snapshot_to_bounds(start.rect, start.bounds, start.press);
    }
    let (sink, path) = (rt.drag_end_sink(), start.path.clone());
    let wake_done = wake.clone();
    super::begin(window, start, image, wake, Box::new(move |outcome| {
        sink.borrow_mut().push((path, outcome));
        wake_done();
    }));
}
