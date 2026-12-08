//! Apple macOS and iOS duplex voice backend built on AudioToolbox's
//! `kAudioUnitSubType_VoiceProcessingIO` (`vpio`) audio unit.
//!
//! Real-time [`render_callback`] and [`input_callback`] touch only lock-free [`StreamRings`]
//! atomics and a pre-allocated input scratch buffer: zero heap allocations, zero mutex locks, and
//! every `extern "C"` boundary is guarded by `catch_unwind`.

#![allow(unsafe_code)]

#[cfg(target_os = "ios")]
use super::ios::IosSession;
#[cfg(target_os = "macos")]
use super::macos::MacDeviceListeners;
use super::ring::StreamRings;
use super::worker::{DeviceFactory, Signal, VoiceDevice};
use super::{ValidatedSpec, VoiceError};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::msg_send;
use objc2_foundation::NSString;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

/// This platform provides a native `VoiceProcessingIO` backend.
pub(super) const IS_SUPPORTED: bool = true;

const K_AUDIO_UNIT_TYPE_OUTPUT: u32 = u32::from_be_bytes(*b"auou");
const K_AUDIO_UNIT_SUB_TYPE_VOICE_PROCESSING_IO: u32 = u32::from_be_bytes(*b"vpio");
const K_AUDIO_UNIT_MANUFACTURER_APPLE: u32 = u32::from_be_bytes(*b"appl");

const K_AUDIO_UNIT_SCOPE_GLOBAL: u32 = 0;
const K_AUDIO_UNIT_SCOPE_INPUT: u32 = 1;
const K_AUDIO_UNIT_SCOPE_OUTPUT: u32 = 2;

const K_OUTPUT_BUS: u32 = 0;
const K_INPUT_BUS: u32 = 1;

const K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT: u32 = 8;
const K_AUDIO_UNIT_PROPERTY_MAXIMUM_FRAMES_PER_SLICE: u32 = 14;
const K_AUDIO_UNIT_PROPERTY_SET_RENDER_CALLBACK: u32 = 23;
const K_AUDIO_OUTPUT_UNIT_PROPERTY_ENABLE_IO: u32 = 2003;
const K_AUDIO_OUTPUT_UNIT_PROPERTY_SET_INPUT_CALLBACK: u32 = 2005;
const K_AU_VOICE_IO_PROPERTY_BYPASS_VOICE_PROCESSING: u32 = 2100;
const K_AU_VOICE_IO_PROPERTY_MUTE_OUTPUT: u32 = 2104;

const K_AUDIO_FORMAT_LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
const K_AUDIO_FORMAT_FLAG_IS_FLOAT: u32 = 1 << 0;
const K_AUDIO_FORMAT_FLAG_IS_PACKED: u32 = 1 << 3;

const K_AUDIO_UNIT_RENDER_ACTION_OUTPUT_IS_SILENCE: u32 = 1 << 4;

/// Pre-allocated input-callback scratch buffer size in frames (32 KiB mono / 64 KiB stereo).
/// Large enough for every standard macOS and iOS hardware slice size without callback allocation.
const INPUT_SCRATCH_FRAMES: usize = 8_192;

#[repr(C)]
struct AudioComponentDescription {
    component_type: u32,
    component_sub_type: u32,
    component_manufacturer: u32,
    component_flags: u32,
    component_flags_mask: u32,
}

