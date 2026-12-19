//! macOS CoreAudio HAL (`AudioObjectAddPropertyListener`) backend for [`AudioDeviceWatcher`].
//!
//! Passes an opaque monotonically increasing `usize` token (never a dereferenced pointer) as
//! CoreAudio's `inClientData`, backed by a process-global `HashMap<usize, Arc<MacWatcherCtx>>`.
//! Callbacks clone the `Arc` under the registry lock and release it before querying CoreAudio or
//! invoking the waker; `Drop` removes the token before calling
//! `AudioObjectRemovePropertyListener`, so concurrent or late callbacks cannot use-after-free or
//! deadlock.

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
use std::collections::HashMap;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

const WATCHED_SELECTORS: [u32; 3] = [
    K_AUDIO_HARDWARE_PROPERTY_DEVICES,
    K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE,
    K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
];

static NEXT_WATCHER_TOKEN: AtomicUsize = AtomicUsize::new(0);
static WATCHER_REGISTRY: OnceLock<Mutex<HashMap<usize, Arc<MacWatcherCtx>>>> = OnceLock::new();

fn registry() -> &'static Mutex<HashMap<usize, Arc<MacWatcherCtx>>> {
    WATCHER_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn next_token() -> usize {
    loop {
        let token = NEXT_WATCHER_TOKEN.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        if token != 0 {
            return token;
        }
    }
}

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
    let token = in_client_data as usize;
    if token == 0 {
        return 0;
    }
    let _ok = catch_unwind(AssertUnwindSafe(|| {
        // Clone the `Arc` under the global registry lock and drop the lock immediately before
        // querying CoreAudio properties or invoking the application waker.
        let ctx = lock(registry()).get(&token).cloned();
        let Some(ctx) = ctx else {
            return;
        };
        if ctx.closed.load(Ordering::Acquire) {
            return;
        }
        let (mut devices, mut default_in, mut default_out) = (false, false, false);
        if !in_addresses.is_null() && in_number_addresses > 0 {
            // SAFETY: CoreAudio passes `in_number_addresses` contiguous
            // `AudioObjectPropertyAddress` values valid for the duration of this callback.
            let addrs =
                unsafe { std::slice::from_raw_parts(in_addresses, in_number_addresses as usize) };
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
    0
}

pub(super) struct CoreAudioWatcher {
    token: usize,
    registered: [bool; WATCHED_SELECTORS.len()],
}

impl CoreAudioWatcher {
    pub(super) fn open(shared: Arc<WatcherShared>) -> Result<Self, AudioOutputError> {
        let ctx = Arc::new(MacWatcherCtx {
            closed: AtomicBool::new(false),
            snapshot: Mutex::new(read_snapshot()),
            shared,
        });
        let token = {
            let mut map = lock(registry());
            let token = loop {
                let candidate = next_token();
                if !map.contains_key(&candidate) {
                    break candidate;
                }
            };
            map.insert(token, ctx);
            token
        };
        let mut watcher = Self {
            token,
            registered: [false; WATCHED_SELECTORS.len()],
        };
        for (idx, &selector) in WATCHED_SELECTORS.iter().enumerate() {
            let address = AudioObjectPropertyAddress::global(selector);
            // SAFETY: Registers `audio_device_watcher_listener` with an opaque non-dereferenced
            // `usize` token cast to `*mut c_void` (resolved via `WATCHER_REGISTRY`). If this or a
            // later registration fails, dropping `watcher` removes `token` and unregisters all
            // already-registered selectors.
            let status = unsafe {
                AudioObjectAddPropertyListener(
                    K_AUDIO_OBJECT_SYSTEM_OBJECT,
                    &address,
                    audio_device_watcher_listener,
                    token as *mut c_void,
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
        // Remove the entry and drop the registry lock before closing `shared` or calling
        // `AudioObjectRemovePropertyListener` so concurrent callbacks cannot UAF or deadlock.
        let removed = lock(registry()).remove(&self.token);
        if let Some(ctx) = removed {
            ctx.closed.store(true, Ordering::Release);
            ctx.shared.close();
        }
        for (idx, &selector) in WATCHED_SELECTORS.iter().enumerate() {
            if !self.registered[idx] {
                continue;
            }
            let address = AudioObjectPropertyAddress::global(selector);
            // SAFETY: Removes the exact listener and opaque non-dereferenced token registered in
            // `CoreAudioWatcher::open`.
            let _status = unsafe {
                AudioObjectRemovePropertyListener(
                    K_AUDIO_OBJECT_SYSTEM_OBJECT,
                    &address,
                    audio_device_watcher_listener,
                    self.token as *mut c_void,
                )
            };
        }
    }
}
