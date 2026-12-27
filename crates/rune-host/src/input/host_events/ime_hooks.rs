//! Lazy host IME hook dispatch relocated out of `crate::runtime::hooks::edit` and
//! `crate::runtime::host_hooks` ahead of extracting `crates/rune-runtime`.
//!
//! Keeps `winit::window::Window`, `winit::event::Ime`, `ImeSync`, and `ImeOutcome` inside
//! `crate::input::host_events` without `&dyn Any` erasure while preserving the lazy `OnceLock` +
//! `USED_EDIT` latch so Thin LTO dead-strips unused IME host dispatch paths automatically.

#![forbid(unsafe_code)]
#![cfg_attr(not(feature = "text-edit"), allow(dead_code, unused_imports))]

#[cfg(feature = "text-edit")]
use std::sync::atomic::Ordering;

use winit::event::Ime as WIme;
use winit::window::Window;

use super::{ImeOutcome, ImeSync};
use crate::runtime::RuntimeCore;
#[cfg(feature = "text-edit")]
use crate::runtime::hooks::HookSlot;

/// Lazy host IME callbacks backed by `crate::input::host_events` and `crate::platform::ime`.
///
/// Populated only once `USED_EDIT` is latched (by an editable-field builder or
/// `runtime::hooks::register_edit`).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub struct EditHostHooks {
    #[doc(hidden)] pub host_ime: fn(&mut RuntimeCore, bool, &Window, &mut ImeSync, WIme) -> ImeOutcome,
    #[doc(hidden)] pub sync_ime: fn(&Window, &mut RuntimeCore, &mut ImeSync, bool),
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub prewarm_win32_ime: fn(&Window, &RuntimeCore, &mut ImeSync),
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub ime_install: fn(&Window) -> bool,
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub ime_take_layout_changed: fn(&Window) -> bool,
    #[doc(hidden)] pub ime_blur_cleanup: fn(&Window),
    #[doc(hidden)] pub ime_take_key_commands: fn(&Window) -> Vec<String>,
    #[doc(hidden)] pub ime_take_direct_commit: fn(&Window) -> Option<String>,
    #[doc(hidden)] pub ime_take_dead_key_preedit: fn(&Window) -> Option<crate::edit::Ime>,
}

#[cfg(feature = "text-edit")]
static EDIT_HOST_HOOK: HookSlot<EditHostHooks> = HookSlot::new();

#[cfg(feature = "text-edit")]
fn ime_blur_cleanup_impl(window: &Window) {
    crate::platform::ime::cancel(window);
    crate::platform::ime::sync_cursor_area(window, None);
}

#[cfg(feature = "text-edit")]
#[cold]
#[inline(never)]
fn register_edit_host_cold() {
    EDIT_HOST_HOOK.register(EditHostHooks {
        host_ime: super::ime_impl,
        sync_ime: super::sync_ime_impl,
        #[cfg(target_os = "windows")]
        prewarm_win32_ime: super::prewarm_win32_ime_impl,
        #[cfg(target_os = "windows")]
        ime_install: crate::platform::ime::install,
        #[cfg(target_os = "windows")]
        ime_take_layout_changed: crate::platform::ime::take_layout_changed,
        ime_blur_cleanup: ime_blur_cleanup_impl,
        ime_take_key_commands: crate::platform::ime::take_key_commands,
        ime_take_direct_commit: crate::platform::ime::take_direct_commit,
        ime_take_dead_key_preedit: crate::platform::ime::take_dead_key_preedit,
    });
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn edit_host() -> Option<&'static EditHostHooks> {
    #[cfg(feature = "text-edit")]
    {
        if let Some(h) = EDIT_HOST_HOOK.get() {
            return Some(h);
        }
        if crate::el::used::USED_EDIT.load(Ordering::Relaxed) {
            register_edit_host_cold();
            return EDIT_HOST_HOOK.get();
        }
        None
    }
    #[cfg(not(feature = "text-edit"))]
    {
        None
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn host_ime(
    rt: &mut RuntimeCore,
    has_on_ime: bool,
    window: &Window,
    ime_state: &mut ImeSync,
    ime: WIme,
) -> ImeOutcome {
    let Some(h) = edit_host() else {
        return ImeOutcome::default();
    };
    (h.host_ime)(rt, has_on_ime, window, ime_state, ime)
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn sync_ime(
    window: &Window,
    rt: &mut RuntimeCore,
    ime_state: &mut ImeSync,
    focused: bool,
) {
    if let Some(h) = edit_host() {
        (h.sync_ime)(window, rt, ime_state, focused);
    }
}

#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)] pub fn prewarm_win32_ime(window: &Window, rt: &RuntimeCore, ime_state: &mut ImeSync) {
    if let Some(h) = edit_host() {
        (h.prewarm_win32_ime)(window, rt, ime_state);
    }
}

#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)] pub fn ime_install(window: &Window) -> bool {
    let Some(h) = edit_host() else {
        return false;
    };
    (h.ime_install)(window)
}

#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)] pub fn ime_take_layout_changed(window: &Window) -> bool {
    let Some(h) = edit_host() else {
        return false;
    };
    (h.ime_take_layout_changed)(window)
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn ime_blur_cleanup(window: &Window) {
    if let Some(h) = edit_host() {
        (h.ime_blur_cleanup)(window);
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn ime_take_key_commands(window: &Window) -> Vec<String> {
    let Some(h) = edit_host() else {
        return Vec::new();
    };
    (h.ime_take_key_commands)(window)
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn ime_take_direct_commit(window: &Window) -> Option<String> {
    let h = edit_host()?;
    (h.ime_take_direct_commit)(window)
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn ime_take_dead_key_preedit(window: &Window) -> Option<crate::edit::Ime> {
    let h = edit_host()?;
    (h.ime_take_dead_key_preedit)(window)
}
