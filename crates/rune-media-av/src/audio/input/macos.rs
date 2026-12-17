//! macOS CoreAudio input device enumeration (`AudioObjectGetPropertyData`) and live
//! AudioToolbox `AudioQueueNewInput` `f32` PCM capture.

#![allow(unsafe_code)]

use super::super::coreaudio::{
    AudioObjectAddPropertyListener, AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize,
    AudioObjectPropertyAddress, AudioObjectRemovePropertyListener, AudioQueueAllocateBuffer,
    AudioQueueBuffer, AudioQueueDispose, AudioQueueEnqueueBuffer, AudioQueueNewInput,
    AudioQueueSetProperty, AudioQueueStart, AudioQueueStop, AudioStreamBasicDescription,
    K_AUDIO_DEVICE_PROPERTY_DEVICE_IS_ALIVE, K_AUDIO_FORMAT_FLAG_IS_FLOAT,
    K_AUDIO_FORMAT_FLAG_IS_PACKED, K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE,
    K_AUDIO_OBJECT_PROPERTY_SCOPE_INPUT, K_AUDIO_OBJECT_SYSTEM_OBJECT, NUM_AUDIO_QUEUE_BUFFERS,
    default_device_id, is_device_alive, read_nominal_sample_rate, read_stream_channels,
};
use super::ring::decode_f32_le_into;
use super::{AudioInputDevice, AudioInputError, SharedInput};
use std::ffi::{CStr, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

const K_AUDIO_HARDWARE_PROPERTY_DEVICES: u32 = u32::from_be_bytes(*b"dev#");
const K_AUDIO_DEVICE_PROPERTY_DEVICE_UID: u32 = u32::from_be_bytes(*b"uid ");
const K_AUDIO_OBJECT_PROPERTY_NAME: u32 = u32::from_be_bytes(*b"lnam");
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_AUDIO_QUEUE_PROPERTY_CURRENT_DEVICE: u32 = u32::from_be_bytes(*b"aqcd");

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
    fn CFStringGetLength(s: *const c_void) -> isize;
    fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
    fn CFStringGetCString(s: *const c_void, buf: *mut c_char, buf_size: isize, encoding: u32) -> u8;
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external: u8,
    ) -> *const c_void;
}

