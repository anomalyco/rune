//! Starting an OS drag from a window's or an overlay's pointer move.

#[doc(hidden)] pub use crate::overlay::runtime_hooks::shell_presenters::SnapshotSource;
#[doc(hidden)] pub use crate::render::offscreen::{
    resolve_drag_image, resolve_drag_item_image, take_resolved_drag_image,
};

use super::{DragImage, DragItem, DragOutStart};

static DRAG_OUT_HOOK: crate::runtime::hooks::HookSlot<()> = crate::runtime::hooks::HookSlot::new();

#[cfg_attr(not(any(feature = "text-edit", test, feature = "test-hooks")), allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn register_drag_out() {
    if DRAG_OUT_HOOK.get().is_some() {
        return;
    }
    register_drag_out_cold();
}

#[cold]
#[inline(never)]
fn register_drag_out_cold() {
    crate::overlay::runtime_hooks::shell_presenters::register_drag_out_host(
        crate::overlay::runtime_hooks::shell_presenters::DragOutHostHooks {
            capture_and_notify: capture_and_notify_impl,
            begin_from: begin_from_impl,
            set_image: super::set_image,
            #[cfg(target_os = "macos")]
            consume_macos_escape: rune_transfer::drag_out::macos::consume_escape,
            #[cfg(all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android")),
                feature = "x11"
            ))]
            pump_x11: crate::platform::x11::drag_source::pump,
            #[cfg(all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android")),
                feature = "x11"
            ))]
            shutdown_x11: crate::platform::x11::drag_source::shutdown,
        },
    );
    DRAG_OUT_HOOK.register(());
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    crate::platform::wayland::drag_source::file_transfer::schedule_initial_check();
}

/// Schedules the delayed Wayland Documents portal probe once drag-out has been latched on Linux
/// builds with `dbus` (including builds without `x11`, where `pump_x11` is not called before the
/// first drag).
#[cfg(all(target_os = "linux", feature = "dbus"))]
#[inline(always)]
#[doc(hidden)] pub fn ensure_portal_probe() {
    if DRAG_OUT_HOOK.get().is_none() && crate::el::used::drag_out_used() {
        register_drag_out_cold();
    }
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn drag_out_hook_registered() -> bool {
    DRAG_OUT_HOOK.get().is_some() || crate::el::used::drag_out_used()
}

/// Captures an element snapshot from `source` when `item` carries no custom image, then notifies
/// [`DragItem::on_image`] with whichever picture the drag will show.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn capture_and_notify(
    item: &DragItem,
    clear: [f32; 4],
    rect: [f32; 4],
    source: Option<SnapshotSource<'_>>,
) -> Option<DragImage> {
    crate::overlay::runtime_hooks::shell_presenters::drag_out_capture_and_notify(
        item, clear, rect, source,
    )
}

fn capture_and_notify_impl(
    item: &DragItem,
    clear: [f32; 4],
    rect: [f32; 4],
    source: Option<SnapshotSource<'_>>,
) -> Option<DragImage> {
    let image = source.filter(|_| item.drag_image().is_none_or(DragImage::is_deferred)).and_then(|s| {
        super::snapshot(s.gpu, s.renderer, s.size, s.scale, clear, rect)
    });
    item.image_shown(image.as_ref());
    image
}

fn begin_from_impl(
    window: &winit::window::Window,
    rt: &crate::runtime::RuntimeCore,
    start: DragOutStart,
    source: Option<SnapshotSource<'_>>,
    wake: std::sync::Arc<dyn Fn() + Send + Sync>,
) {
    let mut image = capture_and_notify_impl(&start.item, rt.clear_color(), start.rect, source);
    if let Some(img) = image.as_mut() {
        img.align_snapshot_to_bounds(start.rect, start.bounds, start.press);
    }
    let (sink, path) = (rt.drag_end_sink(), start.path.clone());
    let (action_sink, action_path, wake_action) = (rt.drag_action_sink(), start.path.clone(), wake.clone());
    let on_action: rune_transfer::drag_out::OnDragAction = Box::new(move |op| {
        action_sink.borrow_mut().push((action_path.clone(), op));
        wake_action();
    });
    let wake_done = wake.clone();
    super::begin_with_action(window, start, image, wake, Some(on_action), Box::new(move |outcome| {
        sink.borrow_mut().push((path, outcome));
        wake_done();
    }));
}