#[repr(C)]
struct AudioStreamBasicDescription {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[repr(C)]
struct AudioBuffer {
    number_channels: u32,
    data_byte_size: u32,
    data: *mut c_void,
}

#[repr(C)]
struct AudioBufferList {
    number_buffers: u32,
    buffers: [AudioBuffer; 1],
}

type AURenderCallback = unsafe extern "C" fn(
    in_ref_con: *mut c_void,
    io_action_flags: *mut u32,
    in_time_stamp: *const c_void,
    in_bus_number: u32,
    in_number_frames: u32,
    io_data: *mut AudioBufferList,
) -> i32;

#[repr(C)]
struct AURenderCallbackStruct {
    input_proc: Option<AURenderCallback>,
    input_proc_ref_con: *mut c_void,
}

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioComponentFindNext(
        in_component: *mut c_void,
        in_desc: *const AudioComponentDescription,
    ) -> *mut c_void;
    fn AudioComponentInstanceNew(
        in_component: *mut c_void,
        out_instance: *mut *mut c_void,
    ) -> i32;
    fn AudioComponentInstanceDispose(in_instance: *mut c_void) -> i32;
    fn AudioUnitSetProperty(
        in_unit: *mut c_void,
        in_id: u32,
        in_scope: u32,
        in_element: u32,
        in_data: *const c_void,
        in_data_size: u32,
    ) -> i32;
    fn AudioUnitInitialize(in_unit: *mut c_void) -> i32;
    fn AudioUnitUninitialize(in_unit: *mut c_void) -> i32;
    fn AudioOutputUnitStart(in_unit: *mut c_void) -> i32;
    fn AudioOutputUnitStop(in_unit: *mut c_void) -> i32;
    fn AudioUnitRender(
        in_unit: *mut c_void,
        io_action_flags: *mut u32,
        in_time_stamp: *const c_void,
        in_output_bus_number: u32,
        in_number_frames: u32,
        io_data: *mut AudioBufferList,
    ) -> i32;
}

fn vpio_component_description() -> AudioComponentDescription {
    AudioComponentDescription {
        component_type: K_AUDIO_UNIT_TYPE_OUTPUT,
        component_sub_type: K_AUDIO_UNIT_SUB_TYPE_VOICE_PROCESSING_IO,
        component_manufacturer: K_AUDIO_UNIT_MANUFACTURER_APPLE,
        component_flags: 0,
        component_flags_mask: 0,
    }
}

/// Checks whether Apple's `kAudioUnitSubType_VoiceProcessingIO` component is registered on this
/// host. Pure read-only lookup; never opens audio hardware or triggers a permission prompt.
#[cfg(all(test, target_os = "macos"))]
pub(super) fn has_voice_processing_component() -> bool {
    let desc = vpio_component_description();
    // SAFETY: Read-only component catalog query with a valid `AudioComponentDescription`.
    let comp = unsafe { AudioComponentFindNext(ptr::null_mut(), &desc) };
    !comp.is_null()
}

/// Refuses to open in a bundled `.app` missing `NSMicrophoneUsageDescription`, preventing macOS
/// and iOS TCC from terminating the process on first `start()`. Unbundled CLI/test binaries return
/// `Ok(())` because the OS attributes them to the launching terminal.
pub(super) fn preflight() -> Result<(), VoiceError> {
    autoreleasepool(|_| {
        let Some(bundle_cls) = AnyClass::get(c"NSBundle") else {
            return Ok(());
        };
        // SAFETY: `NSBundle` class and instance selectors match Foundation's Objective-C ABI.
        unsafe {
            let bundle: Option<Retained<AnyObject>> = msg_send![bundle_cls, mainBundle];
            let Some(bundle) = bundle else {
                return Ok(());
            };
            let path: Option<Retained<NSString>> = msg_send![&*bundle, bundlePath];
            if !path.is_some_and(|p| p.to_string().ends_with(".app")) {
                return Ok(());
            }
            let key = NSString::from_str("NSMicrophoneUsageDescription");
            let value: Option<Retained<AnyObject>> =
                msg_send![&*bundle, objectForInfoDictionaryKey: &*key];
            match value {
                Some(_) => Ok(()),
                None => Err(VoiceError::PermissionDenied(
                    "the app's Info.plist has no NSMicrophoneUsageDescription, so the system won't allow microphone access".to_owned(),
                )),
            }
        }
    })
}

/// Shared callback context owned via `Arc` by [`AppleVoiceUnit`] and referenced from both
/// real-time CoreAudio callbacks. Never contains a mutex or performs heap allocation once built.
struct CallbackCtx {
    rings: Arc<StreamRings>,
    unit: AtomicPtr<c_void>,
    stopping: AtomicBool,
    in_input: AtomicBool,
    scratch_ptr: NonNull<f32>,
    scratch_cap_frames: usize,
    channels: usize,
}

