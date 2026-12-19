//! Apple (macOS and iOS) `AVCaptureDevice` lookup, input creation, preset selection, and
//! frame-rate configuration helpers for live camera capture.

#![allow(unsafe_code)]

use super::imp::{error_description, lookup_nsstring_symbol, responds_to_cls, responds_to_obj};
use super::{classify_av_error_code, session_preset_candidates};
use crate::camera::{CameraConfig, CameraError};
use rune_objc::av_foundation::AVCaptureDevice;
use rune_objc::core_media::{CMTime, CMTimeFlags};
use rune_objc::foundation::{NSArray, NSError, NSString};
use rune_objc::{
    AnyObject, BOOL, Class, Retained, from_objc_bool, lookup_class, msg_send, objc_bool, sel,
};
use std::ptr;

pub(super) fn alloc_init(cls: &Class) -> Option<Retained<AnyObject>> {
    // SAFETY: `cls` is a live `NSObject` subclass supporting `+alloc`/`-init`.
    let raw: *mut AnyObject = unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        msg_send![alloc, init]
    };
    // SAFETY: `raw` is `+1` retained per `alloc`/`init`, or null.
    unsafe { Retained::from_retained(raw) }
}

pub(super) fn resolve_device(
    config: &CameraConfig,
    video: &NSString,
) -> Result<Retained<AVCaptureDevice>, CameraError> {
    let device = if let Some(ref id) = config.device_id {
        let Some(dev_cls) = lookup_class(c"AVCaptureDevice") else {
            return Err(CameraError::Unsupported(
                "AVCaptureDevice is unavailable".into(),
            ));
        };
        if !responds_to_cls(dev_cls, sel!(deviceWithUniqueID:)) {
            return Err(CameraError::Unsupported(
                "AVCaptureDevice deviceWithUniqueID: is unavailable".into(),
            ));
        }
        let ns_id = NSString::from_str(id);
        // SAFETY: `dev_cls` is `AVCaptureDevice` responding to `deviceWithUniqueID:`; `ns_id` is a
        // live `NSString`. Returns a nullable `+0` autoreleased `AVCaptureDevice *`.
        let raw: *mut AVCaptureDevice =
            unsafe { msg_send![dev_cls, deviceWithUniqueID: ns_id.as_objc_ptr()] };
        // SAFETY: `raw` is null or a live autoreleased `AVCaptureDevice *`.
        let Some(dev) = (unsafe { Retained::retain_raw(raw) }) else {
            return Err(CameraError::DeviceNotFound(format!(
                "camera device '{id}' was not found"
            )));
        };
        let has_video = if responds_to_obj(dev.as_objc_ptr(), sel!(hasMediaType:)) {
            // SAFETY: Verified `dev` responds to `hasMediaType:`; `video` is `AVMediaTypeVideo`.
            let ok: BOOL =
                unsafe { msg_send![dev.as_objc_ptr(), hasMediaType: video.as_objc_ptr()] };
            from_objc_bool(ok)
        } else {
            false
        };
        if !has_video {
            return Err(CameraError::DeviceNotFound(format!(
                "camera device '{id}' was not found"
            )));
        }
        dev
    } else {
        AVCaptureDevice::default_device_with_media_type(video)
            .ok_or_else(|| CameraError::DeviceNotFound("no camera device is available".into()))?
    };

    if responds_to_obj(device.as_objc_ptr(), sel!(isConnected)) {
        // SAFETY: Verified `device` responds to `isConnected` (`BOOL`).
        let connected: BOOL = unsafe { msg_send![device.as_objc_ptr(), isConnected] };
        if !from_objc_bool(connected) {
            return Err(CameraError::DeviceNotFound(
                "camera device is not connected".into(),
            ));
        }
    }
    #[cfg(target_os = "macos")]
    if responds_to_obj(device.as_objc_ptr(), sel!(isInUseByAnotherApplication)) {
        // SAFETY: Verified `device` responds to `isInUseByAnotherApplication` (`BOOL`).
        let in_use: BOOL = unsafe { msg_send![device.as_objc_ptr(), isInUseByAnotherApplication] };
        if from_objc_bool(in_use) {
            return Err(CameraError::Busy(
                "camera device is in use by another application".into(),
            ));
        }
    }
    Ok(device)
}

