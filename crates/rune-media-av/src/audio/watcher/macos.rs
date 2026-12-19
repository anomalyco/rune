//! macOS CoreAudio HAL (`AudioObjectAddPropertyListener`) backend for [`AudioDeviceWatcher`].

#![allow(unsafe_code)]

use super::{DeviceSnapshot, WatcherShared};
use crate::audio::AudioOutputError;
use crate::audio::coreaudio_hal::{
    AudioObjectAddPropertyListener, AudioObjectPropertyAddress, AudioObjectRemovePropertyListener,
    K_AUDIO_DEVICE_PROPERTY_DEVICE_UID, K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE,
    K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE, K_AUDIO_HARDWARE_PROPERTY_DEVICES,
    K_AUDIO_OBJECT_PROPERTY_SCOPE_INPUT, K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
    K_AUDIO_OBJECT_SYSTEM_OBJECT, default_device_id, enumerate_audio_device_ids,
    read_cfstring_property, read_stream_channels,
};
use crate::audio::input::clean_device_string;
use crate::lock::lock;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const WATCHED_SELECTORS: [u32; 3] = [
    K_AUDIO_HARDWARE_PROPERTY_DEVICES,
    K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE,
    K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
];

fn default_device_uid(selector: u32) -> Option<String> {
    let device_id = default_device_id(selector)?;
    let raw = read_cfstring_property(device_id, K_AUDIO_DEVICE_PROPERTY_DEVICE_UID)?;
    let cleaned = clean_device_string(&raw);
    (!cleaned.is_empty()).then_some(cleaned)
}

fn read_snapshot() -> DeviceSnapshot {
    let mut inputs = Vec::new();
    let mut outputs = Vec::new();
    for device_id in enumerate_audio_device_ids() {
        let has_input = read_stream_channels(device_id, K_AUDIO_OBJECT_PROPERTY_SCOPE_INPUT) > 0;
        let has_output = read_stream_channels(device_id, K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT) > 0;
        if !has_input && !has_output {
            continue;
        }
        let Some(raw_uid) = read_cfstring_property(device_id, K_AUDIO_DEVICE_PROPERTY_DEVICE_UID)
        else {
            continue;
        };
        let uid = clean_device_string(&raw_uid);
        if uid.is_empty() {
            continue;
        }
        if has_input {
            inputs.push(uid.clone());
        }
        if has_output {
            outputs.push(uid);
        }
    }
    DeviceSnapshot::new(
        inputs,
        outputs,
        default_device_uid(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE),
        default_device_uid(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE),
    )
}

struct MacWatcherCtx {
    closed: AtomicBool,
    snapshot: Mutex<DeviceSnapshot>,
    shared: Arc<WatcherShared>,
}

unsafe extern "C" fn audio_device_watcher_listener(
    _in_object_id: u32,
    in_number_addresses: u32,
    in_addresses: *const AudioObjectPropertyAddress,
    in_client_data: *mut c_void,
) -> i32 {
    if !in_client_data.is_null() {
        let _ok = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: `in_client_data` is an owned `Arc<MacWatcherCtx>` raw pointer that stays
            // live until `CoreAudioWatcher::drop` receives `status == 0` from
            // `AudioObjectRemovePropertyListener` for every registered selector (or stays
            // intentionally leaked if removal fails).
            let ctx = unsafe { &*(in_client_data.cast::<MacWatcherCtx>()) };
            if ctx.closed.load(Ordering::Acquire) {
                return;
            }
            let (mut devices, mut default_in, mut default_out) = (false, false, false);
            if !in_addresses.is_null() && in_number_addresses > 0 {
                // SAFETY: CoreAudio passes `in_number_addresses` contiguous
                // `AudioObjectPropertyAddress` values valid for the duration of this callback.
                let addrs = unsafe {
                    std::slice::from_raw_parts(in_addresses, in_number_addresses as usize)
                };
                for addr in addrs {
                    match addr.selector {
                        K_AUDIO_HARDWARE_PROPERTY_DEVICES => devices = true,
                        K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE => default_in = true,
                        K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE => default_out = true,
                        _ => {}
                    }
                }
            } else {
                (devices, default_in, default_out) = (true, true, true);
            }
            if !devices && !default_in && !default_out {
                return;
            }
            let events = if devices {
                let next = read_snapshot();
                lock(&ctx.snapshot).update(next)
            } else {
                let next_in = default_in
                    .then(|| default_device_uid(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE));
                let next_out = default_out
                    .then(|| default_device_uid(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE));
                lock(&ctx.snapshot).update_defaults(next_in, next_out)
            };
            if !events.is_empty() && !ctx.closed.load(Ordering::Acquire) {
                ctx.shared.push_many(events);
            }
        }))
        .is_ok();
    }
    0
}