// SAFETY: `rings` is `Send + Sync`, atomic fields are lock-free, and `scratch_ptr` is accessed
// exclusively by `input_callback` guarded by `in_input` (and reclaimed only in `Drop` after
// `AudioOutputUnitStop` has completed).
unsafe impl Send for CallbackCtx {}

// SAFETY: Same exclusive-access invariant as `Send`.
unsafe impl Sync for CallbackCtx {}

impl Drop for CallbackCtx {
    fn drop(&mut self) {
        let total = self.scratch_cap_frames * self.channels;
        let slice_ptr = ptr::slice_from_raw_parts_mut(self.scratch_ptr.as_ptr(), total);
        // SAFETY: `scratch_ptr` originated from `Box::into_raw` on a boxed `[f32]` of length
        // `total`, and `Drop` runs only after all callback raw references have been reclaimed.
        unsafe { drop(Box::from_raw(slice_ptr)) };
    }
}

impl CallbackCtx {
    fn new(rings: Arc<StreamRings>, channels: u16) -> Self {
        let ch = usize::from(channels.max(1));
        let total = INPUT_SCRATCH_FRAMES * ch;
        let boxed = vec![0.0_f32; total].into_boxed_slice();
        let raw = Box::into_raw(boxed).cast::<f32>();
        // SAFETY: `total > 0`, so `Box::into_raw` returns a non-null pointer.
        let scratch_ptr = unsafe { NonNull::new_unchecked(raw) };
        Self {
            rings,
            unit: AtomicPtr::new(ptr::null_mut()),
            stopping: AtomicBool::new(false),
            in_input: AtomicBool::new(false),
            scratch_ptr,
            scratch_cap_frames: INPUT_SCRATCH_FRAMES,
            channels: ch,
        }
    }
}

/// Real-time CoreAudio render callback supplying far-end speaker frames into Bus 0 (Input scope).
/// Strictly lock-free, allocation-free, and panic-safe.
unsafe extern "C" fn render_callback(
    in_ref_con: *mut c_void,
    io_action_flags: *mut u32,
    _in_time_stamp: *const c_void,
    _in_bus_number: u32,
    in_number_frames: u32,
    io_data: *mut AudioBufferList,
) -> i32 {
    if in_ref_con.is_null() || io_data.is_null() {
        return 0;
    }
    let _ok = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `in_ref_con` stays valid until `AudioOutputUnitStop` and
        // `AudioComponentInstanceDispose` complete in `AppleVoiceUnit::drop`.
        let ctx = unsafe { &*(in_ref_con.cast::<CallbackCtx>()) };
        // SAFETY: CoreAudio provides a valid mutable `AudioBufferList` header for this call.
        let num_buffers = unsafe { (*io_data).number_buffers as usize };
        if num_buffers == 0 {
            return;
        }
        // SAFETY: Use raw projection from `io_data` so provenance covers all `num_buffers`
        // trailing `AudioBuffer` entries without shrinking to the 1-element header array.
        let buffers = unsafe {
            let base = (&raw mut (*io_data).buffers).cast::<AudioBuffer>();
            std::slice::from_raw_parts_mut(base, num_buffers)
        };
        let primary = &mut buffers[0];
        let mut played = 0_usize;
        let cap_samples = (primary.data_byte_size as usize) / size_of::<f32>();
        let want_samples = (in_number_frames as usize)
            .saturating_mul(ctx.channels)
            .min(cap_samples);
        let primary_ptr = primary.data.cast::<f32>();
        if want_samples > 0 && !primary_ptr.is_null() && primary_ptr.is_aligned() {
            // SAFETY: `primary_ptr` is non-null, 4-byte aligned, and valid for `want_samples`
            // writable `f32` values within `primary.data_byte_size`.
            let dst = unsafe { std::slice::from_raw_parts_mut(primary_ptr, want_samples) };
            if ctx.stopping.load(Ordering::Acquire) {
                dst.fill(0.0);
            } else {
                played = ctx.rings.pop_speaker(dst);
                let filled = played.saturating_mul(ctx.channels).min(dst.len());
                if filled < dst.len() {
                    dst[filled..].fill(0.0);
                }
                if played > 0 {
                    ctx.rings
                        .played_frames
                        .fetch_add(played as u64, Ordering::Relaxed);
                }
            }
        }
        // Defensively zero any extra buffers if a host delivers more than one.
        for extra in &mut buffers[1..] {
            if !extra.data.is_null() && extra.data_byte_size > 0 {
                // SAFETY: `extra.data` is valid for `extra.data_byte_size` writable bytes.
                unsafe {
                    ptr::write_bytes(extra.data.cast::<u8>(), 0, extra.data_byte_size as usize);
                }
            }
        }
        if played == 0 && !io_action_flags.is_null() {
            // SAFETY: CoreAudio passes a valid writable `AudioUnitRenderActionFlags` pointer.
            unsafe { *io_action_flags |= K_AUDIO_UNIT_RENDER_ACTION_OUTPUT_IS_SILENCE };
        }
    }))
    .is_ok();
    0
}