thread_local! {
    static IN_AUDIO_CALLBACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn cfstring_to_rust_and_release(cf: *const c_void) -> Option<String> {
    if cf.is_null() {
        return None;
    }
    // SAFETY: `cf` is a non-null owned `CFStringRef` returned by CoreAudio.
    let result = unsafe {
        let len = CFStringGetLength(cf);
        let max_bytes = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
        if max_bytes <= 0 {
            None
        } else {
            let mut buf = vec![0u8; max_bytes as usize];
            let ok = CFStringGetCString(
                cf,
                buf.as_mut_ptr().cast::<c_char>(),
                max_bytes,
                K_CF_STRING_ENCODING_UTF8,
            );
            if ok != 0 {
                CStr::from_ptr(buf.as_ptr().cast::<c_char>()).to_str().ok().map(str::to_owned)
            } else {
                None
            }
        }
    };
    // SAFETY: Balances the +1 retain count from `AudioObjectGetPropertyData`.
    unsafe { CFRelease(cf) };
    result
}

fn read_cfstring_property(object: u32, selector: u32) -> Option<String> {
    let address = AudioObjectPropertyAddress::global(selector);
    let mut cf: *const c_void = std::ptr::null();
    let mut size = size_of::<*const c_void>() as u32;
    // SAFETY: `address` is valid and `size` matches the pointer-sized out-buffer.
    let status = unsafe {
        AudioObjectGetPropertyData(object, &address, 0, std::ptr::null(), &mut size, (&raw mut cf).cast())
    };
    if status != 0 {
        return None;
    }
    cfstring_to_rust_and_release(cf)
}

pub(crate) fn default_input_device_id() -> Option<u32> {
    default_device_id(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE)
}

/// Resolves a CoreAudio `AudioDeviceID` for an input device UID, if present and active.
pub(crate) fn find_input_device_id(uid: &str) -> Option<u32> {
    for device_id in enumerate_audio_device_ids() {
        if read_stream_channels(device_id, K_AUDIO_OBJECT_PROPERTY_SCOPE_INPUT) == 0 {
            continue;
        }
        if read_cfstring_property(device_id, K_AUDIO_DEVICE_PROPERTY_DEVICE_UID).as_deref() == Some(uid) {
            return Some(device_id);
        }
    }
    None
}

fn enumerate_audio_device_ids() -> Vec<u32> {
    let address = AudioObjectPropertyAddress::global(K_AUDIO_HARDWARE_PROPERTY_DEVICES);
    let mut size = 0u32;
    // SAFETY: Queries total byte size of the CoreAudio device ID array.
    let status = unsafe {
        AudioObjectGetPropertyDataSize(K_AUDIO_OBJECT_SYSTEM_OBJECT, &address, 0, std::ptr::null(), &mut size)
    };
    if status != 0 || size == 0 {
        return Vec::new();
    }
    let count = (size as usize) / size_of::<u32>();
    let mut ids = vec![0u32; count];
    // SAFETY: `ids` has capacity for `count` `u32` device IDs (`size` bytes).
    let status = unsafe {
        AudioObjectGetPropertyData(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &address,
            0,
            std::ptr::null(),
            &mut size,
            ids.as_mut_ptr().cast::<c_void>(),
        )
    };
    if status != 0 {
        return Vec::new();
    }
    ids.truncate((size as usize) / size_of::<u32>());
    ids
}

pub(super) fn list_devices() -> Vec<AudioInputDevice> {
    let default_id = default_input_device_id();
    let mut out = Vec::new();
    for device_id in enumerate_audio_device_ids() {
        let channels = read_stream_channels(device_id, K_AUDIO_OBJECT_PROPERTY_SCOPE_INPUT);
        if channels == 0 {
            continue;
        }
        let Some(uid) = read_cfstring_property(device_id, K_AUDIO_DEVICE_PROPERTY_DEVICE_UID) else {
            continue;
        };
        let name = read_cfstring_property(device_id, K_AUDIO_OBJECT_PROPERTY_NAME).unwrap_or_else(|| uid.clone());
        let sample_rate = read_nominal_sample_rate(device_id);
        let is_default = default_id == Some(device_id);
        out.push(AudioInputDevice::new(uid, name, is_default, channels, sample_rate));
    }
    out
}

struct CallbackContext {
    shared: Arc<SharedInput>,
    stopping: AtomicBool,
    scratch: Mutex<Vec<f32>>,
}

struct CallbackFlagGuard(bool);

impl CallbackFlagGuard {
    fn enter() -> Self {
        Self(IN_AUDIO_CALLBACK.try_with(|c| c.replace(true)).unwrap_or(false))
    }
}

impl Drop for CallbackFlagGuard {
    fn drop(&mut self) {
        IN_AUDIO_CALLBACK.try_with(|c| c.set(self.0)).ok();
    }
}

struct SendQueue(*mut c_void);
// SAFETY: AudioQueue handles are thread-safe to stop and dispose from another thread.
unsafe impl Send for SendQueue {}

struct SendCtx(*mut CallbackContext);
// SAFETY: Ownership of the boxed `CallbackContext` transfers to the stop/drop path after
// `AudioQueueDispose` guarantees no more callbacks execute.
unsafe impl Send for SendCtx {}

impl SendCtx {
    fn mark_stopping(&self) {
        // SAFETY: `self.0` remains alive until `dispose_queue` finishes `AudioQueueDispose`.
        unsafe { (*self.0).stopping.store(true, Ordering::Release) };
    }
}

struct ListenerCtx {
    shared: Weak<SharedInput>,
    stopping: Arc<AtomicBool>,
    device_id: u32,
    watch_default: bool,
}

struct RegisteredListener {
    object_id: u32,
    selector: u32,
    raw: *const ListenerCtx,
}

/// Registered CoreAudio HAL listeners for an open input stream, removed on `Drop`.
struct InputDeviceListeners {
    stopping: Arc<AtomicBool>,
    entries: [Option<RegisteredListener>; 2],
}

// SAFETY: Each `raw` pointer owns a cloned `Arc<ListenerCtx>` read only by CoreAudio's property
// callback while registered and reclaimed in `Drop` only when removal confirms `status == 0`.
unsafe impl Send for InputDeviceListeners {}

impl InputDeviceListeners {
    fn register(shared: &Arc<SharedInput>, device_id: u32, watch_default: bool) -> Self {
        let stopping = Arc::new(AtomicBool::new(false));
        let ctx = Arc::new(ListenerCtx {
            shared: Arc::downgrade(shared),
            stopping: Arc::clone(&stopping),
            device_id,
            watch_default,
        });
        let alive = register_hal_listener(device_id, K_AUDIO_DEVICE_PROPERTY_DEVICE_IS_ALIVE, &ctx);
        let default = if watch_default {
            register_hal_listener(
                K_AUDIO_OBJECT_SYSTEM_OBJECT,
                K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE,
                &ctx,
            )
        } else {
            None
        };
        Self { stopping, entries: [alive, default] }
    }

    fn mark_stopping(&self) {
        self.stopping.store(true, Ordering::Release);
    }
}

fn register_hal_listener(
    object_id: u32,
    selector: u32,
    ctx: &Arc<ListenerCtx>,
) -> Option<RegisteredListener> {
    let address = AudioObjectPropertyAddress::global(selector);
    let raw = Arc::into_raw(Arc::clone(ctx));
    // SAFETY: `address` is valid and `raw` owns a cloned `Arc<ListenerCtx>` reclaimed below on
    // failure or in `InputDeviceListeners::drop` when removal confirms `status == 0`.
    let status = unsafe {
        AudioObjectAddPropertyListener(
            object_id,
            &address,
            device_property_listener,
            raw.cast_mut().cast::<c_void>(),
        )
    };
    if status == 0 {
        Some(RegisteredListener { object_id, selector, raw })
    } else {
        // SAFETY: Registration failed so CoreAudio holds no reference to `raw`.
        unsafe { drop(Arc::from_raw(raw)) };
        None
    }
}

impl Drop for InputDeviceListeners {
    fn drop(&mut self) {
        self.mark_stopping();
        for entry in self.entries.iter_mut().filter_map(Option::take) {
            let address = AudioObjectPropertyAddress::global(entry.selector);
            // SAFETY: Removes the exact listener registered in `register_hal_listener`. Reclaim
            // the `Arc<ListenerCtx>` only when CoreAudio confirms removal (`0`); if removal fails
            // (for example `kAudioHardwareBadObjectError` after unplug), intentionally leak it so
            // CoreAudio never invokes a dangling pointer.
            unsafe {
                let status = AudioObjectRemovePropertyListener(
                    entry.object_id,
                    &address,
                    device_property_listener,
                    entry.raw.cast_mut().cast::<c_void>(),
                );
                if status == 0 {
                    drop(Arc::from_raw(entry.raw));
                }
            }
        }
    }
}

fn enqueue_error_reason(status: i32, stopping: bool, stopped: bool) -> Option<String> {
    if status != 0 && !stopping && !stopped {
        Some(format!("AudioQueueEnqueueBuffer failed (OSStatus {status})"))
    } else {
        None
    }
}

fn evaluate_property_change(
    selector: u32,
    watch_default: bool,
    device_alive: impl FnOnce() -> bool,
    default_device: impl FnOnce() -> Option<u32>,
) -> Option<&'static str> {
    if selector == K_AUDIO_DEVICE_PROPERTY_DEVICE_IS_ALIVE {
        (!device_alive()).then_some("audio input device disconnected")
    } else if watch_default && selector == K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE {
        if default_device().is_none() {
            Some("no default audio input device")
        } else if !device_alive() {
            Some("default audio input device disconnected")
        } else {
            None
        }
    } else {
        None
    }
}

