//! Host drag-out dispatch over `rune_transfer::drag_out`: captures offscreen GPU snapshots and
//! starts OS drag sessions from host windows (`winit`, Win32 `HWND`, AppKit `NSView`, X11 XDND,
//! and Wayland `wl_data_device`).

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use std::sync::Arc;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
mod snapshot;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
mod start;

#[cfg(all(test, target_os = "windows"))]
pub(crate) use rune_transfer::drag_out::populate_data_object;
#[cfg(target_os = "windows")]
pub(crate) use rune_transfer::drag_out::windows_promise;
pub use rune_transfer::drag_out::{
    DRAG_THRESHOLD, DragImage, DragItem, DragOperation, DragOperations, DragOutcome,
    MAX_CUSTOM_DATA_BYTES, MAX_CUSTOM_DATA_ENTRIES, PromisedFile,
};
pub(crate) use rune_transfer::drag_out::{DragEnds, DragOutStart, encode_png, past_threshold};
#[cfg(not(target_arch = "wasm32"))]
#[allow(unused_imports)]
pub(crate) use rune_transfer::drag_out::{
    picture, promise, supported, supported_overlay, supported_overlay_backing,
};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) use snapshot::snapshot;
#[cfg(target_os = "macos")]
pub(crate) use start::consume_macos_escape;
#[cfg(all(target_os = "linux", feature = "dbus"))]
pub(crate) use start::ensure_portal_probe;
#[cfg(x11)]
pub(crate) use start::{pump_x11, shutdown_x11};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
pub(crate) use start::{SnapshotSource, begin_from, capture_and_notify};

/// Registers the OS drag-out host hooks on first `El::drag_out`, `Tx::handoff_drag_out`, or
/// `text_input` construction.
#[cfg_attr(not(any(feature = "text-edit", test)), allow(dead_code))]
#[inline]
pub(crate) fn register_drag_out() {
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    start::register_drag_out();
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn drag_out_hook_registered() -> bool {
    start::drag_out_hook_registered()
}

/// Starts the OS drag session for `start` from inside the pointer event that crossed the
/// threshold. `done` runs once with how it ended (also when it couldn't start: `Cancelled`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(
    not(any(
        target_os = "macos",
        target_os = "windows",
        all(unix, not(target_os = "ios"), not(target_os = "android"))
    )),
    allow(unused_variables)
)]
#[cfg_attr(target_os = "macos", allow(unsafe_code))]
pub(crate) fn begin(
    window: &winit::window::Window,
    start: DragOutStart,
    snapshot: Option<DragImage>,
    wake: Arc<dyn Fn() + Send + Sync>,
    done: Box<dyn FnOnce(DragOutcome)>,
) {
    #[cfg(not(x11))]
    let _ = &wake;
    #[cfg(target_os = "macos")]
    {
        let picture = picture(&start.item, snapshot);
        rune_transfer::drag_out::macos::begin_in(
            || {
                // TODO(rune-objc): drop bridge once platform/macos switches
                let view = crate::platform::macos::content_view(window)?;
                let raw =
                    objc2::rc::Retained::into_raw(view).cast::<rune_objc::app_kit::NSView>();
                // SAFETY: `view` transfers its owned `+1` retain count directly via `into_raw`
                // into `rune_objc::Retained::from_retained` with no extra retain or release.
                unsafe { rune_objc::Retained::from_retained(raw) }
            },
            start,
            picture,
            done,
        );
    }
    #[cfg(target_os = "windows")]
    {
        use winit::platform::windows::WindowExtWindows;
        let Some(hwnd) = crate::platform::win32::hwnd(window) else {
            return done(DragOutcome::Cancelled);
        };
        let picture = picture(&start.item, snapshot);
        rune_transfer::drag_out::windows::begin(
            hwnd as usize,
            window.scale_factor() as f32,
            start,
            picture,
            crate::platform::win32::drop_target::mute,
            |run| window.post_win32_deferred_action(run),
            done,
        );
    }
    #[cfg(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ))]
    {
        let picture = picture(&start.item, snapshot);
        #[cfg(x11)]
        if crate::platform::x11::window_ids(window).is_some() {
            crate::platform::x11::drag_source::begin_drag(window, start, picture, wake, done);
            return;
        }
        let scale = window.scale_factor() as f32;
        let offers = crate::platform::wayland::drag_source::mime::offers_from_item(&start.item);
        let actions_mask =
            crate::platform::wayland::drag_source::mime::dnd_action_mask(start.item.operations());
        let has_viewporter = crate::platform::wayland::drop::has_viewporter(window);
        let icon = picture.as_ref().and_then(|img| {
            crate::platform::wayland::drag_source::icon::prepare_icon_with_viewport(
                img,
                start.bounds,
                start.press,
                scale,
                has_viewporter,
            )
        });
        crate::platform::wayland::drop::begin_drag(
            window,
            start.item.drops_within_app(),
            offers,
            actions_mask,
            icon,
            done,
        );
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "windows",
        all(unix, not(target_os = "ios"), not(target_os = "android"))
    )))]
    done(DragOutcome::Cancelled);
}

#[cfg(test)]
mod tests;