/// Real-time CoreAudio input callback pulling echo-cancelled microphone frames from Bus 1 via
/// `AudioUnitRender` into the pre-allocated scratch buffer and pushing to `rings.mic`.
/// Strictly lock-free, allocation-free, and panic-safe.
unsafe extern "C" fn input_callback(
    in_ref_con: *mut c_void,
    io_action_flags: *mut u32,
    in_time_stamp: *const c_void,
    _in_bus_number: u32,
    in_number_frames: u32,
    _io_data: *mut AudioBufferList,
) -> i32 {
    if in_ref_con.is_null() {
        return 0;
    }
    let result = catch_unwind(AssertUnwindSafe(|| -> i32 {
        // SAFETY: `in_ref_con` stays valid until `AudioOutputUnitStop` and
        // `AudioComponentInstanceDispose` complete in `AppleVoiceUnit::drop`.
        let ctx = unsafe { &*(in_ref_con.cast::<CallbackCtx>()) };
        if ctx.stopping.load(Ordering::Acquire) {
            return 0;
        }
        let unit = ctx.unit.load(Ordering::Acquire);
        if unit.is_null() {
            return 0;
        }
        let frames = in_number_frames as usize;
        if frames == 0 || frames > ctx.scratch_cap_frames {
            return 0;
        }
        if ctx.in_input.swap(true, Ordering::Acquire) {
            return 0;
        }

        let sample_count = frames * ctx.channels;
        let byte_size = (sample_count * size_of::<f32>()) as u32;
        let mut buffer_list = AudioBufferList {
            number_buffers: 1,
            buffers: [AudioBuffer {
                number_channels: ctx.channels as u32,
                data_byte_size: byte_size,
                data: ctx.scratch_ptr.as_ptr().cast::<c_void>(),
            }],
        };

        // Always call `AudioUnitRender` even while muted so VPIO's internal AEC loop stays clocked.
        // SAFETY: `unit` is a live started `AudioUnit`, `buffer_list` points to our exclusively
        // held `scratch_ptr` covering `byte_size` writable bytes, and `in_time_stamp` comes from
        // CoreAudio's callback invocation.
        let status = unsafe {
            AudioUnitRender(
                unit,
                io_action_flags,
                in_time_stamp,
                K_INPUT_BUS,
                in_number_frames,
                &mut buffer_list,
            )
        };

        if status == 0 && !ctx.stopping.load(Ordering::Acquire) {
            // SAFETY: `in_input` guarantees exclusive access to `scratch_ptr[..sample_count]`.
            let samples = unsafe { std::slice::from_raw_parts_mut(ctx.scratch_ptr.as_ptr(), sample_count) };
            if ctx.rings.muted.load(Ordering::Relaxed) {
                samples.fill(0.0);
            }
            let _counts = ctx.rings.push_mic(samples);
        }

        ctx.in_input.store(false, Ordering::Release);
        status
    }));
    result.unwrap_or(0)
}

