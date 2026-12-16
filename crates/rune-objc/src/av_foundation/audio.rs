//! Objective-C wrappers for [`AVCaptureDevice`], [`AVAudioRecorder`], and
//! (on iOS) `AVAudioSession`.

#[cfg(feature = "foundation")]
use core::ptr;

use crate::cf::{CFTimeInterval, NSString};
#[cfg(feature = "foundation")]
use crate::foundation::{FoundationResult, NSDictionary, NSError, NSURL};
#[cfg(any(feature = "foundation", target_os = "ios"))]
use crate::retained::Retained;
#[cfg(any(feature = "foundation", target_os = "ios"))]
use crate::runtime::AnyObject;
#[cfg(target_os = "ios")]
use crate::runtime::NSInteger;
use crate::runtime::{BOOL, NSUInteger, from_objc_bool, objc_bool};
use crate::{class, msg_send};

#[cfg(target_os = "ios")]
use super::sys::AVAudioSession;
#[cfg(all(feature = "foundation", target_os = "ios"))]
use super::sys::finish_bool_err;
#[cfg(feature = "foundation")]
use super::sys::finish_retained_err;
use super::sys::{AVAudioRecorder, AVCaptureDevice};
#[cfg(all(feature = "foundation", target_os = "ios"))]
use super::types::{AVAudioSessionCategoryOptions, AVAudioSessionSetActiveOptions};
use super::types::{AVAuthorizationStatus, AVBoolCompletionBlock};

impl AVCaptureDevice {
    /// Returns the hardware authorization status for `media_type`
    /// (`+[AVCaptureDevice authorizationStatusForMediaType:]`).
    ///
    /// Does not prompt the user.
    ///
    /// # Safety
    ///
    /// `media_type` must be `AVMediaTypeVideo` or `AVMediaTypeAudio`; passing
    /// any other string throws `NSInvalidArgumentException`.
    #[inline]
    pub unsafe fn authorization_status(media_type: &NSString) -> AVAuthorizationStatus {
        let cls = class!(AVCaptureDevice);
        // SAFETY: `cls` is `AVCaptureDevice`; caller guarantees `media_type` is
        // `AVMediaTypeVideo` or `AVMediaTypeAudio`.
        unsafe { msg_send![cls, authorizationStatusForMediaType: media_type.as_objc_ptr()] }
    }

    /// Requests user permission to capture `media_type`
    /// (`+[AVCaptureDevice requestAccessForMediaType:completionHandler:]`).
    ///
    /// # Safety
    ///
    /// - `media_type` must be `AVMediaTypeVideo` or `AVMediaTypeAudio`; passing
    ///   any other string throws `NSInvalidArgumentException`.
    /// - AVFoundation copies `completion_handler` and invokes it asynchronously
    ///   on an arbitrary dispatch queue. All captured Rust state must be
    ///   `'static` and thread-safe (`Send` + `Sync` as accessed).
    #[inline]
    pub unsafe fn request_access(
        media_type: &NSString,
        completion_handler: &AVBoolCompletionBlock,
    ) {
        let cls = class!(AVCaptureDevice);
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                cls,
                requestAccessForMediaType: media_type.as_objc_ptr(),
                completionHandler: completion_handler.as_ptr()
            ];
        }
    }
}