pub(super) struct CoreAudioWatcher {
    ctx: *const MacWatcherCtx,
    registered: [bool; WATCHED_SELECTORS.len()],
}

// SAFETY: `ctx` is an owned `Arc<MacWatcherCtx>` (`MacWatcherCtx: Send + Sync`) accessed by
// CoreAudio's HAL callback thread while registered and reclaimed in `Drop` strictly after
// `AudioObjectRemovePropertyListener` succeeds for every registered selector.
unsafe impl Send for CoreAudioWatcher {}

impl CoreAudioWatcher {
    pub(super) fn open(shared: Arc<WatcherShared>) -> Result<Self, AudioOutputError> {
        let ctx = Arc::into_raw(Arc::new(MacWatcherCtx {
            closed: AtomicBool::new(false),
            snapshot: Mutex::new(read_snapshot()),
            shared,
        }));
        let mut watcher = Self {
            ctx,
            registered: [false; WATCHED_SELECTORS.len()],
        };
        for (idx, &selector) in WATCHED_SELECTORS.iter().enumerate() {
            let address = AudioObjectPropertyAddress::global(selector);
            // SAFETY: Registers `audio_device_watcher_listener` with the owned `Arc<MacWatcherCtx>`
            // raw pointer. If this or a later registration fails, dropping `watcher` removes all
            // already-registered listeners before reclaiming (or safely leaking) `ctx`.
            let status = unsafe {
                AudioObjectAddPropertyListener(
                    K_AUDIO_OBJECT_SYSTEM_OBJECT,
                    &address,
                    audio_device_watcher_listener,
                    ctx.cast_mut().cast::<c_void>(),
                )
            };
            if status != 0 {
                return Err(AudioOutputError::OpenFailed(format!(
                    "CoreAudio property listener registration failed (OSStatus {status})"
                )));
            }
            watcher.registered[idx] = true;
        }
        Ok(watcher)
    }
}

impl Drop for CoreAudioWatcher {
    fn drop(&mut self) {
        // SAFETY: `self.ctx` was created with `Arc::into_raw` and is not reclaimed until after
        // every registered listener is removed below. The reference does not outlive this line.
        unsafe { (*self.ctx).closed.store(true, Ordering::Release) };
        let mut all_removed = true;
        for (idx, &selector) in WATCHED_SELECTORS.iter().enumerate() {
            if !self.registered[idx] {
                continue;
            }
            let address = AudioObjectPropertyAddress::global(selector);
            // SAFETY: Removes the exact listener and client-data pointer registered in
            // `CoreAudioWatcher::open` strictly before freeing `self.ctx`.
            let status = unsafe {
                AudioObjectRemovePropertyListener(
                    K_AUDIO_OBJECT_SYSTEM_OBJECT,
                    &address,
                    audio_device_watcher_listener,
                    self.ctx.cast_mut().cast::<c_void>(),
                )
            };
            if status != 0 {
                all_removed = false;
            }
        }
        if all_removed {
            // SAFETY: CoreAudio returned `0` (`noErr`) for every registered selector, guaranteeing
            // no callback will read `self.ctx` again; reclaim the owned `Arc`.
            unsafe { drop(Arc::from_raw(self.ctx)) };
        }
        // If any removal returned non-zero, intentionally leak `self.ctx` so any stray late
        // callback observes `closed == true` instead of dereferencing freed memory.
    }
}