unsafe extern "C" fn device_property_listener(
    _in_object_id: u32,
    in_number_addresses: u32,
    in_addresses: *const AudioObjectPropertyAddress,
    in_client_data: *mut c_void,
) -> i32 {
    if in_client_data.is_null() || in_addresses.is_null() || in_number_addresses == 0 {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let _flag_guard = CallbackFlagGuard::enter();
        // SAFETY: `in_client_data` stays valid until `AudioObjectRemovePropertyListener` returns
        // `0` inside `InputDeviceListeners::drop` (or stays leaked if removal fails).
        let ctx = unsafe { &*(in_client_data.cast::<ListenerCtx>()) };
        if ctx.stopping.load(Ordering::Acquire) {
            return;
        }
        let Some(shared) = ctx.shared.upgrade() else {
            return;
        };
        if shared.is_stopped() {
            return;
        }
        // SAFETY: CoreAudio passes a valid, aligned slice of `in_number_addresses` addresses for
        // the duration of this callback.
        let addresses =
            unsafe { std::slice::from_raw_parts(in_addresses, in_number_addresses as usize) };
        let device_id = ctx.device_id;
        for addr in addresses {
            if let Some(reason) = evaluate_property_change(
                addr.selector,
                ctx.watch_default,
                || is_device_alive(device_id),
                default_input_device_id,
            ) {
                if !ctx.stopping.load(Ordering::Acquire) && !shared.is_stopped() {
                    shared.mark_device_lost(reason.to_owned());
                }
                break;
            }
        }
    }))
    .ok();
    0
}