impl AVAudioRecorder {
    /// Creates an `AVAudioRecorder` writing to `url` with `settings`
    /// (`-[AVAudioRecorder initWithURL:settings:error:]`; requires `foundation`).
    ///
    /// # Safety
    ///
    /// `settings` keys must be `NSString` instances and its values must match
    /// AVFoundation's `AVAudioSettings` (`AVFormatIDKey`, `AVSampleRateKey`,
    /// etc.) value types.
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn with_url_settings(
        url: &NSURL,
        settings: &NSDictionary,
    ) -> FoundationResult<Retained<Self>> {
        let cls = class!(AVAudioRecorder);
        let mut err: *mut NSError = ptr::null_mut();
        // SAFETY: `alloc` + `initWithURL:settings:error:` returns a `+1`
        // instance or null with an autoreleased `NSError *`.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![
                alloc,
                initWithURL: url.as_ptr(),
                settings: settings.as_ptr(),
                error: &raw mut err
            ]
        };
        // SAFETY: `raw` is `+1` retained when non-null; `err` is `+0` autoreleased.
        unsafe { finish_retained_err(raw, err) }
    }

    /// Creates the output file and prepares the recorder (`-[AVAudioRecorder prepareToRecord]`).
    #[inline]
    pub fn prepare_to_record(&self) -> bool {
        // SAFETY: `self` is a valid `AVAudioRecorder`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), prepareToRecord] };
        from_objc_bool(ok)
    }

    /// Starts or resumes recording (`-[AVAudioRecorder record]`).
    #[inline]
    pub fn record(&self) -> bool {
        // SAFETY: `self` is a valid `AVAudioRecorder`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), record] };
        from_objc_bool(ok)
    }

    /// Pauses recording (`-[AVAudioRecorder pause]`).
    #[inline]
    pub fn pause(&self) {
        // SAFETY: `self` is a valid `AVAudioRecorder`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), pause];
        }
    }

    /// Stops recording and closes the output file (`-[AVAudioRecorder stop]`).
    #[inline]
    pub fn stop(&self) {
        // SAFETY: `self` is a valid `AVAudioRecorder`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), stop];
        }
    }

    /// Deletes the recorded file (recorder must be stopped; `-[AVAudioRecorder deleteRecording]`).
    #[inline]
    pub fn delete_recording(&self) -> bool {
        // SAFETY: `self` is a valid `AVAudioRecorder`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), deleteRecording] };
        from_objc_bool(ok)
    }

    /// Returns `true` if actively recording (`-[AVAudioRecorder isRecording]`).
    #[inline]
    pub fn is_recording(&self) -> bool {
        // SAFETY: `self` is a valid `AVAudioRecorder`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isRecording] };
        from_objc_bool(ok)
    }

    /// Returns whether level metering is enabled (`-[AVAudioRecorder isMeteringEnabled]`).
    #[inline]
    pub fn is_metering_enabled(&self) -> bool {
        // SAFETY: `self` is a valid `AVAudioRecorder`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isMeteringEnabled] };
        from_objc_bool(ok)
    }

    /// Enables or disables level metering (`-[AVAudioRecorder setMeteringEnabled:]`).
    #[inline]
    pub fn set_metering_enabled(&self, enabled: bool) {
        // SAFETY: `self` is a valid `AVAudioRecorder`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setMeteringEnabled: objc_bool(enabled)];
        }
    }

    /// Refreshes peak and average meter values (`-[AVAudioRecorder updateMeters]`).
    #[inline]
    pub fn update_meters(&self) {
        // SAFETY: `self` is a valid `AVAudioRecorder`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), updateMeters];
        }
    }

    /// Returns peak power in decibels for `channel` (`-[AVAudioRecorder peakPowerForChannel:]`).
    #[inline]
    pub fn peak_power_for_channel(&self, channel: NSUInteger) -> f32 {
        // SAFETY: `self` is a valid `AVAudioRecorder`.
        unsafe { msg_send![self.as_objc_ptr(), peakPowerForChannel: channel] }
    }

    /// Returns average power in decibels for `channel`
    /// (`-[AVAudioRecorder averagePowerForChannel:]`).
    #[inline]
    pub fn average_power_for_channel(&self, channel: NSUInteger) -> f32 {
        // SAFETY: `self` is a valid `AVAudioRecorder`.
        unsafe { msg_send![self.as_objc_ptr(), averagePowerForChannel: channel] }
    }

    /// Returns elapsed recording duration in seconds (`-[AVAudioRecorder currentTime]`).
    #[inline]
    pub fn current_time(&self) -> CFTimeInterval {
        // SAFETY: `self` is a valid `AVAudioRecorder`.
        unsafe { msg_send![self.as_objc_ptr(), currentTime] }
    }
}

#[cfg(target_os = "ios")]
impl AVAudioSession {
    /// Returns the retained process-wide `AVAudioSession` singleton
    /// (`+[AVAudioSession sharedInstance]`; iOS only).
    #[inline]
    pub fn shared_instance() -> Retained<Self> {
        let cls = class!(AVAudioSession);
        // SAFETY: `+[AVAudioSession sharedInstance]` returns a process singleton.
        let raw: *mut Self = unsafe { msg_send![cls, sharedInstance] };
        // SAFETY: Retains the singleton pointer.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[AVAudioSession sharedInstance] returned NULL")
    }

    /// Returns the retained current category string (`AVAudioSessionCategory*`).
    #[inline]
    pub fn category(&self) -> NSString {
        // SAFETY: `self` is a valid `AVAudioSession`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), category] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("AVAudioSession.category returned NULL")
    }