pub(super) fn create_device_input(
    input_cls: &Class,
    device: &AVCaptureDevice,
) -> Result<Retained<AnyObject>, CameraError> {
    if !responds_to_cls(input_cls, sel!(deviceInputWithDevice:error:)) {
        return Err(CameraError::Unsupported(
            "AVCaptureDeviceInput deviceInputWithDevice:error: is unavailable".into(),
        ));
    }
    let mut out_err: *mut NSError = ptr::null_mut();
    // SAFETY: Verified `input_cls` responds to `deviceInputWithDevice:error:`; `device` is a live
    // `AVCaptureDevice` and `out_err` is a valid out-pointer. Returns a `+0` autoreleased object.
    let raw: *mut AnyObject = unsafe {
        msg_send![
            input_cls,
            deviceInputWithDevice: device.as_objc_ptr(),
            error: &raw mut out_err
        ]
    };
    // SAFETY: `raw` is null or a live autoreleased `AVCaptureDeviceInput *`.
    if let Some(input) = unsafe { Retained::retain_raw(raw) } {
        return Ok(input);
    }
    // SAFETY: When `deviceInputWithDevice:error:` returns null, `out_err` is null or live `NSError *`.
    if let Some(err_ref) = unsafe { out_err.as_ref() } {
        let msg = error_description(err_ref, "failed to open camera device input");
        Err(classify_av_error_code(err_ref.code(), msg))
    } else {
        Err(CameraError::Backend(
            "failed to open camera device input".into(),
        ))
    }
}

fn apply_session_preset(session: *mut AnyObject, config: &CameraConfig) {
    let Some(candidates) = session_preset_candidates(config.width, config.height) else {
        return;
    };
    if !responds_to_obj(session, sel!(canSetSessionPreset:))
        || !responds_to_obj(session, sel!(setSessionPreset:))
    {
        return;
    }
    for sym in candidates {
        let Some(preset) = lookup_nsstring_symbol(sym) else {
            continue;
        };
        // SAFETY: Verified `session` responds to `canSetSessionPreset:`; `preset` is a valid
        // `AVCaptureSessionPreset` `NSString`.
        let ok: BOOL = unsafe { msg_send![session, canSetSessionPreset: preset.as_objc_ptr()] };
        if from_objc_bool(ok) {
            // SAFETY: `canSetSessionPreset:` confirmed `preset` is supported on `session`.
            let (): () = unsafe { msg_send![session, setSessionPreset: preset.as_objc_ptr()] };
            break;
        }
    }
}

struct DeviceConfigLockGuard<'a> {
    device: &'a AVCaptureDevice,
}

impl<'a> DeviceConfigLockGuard<'a> {
    fn lock(device: &'a AVCaptureDevice) -> Option<Self> {
        let dev_ptr = device.as_objc_ptr();
        if !responds_to_obj(dev_ptr, sel!(lockForConfiguration:))
            || !responds_to_obj(dev_ptr, sel!(unlockForConfiguration))
        {
            return None;
        }
        let mut lock_err: *mut NSError = ptr::null_mut();
        // SAFETY: Verified `device` responds to `lockForConfiguration:`; `lock_err` is a valid
        // out-pointer.
        let locked: BOOL = unsafe { msg_send![dev_ptr, lockForConfiguration: &raw mut lock_err] };
        from_objc_bool(locked).then_some(Self { device })
    }
}

impl Drop for DeviceConfigLockGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: `Self::lock` succeeded on `self.device` and verified `unlockForConfiguration`.
        let (): () = unsafe { msg_send![self.device.as_objc_ptr(), unlockForConfiguration] };
    }
}