/// Wraps a value moved into a deferred teardown thread so that if thread spawning fails and
/// drops the closure synchronously inside a callback, the value is leaked instead of running
/// its `Drop` (matching the queue/context leak contract on spawn failure).
struct LeakUnlessTaken<T>(Option<T>);

impl<T> LeakUnlessTaken<T> {
    fn new(value: T) -> Self {
        Self(Some(value))
    }

    fn take(&mut self) -> Option<T> {
        self.0.take()
    }
}

impl<T> Drop for LeakUnlessTaken<T> {
    fn drop(&mut self) {
        if let Some(value) = self.0.take() {
            std::mem::forget(value);
        }
    }
}

pub(super) struct PlatformHandle {
    queue: SendQueue,
    ctx: SendCtx,
    listeners: Option<InputDeviceListeners>,
}

/// The queue and context of a stream that is still opening: disposed unless
/// [`Opening::disarm`] hands them to the live [`PlatformHandle`], so every failed step of
/// `open_stream` tears the queue down without its own `dispose_queue` call.
struct Opening(Option<(SendQueue, SendCtx)>);

impl Opening {
    /// Takes ownership of the queue `AudioQueueNewInput` made and the boxed callback context.
    fn new(queue: *mut c_void, ctx: *mut CallbackContext) -> Self {
        Self(Some((SendQueue(queue), SendCtx(ctx))))
    }

    fn mark_stopping(&self) {
        if let Some((_, ref ctx)) = self.0 {
            ctx.mark_stopping();
        }
    }

    /// The live handle. The queue stays running and the context stays owned by it.
    fn disarm(mut self, listeners: InputDeviceListeners) -> PlatformHandle {
        let (queue, ctx) = self.0.take().expect("an opening is armed until it is disarmed");
        PlatformHandle { queue, ctx, listeners: Some(listeners) }
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        if let Some((queue, ctx)) = self.0.take() {
            ctx.mark_stopping();
            dispose_queue(queue, ctx, None);
        }
    }
}

impl PlatformHandle {
    pub(super) fn stop(self) {
        self.ctx.mark_stopping();
        if let Some(ref listeners) = self.listeners {
            listeners.mark_stopping();
        }
        if IN_AUDIO_CALLBACK.try_with(std::cell::Cell::get).unwrap_or(false) {
            // Avoid synchronous dispose deadlock if invoked from inside the AudioQueue or HAL callback.
            // `LeakUnlessTaken` leaks `listeners` instead of running `Drop` synchronously if `spawn` fails.
            let queue = self.queue;
            let ctx = self.ctx;
            let mut deferred_listeners = LeakUnlessTaken::new(self.listeners);
            std::thread::Builder::new()
                .name("rune-audio-input-stop".into())
                .spawn(move || dispose_queue(queue, ctx, deferred_listeners.take().flatten()))
                .ok();
        } else {
            dispose_queue(self.queue, self.ctx, self.listeners);
        }
    }
}

fn dispose_queue(queue: SendQueue, ctx: SendCtx, listeners: Option<InputDeviceListeners>) {
    ctx.mark_stopping();
    drop(listeners);
    // SAFETY: Synchronous `AudioQueueStop` + `AudioQueueDispose` ensure the callback cannot
    // run again before `CallbackContext` is reclaimed.
    unsafe {
        let _ = AudioQueueStop(queue.0, 1);
        let _ = AudioQueueDispose(queue.0, 1);
        drop(Box::from_raw(ctx.0));
    }
}