    /// Returns the retained current mode string (`AVAudioSessionMode*`).
    #[inline]
    pub fn mode(&self) -> NSString {
        // SAFETY: `self` is a valid `AVAudioSession`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), mode] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("AVAudioSession.mode returned NULL")
    }

    /// Sets the audio session category, mode, and options
    /// (`-[AVAudioSession setCategory:mode:options:error:]`; requires `foundation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn set_category_mode_options(
        &self,
        category: &NSString,
        mode: &NSString,
        options: AVAudioSessionCategoryOptions,
    ) -> FoundationResult<()> {
        let mut err: *mut NSError = ptr::null_mut();
        // SAFETY: `self`, `category`, and `mode` are valid; `err` is autoreleasing.
        let ok: BOOL = unsafe {
            msg_send![
                self.as_objc_ptr(),
                setCategory: category.as_objc_ptr(),
                mode: mode.as_objc_ptr(),
                options: options,
                error: &raw mut err
            ]
        };
        // SAFETY: `err` is `+0` autoreleased when `ok` is `NO`.
        unsafe { finish_bool_err(ok, err) }
    }

    /// Requests a preferred hardware sample rate in Hz
    /// (`-[AVAudioSession setPreferredSampleRate:error:]`; requires `foundation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn set_preferred_sample_rate(&self, sample_rate: f64) -> FoundationResult<()> {
        let mut err: *mut NSError = ptr::null_mut();
        // SAFETY: `self` is valid; `err` is autoreleasing.
        let ok: BOOL = unsafe {
            msg_send![
                self.as_objc_ptr(),
                setPreferredSampleRate: sample_rate,
                error: &raw mut err
            ]
        };
        // SAFETY: `err` is `+0` autoreleased when `ok` is `NO`.
        unsafe { finish_bool_err(ok, err) }
    }

    /// Activates or deactivates the audio session
    /// (`-[AVAudioSession setActive:error:]`; requires `foundation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn set_active(&self, active: bool) -> FoundationResult<()> {
        let mut err: *mut NSError = ptr::null_mut();
        // SAFETY: `self` is valid; `err` is autoreleasing.
        let ok: BOOL = unsafe {
            msg_send![
                self.as_objc_ptr(),
                setActive: objc_bool(active),
                error: &raw mut err
            ]
        };
        // SAFETY: `err` is `+0` autoreleased when `ok` is `NO`.
        unsafe { finish_bool_err(ok, err) }
    }

    /// Activates or deactivates the audio session with options
    /// (`-[AVAudioSession setActive:withOptions:error:]`; requires `foundation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn set_active_with_options(
        &self,
        active: bool,
        options: AVAudioSessionSetActiveOptions,
    ) -> FoundationResult<()> {
        let mut err: *mut NSError = ptr::null_mut();
        // SAFETY: `self` is valid; `err` is autoreleasing.
        let ok: BOOL = unsafe {
            msg_send![
                self.as_objc_ptr(),
                setActive: objc_bool(active),
                withOptions: options,
                error: &raw mut err
            ]
        };
        // SAFETY: `err` is `+0` autoreleased when `ok` is `NO`.
        unsafe { finish_bool_err(ok, err) }
    }

    /// Returns the current hardware audio sample rate in Hz (`-[AVAudioSession sampleRate]`).
    #[inline]
    pub fn sample_rate(&self) -> f64 {
        // SAFETY: `self` is a valid `AVAudioSession`.
        unsafe { msg_send![self.as_objc_ptr(), sampleRate] }
    }

    /// Returns the current hardware I/O buffer duration in seconds
    /// (`-[AVAudioSession IOBufferDuration]`).
    #[inline]
    pub fn io_buffer_duration(&self) -> CFTimeInterval {
        // SAFETY: `self` is a valid `AVAudioSession`.
        unsafe { msg_send![self.as_objc_ptr(), IOBufferDuration] }
    }

    /// Returns the current hardware output latency in seconds
    /// (`-[AVAudioSession outputLatency]`).
    #[inline]
    pub fn output_latency(&self) -> CFTimeInterval {
        // SAFETY: `self` is a valid `AVAudioSession`.
        unsafe { msg_send![self.as_objc_ptr(), outputLatency] }
    }

    /// Returns the current number of hardware output channels
    /// (`-[AVAudioSession outputNumberOfChannels]`).
    #[inline]
    pub fn output_number_of_channels(&self) -> NSInteger {
        // SAFETY: `self` is a valid `AVAudioSession`.
        unsafe { msg_send![self.as_objc_ptr(), outputNumberOfChannels] }
    }
}