pub(super) fn configure_device_fps(device: &AVCaptureDevice, fps: u32) {
    let dev_ptr = device.as_objc_ptr();
    if !responds_to_obj(dev_ptr, sel!(activeFormat))
        || !responds_to_obj(dev_ptr, sel!(setActiveVideoMinFrameDuration:))
        || !responds_to_obj(dev_ptr, sel!(setActiveVideoMaxFrameDuration:))
    {
        return;
    }
    let Some(timescale) = i32::try_from(fps).ok().filter(|&s| s > 0) else {
        return;
    };
    let duration = CMTime::make(1, timescale);

    // Lock before inspecting `activeFormat` so the active format cannot change between checking
    // `videoSupportedFrameRateRanges` and writing the manual frame durations.
    let Some(_lock) = DeviceConfigLockGuard::lock(device) else {
        return;
    };

    // SAFETY: Verified `device` responds to `activeFormat`.
    let fmt_raw: *mut AnyObject = unsafe { msg_send![dev_ptr, activeFormat] };
    // SAFETY: `fmt_raw` is null or a live autoreleased `AVCaptureDeviceFormat *`.
    let Some(fmt) = (unsafe { Retained::retain_raw(fmt_raw) }) else {
        return;
    };
    if !responds_to_obj(fmt.as_ptr(), sel!(videoSupportedFrameRateRanges)) {
        return;
    }
    // SAFETY: Verified `fmt` responds to `videoSupportedFrameRateRanges`.
    let ranges_raw: *mut NSArray =
        unsafe { msg_send![fmt.as_ptr(), videoSupportedFrameRateRanges] };
    // SAFETY: `ranges_raw` is null or a live autoreleased `NSArray *`.
    let Some(ranges) = (unsafe { Retained::retain_raw(ranges_raw) }) else {
        return;
    };

    // Match against `CMTime` bounds exactly so AVFoundation never raises `NSRangeException`.
    let mut supported = false;
    for idx in 0..ranges.count() {
        let Some(range) = ranges.object_at_index(idx) else {
            continue;
        };
        if !responds_to_obj(range.as_ptr(), sel!(minFrameDuration))
            || !responds_to_obj(range.as_ptr(), sel!(maxFrameDuration))
        {
            continue;
        }
        // SAFETY: Verified `range` responds to `minFrameDuration` and `maxFrameDuration` (`CMTime`).
        let (min_dur, max_dur): (CMTime, CMTime) = unsafe {
            (
                msg_send![range.as_ptr(), minFrameDuration],
                msg_send![range.as_ptr(), maxFrameDuration],
            )
        };
        let min_flags = min_dur.flags;
        let max_flags = max_dur.flags;
        if min_flags.intersects(CMTimeFlags::Valid)
            && max_flags.intersects(CMTimeFlags::Valid)
            && min_dur.compare(duration) <= 0
            && duration.compare(max_dur) <= 0
        {
            supported = true;
            break;
        }
    }
    if !supported {
        return;
    }

    // AVFoundation (macOS 15+ / iOS 18+) raises `NSInvalidArgumentException` when setting manual
    // frame durations while `autoVideoFrameRateEnabled` is `YES`.
    if responds_to_obj(dev_ptr, sel!(isAutoVideoFrameRateEnabled)) {
        // SAFETY: Verified `device` responds to `isAutoVideoFrameRateEnabled` (`BOOL`).
        let auto_enabled: BOOL = unsafe { msg_send![dev_ptr, isAutoVideoFrameRateEnabled] };
        if from_objc_bool(auto_enabled) {
            if !responds_to_obj(dev_ptr, sel!(setAutoVideoFrameRateEnabled:)) {
                return;
            }
            // SAFETY: Device is locked for configuration and responds to
            // `setAutoVideoFrameRateEnabled:` (`BOOL`).
            let (): () =
                unsafe { msg_send![dev_ptr, setAutoVideoFrameRateEnabled: objc_bool(false)] };
            // SAFETY: Verified `device` responds to `isAutoVideoFrameRateEnabled` (`BOOL`).
            let still_enabled: BOOL = unsafe { msg_send![dev_ptr, isAutoVideoFrameRateEnabled] };
            if from_objc_bool(still_enabled) {
                return;
            }
        }
    }

    // SAFETY: Device is locked for configuration via `_lock`, auto video frame rate is disabled,
    // `duration` lies inside a reported `AVFrameRateRange`, and `device` responds to both setters.
    unsafe {
        let (): () = msg_send![dev_ptr, setActiveVideoMinFrameDuration: duration];
        let (): () = msg_send![dev_ptr, setActiveVideoMaxFrameDuration: duration];
    }
}

pub(super) fn configure_session(
    session: *mut AnyObject,
    input: *mut AnyObject,
    output: *mut AnyObject,
    config: &CameraConfig,
) -> Result<(), CameraError> {
    if !responds_to_obj(session, sel!(beginConfiguration))
        || !responds_to_obj(session, sel!(commitConfiguration))
        || !responds_to_obj(session, sel!(canAddInput:))
        || !responds_to_obj(session, sel!(addInput:))
        || !responds_to_obj(session, sel!(canAddOutput:))
        || !responds_to_obj(session, sel!(addOutput:))
        || !responds_to_obj(session, sel!(startRunning))
        || !responds_to_obj(session, sel!(stopRunning))
        || !responds_to_obj(session, sel!(isRunning))
    {
        return Err(CameraError::Unsupported(
            "AVCaptureSession capture selectors are unavailable".into(),
        ));
    }
    // SAFETY: Verified `session` responds to `beginConfiguration`.
    let (): () = unsafe { msg_send![session, beginConfiguration] };
    // SAFETY: Verified `session` responds to `canAddInput:`; `input` is a live `AVCaptureDeviceInput`.
    let can_in: BOOL = unsafe { msg_send![session, canAddInput: input] };
    if !from_objc_bool(can_in) {
        // SAFETY: Matches `beginConfiguration` above.
        let (): () = unsafe { msg_send![session, commitConfiguration] };
        return Err(CameraError::Backend(
            "cannot attach camera input to capture session".into(),
        ));
    }
    // SAFETY: `canAddInput:` returned `YES`.
    let (): () = unsafe { msg_send![session, addInput: input] };

    // SAFETY: Verified `session` responds to `canAddOutput:`; `output` is a live `AVCaptureVideoDataOutput`.
    let can_out: BOOL = unsafe { msg_send![session, canAddOutput: output] };
    if !from_objc_bool(can_out) {
        // SAFETY: Matches `beginConfiguration` above.
        let (): () = unsafe { msg_send![session, commitConfiguration] };
        return Err(CameraError::Backend(
            "cannot attach video output to capture session".into(),
        ));
    }
    // SAFETY: `canAddOutput:` returned `YES`.
    let (): () = unsafe { msg_send![session, addOutput: output] };

    apply_session_preset(session, config);
    // SAFETY: Matches `beginConfiguration` above.
    let (): () = unsafe { msg_send![session, commitConfiguration] };
    Ok(())
}