unsafe extern "C" fn input_callback(
    in_user_data: *mut c_void,
    in_aq: *mut c_void,
    in_buffer: *mut AudioQueueBuffer,
    _in_start_time: *const c_void,
    _in_num_packets: u32,
    _in_packet_descs: *const c_void,
) {
    if in_user_data.is_null() || in_buffer.is_null() {
        return;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let _flag_guard = CallbackFlagGuard::enter();
        // SAFETY: `in_user_data` points to the live `CallbackContext` owned by `PlatformHandle`.
        let ctx = unsafe { &*(in_user_data.cast::<CallbackContext>()) };
        if !ctx.stopping.load(Ordering::Acquire) && !ctx.shared.is_stopped() {
            // SAFETY: AudioToolbox owns `in_buffer` for the duration of this callback.
            let buf = unsafe { &*in_buffer };
            let byte_len = buf.audio_data_byte_size as usize;
            if !buf.audio_data.is_null()
                && byte_len >= 4
                && let Ok(mut scratch) = ctx.scratch.try_lock()
            {
                // SAFETY: `audio_data` is valid for `audio_data_byte_size` bytes.
                let bytes = unsafe { std::slice::from_raw_parts(buf.audio_data.cast::<u8>(), byte_len) };
                decode_f32_le_into(bytes, &mut scratch);
                ctx.shared.push_captured(&scratch);
            }
            if !ctx.stopping.load(Ordering::Acquire) && !ctx.shared.is_stopped() {
                // SAFETY: Re-enqueues the buffer into the active input queue.
                let status = unsafe { AudioQueueEnqueueBuffer(in_aq, in_buffer, 0, std::ptr::null()) };
                if let Some(reason) = enqueue_error_reason(
                    status,
                    ctx.stopping.load(Ordering::Acquire),
                    ctx.shared.is_stopped(),
                ) {
                    ctx.shared.mark_device_lost(reason);
                }
            }
        }
    }))
    .ok();
}

