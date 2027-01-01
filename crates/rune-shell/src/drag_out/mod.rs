//! Host drag-out dispatch over `rune_transfer::drag_out`: captures offscreen GPU snapshots and
//! starts OS drag sessions from host windows (`winit`, Win32 `HWND`, AppKit `NSView`, X11 XDND,
//! and Wayland `wl_data_device`).

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use std::sync::Arc;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod snapshot;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod start;

#[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
#[doc(hidden)] pub use rune_transfer::drag_out::populate_data_object;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use rune_transfer::drag_out::windows_promise;
pub use rune_transfer::drag_out::{
    DRAG_THRESHOLD, DragDataError, DragImage, DragImageEl, DragItem, DragOperation,
    DragOperations, DragOutcome,
    LazyDragData, MAX_CUSTOM_DATA_BYTES, MAX_CUSTOM_DATA_ENTRIES, PromisedFile,
};
#[doc(hidden)] pub use rune_transfer::drag_out::DragOutStart;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use rune_transfer::drag_out::encode_png;
#[cfg(not(target_arch = "wasm32"))]
#[allow(unused_imports)]
#[doc(hidden)] pub use rune_transfer::drag_out::{
    picture, promise, supported, supported_overlay, supported_overlay_backing,
};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use snapshot::snapshot;
#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub use start::ensure_portal_probe;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
#[doc(hidden)] pub use start::SnapshotSource;

/// Registers the OS drag-out host hooks on first `El::drag_out`, `Tx::handoff_drag_out`, or
/// `text_input` construction.
#[cfg_attr(not(any(feature = "text-edit", test, feature = "test-hooks")), allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn register_drag_out() {
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    start::register_drag_out();
}

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub fn drag_out_hook_registered() -> bool {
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
#[doc(hidden)] pub fn begin(
    window: &winit::window::Window,
    start: DragOutStart,
    snapshot: Option<DragImage>,
    wake: Arc<dyn Fn() + Send + Sync>,
    done: Box<dyn FnOnce(DragOutcome)>,
) {
    begin_with_action(window, start, snapshot, wake, None, done);
}

/// Like [`begin`], also forwarding target-chosen action changes to `on_action` where supported.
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
#[doc(hidden)] pub fn begin_with_action(
    window: &winit::window::Window,
    start: DragOutStart,
    snapshot: Option<DragImage>,
    wake: Arc<dyn Fn() + Send + Sync>,
    on_action: Option<rune_transfer::drag_out::OnDragAction>,
    done: Box<dyn FnOnce(DragOutcome)>,
) {
    #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
    let _ = &wake;
    #[cfg(target_os = "macos")]
    {
        // Public `NSDraggingSource` does not report the destination's chosen operation mid-drag.
        let _ = on_action;
        let picture = picture(&start.item, snapshot);
        rune_transfer::drag_out::macos::begin_in(
            || crate::platform::macos::content_view(window),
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
        rune_transfer::drag_out::windows::begin_with_action(
            hwnd as usize,
            window.scale_factor() as f32,
            start,
            picture,
            crate::platform::win32::drop_target::mute,
            |run| window.post_win32_deferred_action(run),
            on_action,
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
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if crate::platform::x11::window_ids(window).is_some() {
            crate::platform::x11::drag_source::begin_drag_with_action(
                window, start, picture, wake, on_action, done,
            );
            return;
        }
        let scale = window.scale_factor() as f32;
        let offers = crate::platform::wayland::drag_source::mime::session_offers_from_item(&start.item);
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
        let icon_meta = (start.bounds, start.press, start.item.backing());
        crate::platform::wayland::drop::begin_drag_with_action(
            window,
            start.item.drops_within_app(),
            offers,
            actions_mask,
            icon,
            icon_meta,
            on_action,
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

/// Replaces the picture of the active OS drag session started by `window`, where the platform's
/// public API supports it (Wayland, X11, macOS). No-op on Windows and when no session is active.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(target_os = "macos", allow(unsafe_code))]
#[doc(hidden)] pub fn set_image(window: &winit::window::Window, image: &DragImage) {
    #[cfg(target_os = "macos")]
    {
        let _ = rune_transfer::drag_out::macos::set_drag_image(
            || crate::platform::macos::content_view(window),
            image,
        );
    }
    #[cfg(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ))]
    {
        #[cfg(feature = "x11")]
        if crate::platform::x11::window_ids(window).is_some() {
            let _ = crate::platform::x11::drag_source::set_drag_image(window, image);
            return;
        }
        let _ = crate::platform::wayland::drop::set_drag_image(window, image);
    }
    #[cfg(not(any(
        target_os = "macos",
        all(unix, not(target_os = "ios"), not(target_os = "android"))
    )))]
    let _ = (window, image);
}
