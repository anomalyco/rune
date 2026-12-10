mod callbacks;

use std::ffi::c_void;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::{StreamRings, ValidatedSpec};
use crate::audio::coreaudio::AudioBufferList;
use callbacks::{CallbackCtx, input_callback, render_callback};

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
pub(in crate::voice) fn has_voice_processing_component() -> bool {
    let desc = vpio_component_description();
    // SAFETY: Read-only component catalog query with a valid `AudioComponentDescription`.
    let comp = unsafe { AudioComponentFindNext(ptr::null_mut(), &desc) };
    !comp.is_null()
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

pub(super) struct AppleVoiceUnit {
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
    pub(super) fn open(spec: &ValidatedSpec, rings: Arc<StreamRings>) -> Result<Self, String> {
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

    pub(super) fn apply_echo_cancellation(&self, enabled: bool) {
        let bypass: u32 = u32::from(!enabled);
        let _st = set_property(
            self.unit,
            K_AU_VOICE_IO_PROPERTY_BYPASS_VOICE_PROCESSING,
            K_AUDIO_UNIT_SCOPE_GLOBAL,
            0,
            &bypass,
        );
    }

    pub(super) fn apply_muted(&self, muted: bool) {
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