pub(super) fn open_stream(
    shared: &Arc<SharedInput>,
    device_id: Option<&str>,
    sample_rate: u32,
    channels: u16,
) -> Result<PlatformHandle, AudioInputError> {
    let (target_device_id, resolved_uid) = match device_id {
        Some(uid) => {
            let Some(id) = find_input_device_id(uid) else {
                return Err(AudioInputError::DeviceNotFound(uid.to_owned()));
            };
            (id, uid.to_owned())
        }
        None => {
            let Some(id) = default_input_device_id() else {
                return Err(AudioInputError::DeviceNotFound("no default audio input device".to_owned()));
            };
            let Some(uid) = read_cfstring_property(id, K_AUDIO_DEVICE_PROPERTY_DEVICE_UID)
                .filter(|u| !u.is_empty())
            else {
                return Err(AudioInputError::DeviceNotFound(
                    "default audio input device has no UID".to_owned(),
                ));
            };
            (id, uid)
        }
    };

    let bytes_per_frame = 4 * u32::from(channels);
    let format = AudioStreamBasicDescription::linear_pcm(
        f64::from(sample_rate),
        channels,
        K_AUDIO_FORMAT_FLAG_IS_FLOAT | K_AUDIO_FORMAT_FLAG_IS_PACKED,
        32,
        bytes_per_frame,
    );

    let frames_per_buf = (sample_rate / 50).clamp(256, 4_096);
    let scratch_cap = (frames_per_buf as usize).saturating_mul(usize::from(channels));
    let ctx_ptr = Box::into_raw(Box::new(CallbackContext {
        shared: Arc::clone(shared),
        stopping: AtomicBool::new(false),
        scratch: Mutex::new(Vec::with_capacity(scratch_cap)),
    }));
    let mut queue: *mut c_void = std::ptr::null_mut();
    // SAFETY: Passes valid ASBD, C callback, and heap-allocated `CallbackContext`.
    let status = unsafe {
        AudioQueueNewInput(
            &format,
            input_callback,
            ctx_ptr.cast::<c_void>(),
            std::ptr::null_mut(),
            std::ptr::null(),
            0,
            &mut queue,
        )
    };
    if status != 0 || queue.is_null() {
        // SAFETY: Queue creation failed so no callback can run; free `ctx_ptr`.
        unsafe { drop(Box::from_raw(ctx_ptr)) };
        return Err(AudioInputError::OpenFailed(format!("AudioQueueNewInput failed (OSStatus {status})")));
    }
    // From here on every failure disposes the queue and its callback context through this guard.
    let opening = Opening::new(queue, ctx_ptr);

    // Pin the queue to the exact resolved device UID (including default-device opens) so a
    // concurrent default-input switch before `AudioQueueNewInput` cannot bind a different device
    // than the one `InputDeviceListeners` monitors.
    // SAFETY: Creates a temporary UTF-8 `CFStringRef` and assigns it as the queue's device.
    let cf_uid = unsafe {
        CFStringCreateWithBytes(
            std::ptr::null(),
            resolved_uid.as_ptr(),
            resolved_uid.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
            0,
        )
    };
    if cf_uid.is_null() {
        return Err(AudioInputError::OpenFailed("couldn't allocate CoreFoundation device UID".to_owned()));
    }
    // SAFETY: Sets `kAudioQueueProperty_CurrentDevice` using a pointer to the `CFStringRef`.
    let prop_status = unsafe {
        AudioQueueSetProperty(
            queue,
            K_AUDIO_QUEUE_PROPERTY_CURRENT_DEVICE,
            (&raw const cf_uid).cast::<c_void>(),
            size_of::<*const c_void>() as u32,
        )
    };
    // SAFETY: Releases the temporary `CFStringRef`.
    unsafe { CFRelease(cf_uid) };
    if prop_status != 0 {
        return Err(AudioInputError::DeviceNotFound(format!(
            "couldn't bind audio queue to device '{resolved_uid}' (OSStatus {prop_status})"
        )));
    }

    let buffer_bytes = frames_per_buf.saturating_mul(bytes_per_frame);
    for _ in 0..NUM_AUDIO_QUEUE_BUFFERS {
        let mut buf: *mut AudioQueueBuffer = std::ptr::null_mut();
        // SAFETY: Allocates and enqueues capture buffers owned by `queue`.
        let alloc_status = unsafe { AudioQueueAllocateBuffer(queue, buffer_bytes, &mut buf) };
        if alloc_status != 0 || buf.is_null() {
            return Err(AudioInputError::OpenFailed(format!(
                "AudioQueueAllocateBuffer failed (OSStatus {alloc_status})"
            )));
        }
        // SAFETY: Enqueues the newly allocated buffer.
        let enq_status = unsafe { AudioQueueEnqueueBuffer(queue, buf, 0, std::ptr::null()) };
        if enq_status != 0 {
            return Err(AudioInputError::OpenFailed(format!(
                "AudioQueueEnqueueBuffer failed (OSStatus {enq_status})"
            )));
        }
    }

    // SAFETY: Starts the configured input queue.
    let start_status = unsafe { AudioQueueStart(queue, std::ptr::null()) };
    if start_status != 0 {
        return Err(AudioInputError::OpenFailed(format!("AudioQueueStart failed (OSStatus {start_status})")));
    }

    let listeners = InputDeviceListeners::register(shared, target_device_id, device_id.is_none());
    // Check liveness unconditionally (even if `DeviceIsAlive` listener registration failed because
    // the device vanished between `AudioQueueStart` and `register`).
    if !is_device_alive(target_device_id) {
        opening.mark_stopping();
        listeners.mark_stopping();
        drop(listeners);
        return Err(AudioInputError::DeviceNotFound(resolved_uid));
    }

    shared.set_resolved_device_id(Some(resolved_uid));
    Ok(opening.disarm(listeners))
}

#[cfg(test)]
mod tests {
    use super::super::{AudioInputConfig, AudioInputState, AudioInputStream};
    use super::*;

