//! macOS CoreAudio HAL property listeners watching system default input (`dIn `) and output
//! (`dOut`) device changes for [`Voice`](super::Voice).

#![allow(unsafe_code)]

use super::worker::Signal;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

const K_AUDIO_OBJECT_SYSTEM_OBJECT: u32 = 1;
const K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL: u32 = u32::from_be_bytes(*b"glob");
const K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN: u32 = 0;
const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE: u32 = u32::from_be_bytes(*b"dIn ");
const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE: u32 = u32::from_be_bytes(*b"dOut");

#[repr(C)]
struct AudioObjectPropertyAddress {
    selector: u32,
    scope: u32,
    element: u32,
}

type AudioObjectPropertyListenerProc = unsafe extern "C" fn(
    in_object_id: u32,
    in_number_addresses: u32,
    in_addresses: *const AudioObjectPropertyAddress,
    in_client_data: *mut c_void,
) -> i32;

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectAddPropertyListener(
        object: u32,
        address: *const AudioObjectPropertyAddress,
        listener: AudioObjectPropertyListenerProc,
        client_data: *mut c_void,
    ) -> i32;
    fn AudioObjectRemovePropertyListener(
        object: u32,
        address: *const AudioObjectPropertyAddress,
        listener: AudioObjectPropertyListenerProc,
        client_data: *mut c_void,
    ) -> i32;
}

unsafe extern "C" fn default_device_listener(
    _in_object_id: u32,
    _in_number_addresses: u32,
    _in_addresses: *const AudioObjectPropertyAddress,
    in_client_data: *mut c_void,
) -> i32 {
    if in_client_data.is_null() {
        return 0;
    }
    let _ok = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `in_client_data` stays valid until `AudioObjectRemovePropertyListener` returns
        // inside `MacDeviceListeners::drop`.
        let signal = unsafe { &*(in_client_data.cast::<Signal>()) };
        signal.device_changed();
    }))
    .is_ok();
    0
}

/// Registered CoreAudio HAL default input and output device listeners, removed on `Drop`.
pub(super) struct MacDeviceListeners {
    input_ctx: Option<*const Signal>,
    output_ctx: Option<*const Signal>,
}

// SAFETY: Raw pointers own cloned `Arc<Signal>` allocations whose removal is synchronized on the
// single `rune-voice` control thread during `Drop`.
unsafe impl Send for MacDeviceListeners {}

impl MacDeviceListeners {
    pub(super) fn register(signal: &Signal) -> Self {
        Self {
            input_ctx: register_one(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE, signal),
            output_ctx: register_one(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE, signal),
        }
    }
}

impl Drop for MacDeviceListeners {
    fn drop(&mut self) {
        if let Some(ptr) = self.input_ctx.take() {
            remove_one(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE, ptr);
        }
        if let Some(ptr) = self.output_ctx.take() {
            remove_one(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE, ptr);
        }
    }
}

fn register_one(selector: u32, signal: &Signal) -> Option<*const Signal> {
    let address = AudioObjectPropertyAddress {
        selector,
        scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    let raw = Arc::into_raw(Arc::new(signal.clone()));
    // SAFETY: `address` is valid and `raw` points to a leaked `Arc<Signal>` reclaimed either below
    // on error or in `remove_one` during `Drop`.
    let status = unsafe {
        AudioObjectAddPropertyListener(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &address,
            default_device_listener,
            raw.cast_mut().cast::<c_void>(),
        )
    };
    if status == 0 {
        Some(raw)
    } else {
        // SAFETY: Registration failed, so CoreAudio holds no reference to `raw`.
        unsafe { drop(Arc::from_raw(raw)) };
        None
    }
}

fn remove_one(selector: u32, raw: *const Signal) {
    let address = AudioObjectPropertyAddress {
        selector,
        scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    // SAFETY: Removes the exact listener previously registered with `raw`, then drops its `Arc`.
    unsafe {
        let _status = AudioObjectRemovePropertyListener(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &address,
            default_device_listener,
            raw.cast_mut().cast::<c_void>(),
        );
        drop(Arc::from_raw(raw));
    }
}