fn set_property<T>(unit: *mut c_void, id: u32, scope: u32, element: u32, value: &T) -> i32 {
    // SAFETY: `unit` is a live `AudioUnit` and `value` lives across the synchronous FFI call with
    // exact byte size `size_of::<T>()`.
    unsafe {
        AudioUnitSetProperty(
            unit,
            id,
            scope,
            element,
            ptr::from_ref(value).cast::<c_void>(),
            size_of::<T>() as u32,
        )
    }
}

struct AppleVoiceUnit {
    unit: *mut c_void,
    ctx: Arc<CallbackCtx>,
    render_ctx_ptr: Option<*const CallbackCtx>,
    input_ctx_ptr: Option<*const CallbackCtx>,
    initialized: bool,
    started: bool,
}

// SAFETY: `AppleVoiceUnit` owns its `AudioUnit` handle exclusively on the single `rune-voice`
// control thread; real-time callbacks access only `Arc<CallbackCtx>`.
unsafe impl Send for AppleVoiceUnit {}

impl AppleVoiceUnit {
    fn open(spec: &ValidatedSpec, rings: Arc<StreamRings>) -> Result<Self, String> {
        let desc = vpio_component_description();
        // SAFETY: Read-only component catalog lookup.
        let comp = unsafe { AudioComponentFindNext(ptr::null_mut(), &desc) };
        if comp.is_null() {
            return Err("kAudioUnitSubType_VoiceProcessingIO component is unavailable".to_owned());
        }

        let mut unit: *mut c_void = ptr::null_mut();
        // SAFETY: Instantiates the located `VoiceProcessingIO` audio component into `unit`.
        let status = unsafe { AudioComponentInstanceNew(comp, &mut unit) };
        if status != 0 || unit.is_null() {
            return Err(format!("AudioComponentInstanceNew failed (OSStatus {status})"));
        }

        let ctx = Arc::new(CallbackCtx::new(rings, spec.channels));
        let mut handle = Self {
            unit,
            ctx,
            render_ctx_ptr: None,
            input_ctx_ptr: None,
            initialized: false,
            started: false,
        };

        let enable: u32 = 1;
        let st = set_property(
            handle.unit,
            K_AUDIO_OUTPUT_UNIT_PROPERTY_ENABLE_IO,
            K_AUDIO_UNIT_SCOPE_INPUT,
            K_INPUT_BUS,
            &enable,
        );
        if st != 0 {
            return Err(format!("enable mic IO failed (OSStatus {st})"));
        }
        let st = set_property(
            handle.unit,
            K_AUDIO_OUTPUT_UNIT_PROPERTY_ENABLE_IO,
            K_AUDIO_UNIT_SCOPE_OUTPUT,
            K_OUTPUT_BUS,
            &enable,
        );
        if st != 0 {
            return Err(format!("enable speaker IO failed (OSStatus {st})"));
        }

        let bytes_per_frame = (size_of::<f32>() as u32) * u32::from(spec.channels);
        let asbd = AudioStreamBasicDescription {
            sample_rate: f64::from(spec.sample_rate),
            format_id: K_AUDIO_FORMAT_LINEAR_PCM,
            format_flags: K_AUDIO_FORMAT_FLAG_IS_FLOAT | K_AUDIO_FORMAT_FLAG_IS_PACKED,
            bytes_per_packet: bytes_per_frame,
            frames_per_packet: 1,
            bytes_per_frame,
            channels_per_frame: u32::from(spec.channels),
            bits_per_channel: 32,
            reserved: 0,
        };
        let st = set_property(
            handle.unit,
            K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT,
            K_AUDIO_UNIT_SCOPE_INPUT,
            K_OUTPUT_BUS,
            &asbd,
        );
        if st != 0 {
            return Err(format!("set speaker stream format failed (OSStatus {st})"));
        }
        let st = set_property(
            handle.unit,
            K_AUDIO_UNIT_PROPERTY_STREAM_FORMAT,
            K_AUDIO_UNIT_SCOPE_OUTPUT,
            K_INPUT_BUS,
            &asbd,
        );
        if st != 0 {
            return Err(format!("set mic stream format failed (OSStatus {st})"));
        }

        let max_frames = INPUT_SCRATCH_FRAMES as u32;
        let _max_st = set_property(
            handle.unit,
            K_AUDIO_UNIT_PROPERTY_MAXIMUM_FRAMES_PER_SLICE,
            K_AUDIO_UNIT_SCOPE_GLOBAL,
            0,
            &max_frames,
        );

        let render_ptr = Arc::into_raw(Arc::clone(&handle.ctx));
        let render_cb = AURenderCallbackStruct {
            input_proc: Some(render_callback),
            input_proc_ref_con: render_ptr.cast_mut().cast::<c_void>(),
        };
        let st = set_property(
            handle.unit,
            K_AUDIO_UNIT_PROPERTY_SET_RENDER_CALLBACK,
            K_AUDIO_UNIT_SCOPE_INPUT,
            K_OUTPUT_BUS,
            &render_cb,
        );
        if st != 0 {
            // SAFETY: Callback registration failed so CoreAudio does not hold `render_ptr`.
            unsafe { drop(Arc::from_raw(render_ptr)) };
            return Err(format!("set render callback failed (OSStatus {st})"));
        }
        handle.render_ctx_ptr = Some(render_ptr);

        let input_ptr = Arc::into_raw(Arc::clone(&handle.ctx));
        let input_cb = AURenderCallbackStruct {
            input_proc: Some(input_callback),
            input_proc_ref_con: input_ptr.cast_mut().cast::<c_void>(),
        };
        let st = set_property(
            handle.unit,
            K_AUDIO_OUTPUT_UNIT_PROPERTY_SET_INPUT_CALLBACK,
            K_AUDIO_UNIT_SCOPE_GLOBAL,
            K_INPUT_BUS,
            &input_cb,
        );
        if st != 0 {
            // SAFETY: Callback registration failed so CoreAudio does not hold `input_ptr`.
            unsafe { drop(Arc::from_raw(input_ptr)) };
            return Err(format!("set input callback failed (OSStatus {st})"));
        }
        handle.input_ctx_ptr = Some(input_ptr);

        handle.ctx.unit.store(handle.unit, Ordering::Release);

        // Apply initial echo-cancellation and mute properties (best-effort before init, then
        // re-applied once initialized for OS versions that accept them post-init).
        let aec = handle.ctx.rings.echo_cancellation.load(Ordering::Relaxed);
        let muted = handle.ctx.rings.muted.load(Ordering::Relaxed);
        handle.apply_echo_cancellation(aec);
        handle.apply_muted(muted);

        // SAFETY: Initializes the configured `VoiceProcessingIO` unit.
        let st = unsafe { AudioUnitInitialize(handle.unit) };
        if st != 0 {
            return Err(format!("AudioUnitInitialize failed (OSStatus {st})"));
        }
        handle.initialized = true;

        handle.apply_echo_cancellation(aec);
        handle.apply_muted(muted);

        // SAFETY: Starts full-duplex audio callbacks on the initialized `VoiceProcessingIO` unit.
        let st = unsafe { AudioOutputUnitStart(handle.unit) };
        if st != 0 {
            return Err(format!("AudioOutputUnitStart failed (OSStatus {st})"));
        }
        handle.started = true;
        Ok(handle)
    }