    #[test]
    fn callback_flag_guard_resets_thread_local_on_panic_and_scratch_reuses_capacity() {
        assert!(!IN_AUDIO_CALLBACK.get());
        let res_top = catch_unwind(|| {
            let _guard = CallbackFlagGuard::enter();
            assert!(IN_AUDIO_CALLBACK.get());
            panic!("simulated unwind inside audio callback");
        });
        assert!(res_top.is_err());
        assert!(!IN_AUDIO_CALLBACK.get(), "RAII guard must reset IN_AUDIO_CALLBACK on unwind");

        let outer = CallbackFlagGuard::enter();
        assert!(IN_AUDIO_CALLBACK.get());
        {
            let _inner = CallbackFlagGuard::enter();
            assert!(IN_AUDIO_CALLBACK.get());
        }
        assert!(IN_AUDIO_CALLBACK.get(), "inner guard drop must preserve outer true");
        let res_nested = catch_unwind(|| {
            let _nested = CallbackFlagGuard::enter();
            assert!(IN_AUDIO_CALLBACK.get());
            panic!("simulated nested unwind");
        });
        assert!(res_nested.is_err());
        assert!(IN_AUDIO_CALLBACK.get(), "nested guard unwind must restore outer true");
        drop(outer);
        assert!(!IN_AUDIO_CALLBACK.get(), "outer guard drop must restore false");

        let mut scratch = Vec::with_capacity(512);
        let initial_ptr = scratch.as_ptr();
        let initial_cap = scratch.capacity();
        let pcm_bytes: Vec<u8> = (0..256).flat_map(|i| ((i as f32) * 0.001).to_le_bytes()).collect();
        for _ in 0..8 {
            decode_f32_le_into(&pcm_bytes, &mut scratch);
            assert_eq!(scratch.len(), 256);
            assert_eq!(scratch.as_ptr(), initial_ptr);
            assert_eq!(scratch.capacity(), initial_cap);
        }
    }

    #[test]
    fn enqueue_error_reason_respects_status_and_stop_flags() {
        assert_eq!(enqueue_error_reason(0, false, false), None);
        assert_eq!(enqueue_error_reason(-66671, true, false), None);
        assert_eq!(enqueue_error_reason(-66671, false, true), None);
        let reason = enqueue_error_reason(-66671, false, false).expect("non-zero while running");
        assert!(reason.contains("-66671"));

        let running = AudioInputStream::open_silent(AudioInputConfig::default()).unwrap();
        if let Some(msg) = enqueue_error_reason(-50, false, running.shared.is_stopped()) {
            running.shared.mark_device_lost(msg);
        }
        assert!(matches!(running.state(), AudioInputState::DeviceLost(ref s) if s.contains("-50")));

        let stopped = AudioInputStream::open_silent(AudioInputConfig::default()).unwrap();
        stopped.stop();
        assert_eq!(enqueue_error_reason(-50, false, stopped.shared.is_stopped()), None);
        assert_eq!(stopped.state(), AudioInputState::Stopped);
    }

    #[test]
    fn property_change_rules_and_weak_listener_context() {
        let alive = K_AUDIO_DEVICE_PROPERTY_DEVICE_IS_ALIVE;
        let def = K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE;
        assert_eq!(evaluate_property_change(alive, false, || true, || Some(1)), None);
        assert_eq!(
            evaluate_property_change(alive, false, || false, || Some(1)),
            Some("audio input device disconnected"),
        );
        assert_eq!(
            evaluate_property_change(def, true, || true, || None),
            Some("no default audio input device"),
        );
        assert_eq!(
            evaluate_property_change(def, true, || false, || Some(99)),
            Some("default audio input device disconnected"),
        );
        assert_eq!(evaluate_property_change(def, true, || true, || Some(99)), None);
        assert_eq!(evaluate_property_change(def, false, || false, || None), None);
        assert_eq!(evaluate_property_change(K_AUDIO_OBJECT_PROPERTY_NAME, true, || false, || None), None);

        let stream = AudioInputStream::open_silent(AudioInputConfig::default()).unwrap();
        let ctx = Arc::new(ListenerCtx {
            shared: Arc::downgrade(&stream.shared),
            stopping: Arc::new(AtomicBool::new(false)),
            device_id: 42,
            watch_default: true,
        });
        assert!(ctx.shared.upgrade().is_some());
        drop(stream);
        assert!(ctx.shared.upgrade().is_none(), "ListenerCtx must not retain SharedInput");
    }

    #[test]
    fn leak_unless_taken_drops_when_taken_and_leaks_otherwise() {
        struct DropFlag<'a>(&'a AtomicBool);
        impl Drop for DropFlag<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let dropped_taken = AtomicBool::new(false);
        let mut guard = LeakUnlessTaken::new(DropFlag(&dropped_taken));
        let value = guard.take().expect("value still held");
        drop(guard);
        assert!(!dropped_taken.load(Ordering::SeqCst));
        drop(value);
        assert!(dropped_taken.load(Ordering::SeqCst));

        let dropped_leaked = AtomicBool::new(false);
        drop(LeakUnlessTaken::new(DropFlag(&dropped_leaked)));
        assert!(!dropped_leaked.load(Ordering::SeqCst));
    }
}
