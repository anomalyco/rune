//! C FFI entrypoints for Swift / Objective-C hosts embedding a `RuneView`.
//!
//! An iOS static library crate exports its own app constructor calling [`super::view`] or
//! [`super::view_app`], and Swift/Objective-C calls these lifecycle helpers on the returned
//! `UIView *` pointer.

#![allow(unsafe_code)]

use std::ffi::{CStr, c_char, c_void};

use super::{links, view};

/// Wakes a live `RuneView` from any thread (for example when Swift delivers asynchronous state).
///
/// # Safety
/// `view` must be null or a live `RuneView *` returned by [`crate::ios::view`] / [`crate::ios::view_app`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rune_ios_view_wake(view_ptr: *mut c_void) {
    // SAFETY: caller upholds the pointer contract.
    unsafe { view::dispatch_wake(view_ptr) };
}

/// Pauses `CADisplayLink` rendering on a `RuneView` (for example in a SwiftUI scene phase
/// transition to `.background`). Must be called on the main thread.
///
/// # Safety
/// `view` must be null or a live `RuneView *` on the main thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rune_ios_view_pause(view_ptr: *mut c_void) {
    // SAFETY: caller upholds the main-thread pointer contract.
    unsafe { view::dispatch_pause(view_ptr) };
}

/// Resumes rendering on a paused `RuneView`. Must be called on the main thread.
///
/// # Safety
/// `view` must be null or a live `RuneView *` on the main thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rune_ios_view_resume(view_ptr: *mut c_void) {
    // SAFETY: caller upholds the main-thread pointer contract.
    unsafe { view::dispatch_resume(view_ptr) };
}

/// Reports the current software-keyboard bottom overlap height in points so `Cx::keyboard_inset()`
/// updates without resizing the layout viewport. Must be called on the main thread.
///
/// # Safety
/// `view` must be null or a live `RuneView *` on the main thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rune_ios_view_set_keyboard_inset(view_ptr: *mut c_void, points: f32) {
    // SAFETY: caller upholds the main-thread pointer contract.
    unsafe { view::dispatch_keyboard_inset(view_ptr, points) };
}

/// Forwards an OS memory warning (`didReceiveMemoryWarning`) to a `RuneView`, trimming image
/// atlases, text/layout caches, and GPU scratch buffers and invoking app `on_rest` /
/// `on_memory_warning` hooks. Must be called on the main thread.
///
/// # Safety
/// `view` must be null or a live `RuneView *` on the main thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rune_ios_view_memory_warning(view_ptr: *mut c_void) {
    // SAFETY: caller upholds the main-thread pointer contract.
    unsafe { view::dispatch_memory_warning(view_ptr) };
}

/// Triggers a status-bar-style scroll-to-top on the focused or primary vertical scrollable list in
/// `view`. Must be called on the main thread.
///
/// # Safety
/// `view` must be null or a live `RuneView *` on the main thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rune_ios_view_scroll_to_top(view_ptr: *mut c_void) {
    // SAFETY: caller upholds the main-thread pointer contract.
    unsafe { view::dispatch_scroll_to_top(view_ptr) };
}

/// Reads the current [`crate::SystemChrome`] preferences for `view` as a UIKit-ready C struct.
/// Must be called on the main thread.
///
/// # Safety
/// `view` must be null or a live `RuneView *` on the main thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rune_ios_view_system_chrome(
    view_ptr: *mut c_void,
) -> super::chrome::FfiSystemChrome {
    // SAFETY: caller upholds the main-thread pointer contract.
    super::chrome::FfiSystemChrome::from_chrome(unsafe { view::read_system_chrome(view_ptr) })
}

/// Tears down a `RuneView`'s display link and Metal surface and releases the owned +1 reference
/// returned by [`crate::ios::view`] / [`crate::ios::view_app`]. Must be called on the main thread.
///
/// # Safety
/// `view` must be null or a +1 owned `RuneView *` not used again after this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rune_ios_view_destroy(view_ptr: *mut c_void) {
    // SAFETY: caller transfers ownership of the retained `RuneView *` on the main thread.
    unsafe { view::destroy_view(view_ptr) };
}

/// Forwards an incoming UTF-8 URL (from `UIApplicationDelegate`, `UISceneDelegate`, or SwiftUI
/// `.onOpenURL`) into Rune's `App::on_open_url` hook.
///
/// Returns `true` if the URL was valid and either delivered to a listening app or buffered before
/// startup settled.
///
/// # Safety
/// `url_utf8` must be null or point to a valid NUL-terminated UTF-8 C string for the duration of
/// this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rune_ios_open_url(url_utf8: *const c_char) -> bool {
    if url_utf8.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `url_utf8` is a valid NUL-terminated C string for this call.
    let Ok(url) = (unsafe { CStr::from_ptr(url_utf8) }).to_str() else {
        return false;
    };
    links::handle_open_url(url)
}