    fn apply_echo_cancellation(&self, enabled: bool) {
        let bypass: u32 = u32::from(!enabled);
        let _st = set_property(
            self.unit,
            K_AU_VOICE_IO_PROPERTY_BYPASS_VOICE_PROCESSING,
            K_AUDIO_UNIT_SCOPE_GLOBAL,
            0,
            &bypass,
        );
    }

    fn apply_muted(&self, muted: bool) {
        let mute: u32 = u32::from(muted);
        let _st = set_property(
            self.unit,
            K_AU_VOICE_IO_PROPERTY_MUTE_OUTPUT,
            K_AUDIO_UNIT_SCOPE_GLOBAL,
            0,
            &mute,
        );
    }
}

impl Drop for AppleVoiceUnit {
    fn drop(&mut self) {
        self.ctx.stopping.store(true, Ordering::Release);
        if !self.unit.is_null() {
            if self.started {
                // SAFETY: Synchronous stop ensures in-flight real-time callbacks exit before
                // uninitialize, dispose, and `CallbackCtx` release.
                let _st = unsafe { AudioOutputUnitStop(self.unit) };
                self.started = false;
            }
            self.ctx.unit.store(ptr::null_mut(), Ordering::Release);
            if self.initialized {
                // SAFETY: `self.unit` was successfully initialized and has been stopped.
                let _st = unsafe { AudioUnitUninitialize(self.unit) };
                self.initialized = false;
            }
            // SAFETY: Releases the `VoiceProcessingIO` audio component instance after stop and
            // uninitialize; no callbacks may run past this point.
            let _st = unsafe { AudioComponentInstanceDispose(self.unit) };
            self.unit = ptr::null_mut();
        }
        if let Some(ptr) = self.input_ctx_ptr.take() {
            // SAFETY: `AudioComponentInstanceDispose` has finished, so CoreAudio holds no pointer.
            unsafe { drop(Arc::from_raw(ptr)) };
        }
        if let Some(ptr) = self.render_ctx_ptr.take() {
            // SAFETY: `AudioComponentInstanceDispose` has finished, so CoreAudio holds no pointer.
            unsafe { drop(Arc::from_raw(ptr)) };
        }
    }
}

struct AppleVoiceDevice {
    spec: ValidatedSpec,
    rings: Arc<StreamRings>,
    signal: Signal,
    unit: Option<AppleVoiceUnit>,
    #[cfg(target_os = "macos")]
    listeners: Option<MacDeviceListeners>,
    #[cfg(target_os = "ios")]
    session: Option<IosSession>,
}

impl VoiceDevice for AppleVoiceDevice {
    fn start(&mut self) -> Result<(), String> {
        if self.unit.is_some() {
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        if self.listeners.is_none() {
            self.listeners = Some(MacDeviceListeners::register(&self.signal));
        }
        #[cfg(target_os = "ios")]
        {
            let session = self
                .session
                .get_or_insert_with(|| IosSession::new(&self.signal));
            session.activate(self.spec.sample_rate)?;
        }
        match AppleVoiceUnit::open(&self.spec, Arc::clone(&self.rings)) {
            Ok(unit) => {
                self.unit = Some(unit);
                Ok(())
            }
            Err(err) => {
                #[cfg(target_os = "ios")]
                if let Some(session) = &self.session {
                    session.deactivate();
                }
                Err(err)
            }
        }
    }

    fn stop(&mut self) {
        self.unit = None;
        #[cfg(target_os = "ios")]
        if let Some(session) = &self.session {
            session.deactivate();
        }
    }

    fn rebuild(&mut self) -> Result<(), String> {
        self.unit = None;
        #[cfg(target_os = "ios")]
        {
            let session = self
                .session
                .get_or_insert_with(|| IosSession::new(&self.signal));
            session.activate(self.spec.sample_rate)?;
        }
        let unit = AppleVoiceUnit::open(&self.spec, Arc::clone(&self.rings))?;
        self.unit = Some(unit);
        Ok(())
    }

    fn set_muted(&mut self, muted: bool) {
        if let Some(unit) = &self.unit {
            unit.apply_muted(muted);
        }
    }

    fn set_echo_cancellation(&mut self, enabled: bool) {
        if let Some(unit) = &self.unit {
            unit.apply_echo_cancellation(enabled);
        }
    }

    fn dispose(&mut self) {
        self.unit = None;
        #[cfg(target_os = "macos")]
        {
            self.listeners = None;
        }
        #[cfg(target_os = "ios")]
        {
            if let Some(session) = self.session.take() {
                session.deactivate();
                drop(session);
            }
        }
    }
}

impl Drop for AppleVoiceDevice {
    fn drop(&mut self) {
        self.dispose();
    }
}

pub(super) fn device_factory() -> DeviceFactory {
    Box::new(|spec, rings, signal| {
        Box::new(AppleVoiceDevice {
            spec,
            rings,
            signal,
            unit: None,
            #[cfg(target_os = "macos")]
            listeners: None,
            #[cfg(target_os = "ios")]
            session: None,
        })
    })
}
