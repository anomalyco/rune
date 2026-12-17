//! AVAudioRecorder on a thread of its own: it encodes AAC (or writes WAV) and meters the
//! input, so Rune never touches samples. The thread creates, drives and releases the recorder;
//! nothing about it needs the main thread. AVCaptureDevice reports and asks for microphone
//! access. CoreAudio's default input device is watched for changes.

#![allow(unsafe_code)]

use super::control::{StopOutcome, StoppedDevice};
use super::meter::Meter;
use super::{MicPermission, Options, RecordFormat, Recorder, Shared};

pub(super) const IS_SUPPORTED: bool = true;
use crate::lock::lock;
use rune_core::machine::Attempt;
use rune_objc::av_foundation::{
    AVAudioRecorder, AVAuthorizationStatus, AVCaptureDevice, AVEncoderAudioQualityKey,
    AVFormatIDKey, AVLinearPCMBitDepthKey, AVLinearPCMIsBigEndianKey, AVLinearPCMIsFloatKey,
    AVLinearPCMIsNonInterleaved, AVMediaTypeAudio, AVNumberOfChannelsKey, AVSampleRateKey,
};
use rune_objc::foundation::{NSBundle, NSDictionary, NSNumber, NSString, NSURL};
use rune_objc::{AnyObject, BOOL, RcBlock, Retained, autoreleasepool, from_objc_bool, lookup_class, msg_send};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// The default input device is checked this many meter ticks apart (about twice a second).
const DEVICE_CHECK_TICKS: u32 = 15;
/// `stop` and `cancel` give up waiting on the recorder thread after this long.
const REPLY_PATIENCE: Duration = Duration::from_secs(5);

#[repr(C)]
struct PropertyAddress {
    selector: u32,
    scope: u32,
    element: u32,
}

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyData(
        object: u32,
        address: *const PropertyAddress,
        qualifier_size: u32,
        qualifier: *const std::ffi::c_void,
        size: *mut u32,
        data: *mut std::ffi::c_void,
    ) -> i32;
}

/// The system's default input device, if there is one.
fn default_input() -> Option<u32> {
    let address = PropertyAddress {
        selector: u32::from_be_bytes(*b"dIn "), // kAudioHardwarePropertyDefaultInputDevice
        scope: u32::from_be_bytes(*b"glob"),
        element: 0,
    };
    let (mut device, mut size) = (0u32, 4u32);
    // kAudioObjectSystemObject is 1.
    // SAFETY: `address` is valid, qualifier is null with 0 length, and `size` matches the 4-byte `device` out-buffer.
    let status = unsafe { AudioObjectGetPropertyData(1, &address, 0, std::ptr::null(), &mut size, (&raw mut device).cast()) };
    (status == 0 && device != 0).then_some(device)
}

pub(super) fn permission() -> MicPermission {
    if lookup_class(c"AVCaptureDevice").is_none() {
        return MicPermission::Restricted;
    }
    // SAFETY: `AVMediaTypeAudio` is an immutable static AVFoundation `NSString *` constant.
    let Some(audio) = (unsafe { NSString::retain_ptr(AVMediaTypeAudio) }) else {
        return MicPermission::Restricted;
    };
    // SAFETY: `audio` is `AVMediaTypeAudio`.
    match unsafe { AVCaptureDevice::authorization_status(&audio) } {
        AVAuthorizationStatus::Authorized => MicPermission::Granted,
        AVAuthorizationStatus::Denied => MicPermission::Denied,
        AVAuthorizationStatus::Restricted => MicPermission::Restricted,
        _ => MicPermission::Undetermined,
    }
}

pub(super) fn request_permission(callback: Box<dyn FnOnce(MicPermission) + Send>) {
    if let Err(e) = preflight() {
        if cfg!(debug_assertions) {
            eprintln!("rune: {e}");
        }
        return callback(MicPermission::Denied);
    }
    let current = permission();
    if lookup_class(c"AVCaptureDevice").is_none() {
        return callback(current);
    }
    // SAFETY: `AVMediaTypeAudio` is an immutable static AVFoundation `NSString *` constant.
    let Some(audio) = (unsafe { NSString::retain_ptr(AVMediaTypeAudio) }) else {
        return callback(current);
    };
    if current != MicPermission::Undetermined {
        return callback(current);
    }
    let callback = Mutex::new(Some(callback));
    let block = RcBlock::new(move |granted: BOOL| {
        invoke_permission_callback(&callback, from_objc_bool(granted));
    });
    // SAFETY: `audio` is `AVMediaTypeAudio`, and `block` captures only `'static` `Send + Sync`
    // state copied by AVFoundation for `requestAccessForMediaType:completionHandler:`.
    unsafe { AVCaptureDevice::request_access(&audio, &block) };
}

pub(super) type PermissionCallback = Box<dyn FnOnce(MicPermission) + Send>;

pub(super) fn invoke_permission_callback(
    callback: &Mutex<Option<PermissionCallback>>,
    granted: bool,
) {
    let taken = lock(callback).take();
    if let Some(callback) = taken {
        let perm = if granted { MicPermission::Granted } else { MicPermission::Denied };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || callback(perm))).ok();
    }
}

/// macOS ends a bundled app that touches the microphone without a usage description; refuse
/// instead. An unbundled binary is attributed to the terminal that ran it.
pub(super) fn preflight() -> Result<(), String> {
    let Some(bundle_cls) = lookup_class(c"NSBundle") else {
        return Ok(());
    };
    // SAFETY: `+[NSBundle mainBundle]` returns a nullable `+0` `NSBundle *`.
    let raw: *mut NSBundle = unsafe { msg_send![bundle_cls, mainBundle] };
    // SAFETY: `raw` is null or the live `NSBundle` singleton.
    let Some(bundle) = (unsafe { Retained::retain_raw(raw) }) else {
        return Ok(());
    };
    if !bundle.bundle_path().to_string().ends_with(".app") {
        return Ok(());
    }
    let key = NSString::from_str("NSMicrophoneUsageDescription");
    match bundle.object_for_info_dictionary_key(&key) {
        Some(_) => Ok(()),
        None => Err("the app's Info.plist has no NSMicrophoneUsageDescription, so macOS won't let it record".into()),
    }
}

/// An AVAudioRecorder for `path`, not yet prepared or recording: no file and no capture.
pub(super) fn make_recorder(path: &Path, opts: &Options) -> Result<Retained<AVAudioRecorder>, String> {
    if lookup_class(c"AVAudioRecorder").is_none() {
        return Err("the system recorder (AVAudioRecorder) is unavailable".into());
    }
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let url = NSURL::file_url_with_path(&NSString::from_str(&path.to_string_lossy()));
    // SAFETY: `AVSampleRateKey` and `AVNumberOfChannelsKey` are immutable static `NSString *` constants exported by AVFoundation.
    let mut entries: Vec<(*const AnyObject, Retained<NSNumber>)> = unsafe {
        vec![
            (AVSampleRateKey, NSNumber::new_f64(opts.sample_rate as f64)),
            (AVNumberOfChannelsKey, NSNumber::new_u32(opts.channels as u32)),
        ]
    };
    // SAFETY: `AVFormatIDKey`, `AVEncoderAudioQualityKey`, and `AVLinearPCM*` are immutable static `NSString *` constants exported by AVFoundation.
    unsafe {
        match opts.format {
            RecordFormat::Aac => {
                entries.push((AVFormatIDKey, NSNumber::new_u32(u32::from_be_bytes(*b"aac "))));
                entries.push((AVEncoderAudioQualityKey, NSNumber::new_u32(0x60))); // AVAudioQualityHigh
            }
            RecordFormat::Wav => {
                entries.push((AVFormatIDKey, NSNumber::new_u32(u32::from_be_bytes(*b"lpcm"))));
                entries.push((AVLinearPCMBitDepthKey, NSNumber::new_u32(16)));
                entries.push((AVLinearPCMIsFloatKey, NSNumber::new_bool(false)));
                entries.push((AVLinearPCMIsBigEndianKey, NSNumber::new_bool(false)));
                entries.push((AVLinearPCMIsNonInterleaved, NSNumber::new_bool(false)));
            }
            RecordFormat::OpusWebM => {
                return Err("Opus/WebM recording isn't supported by AVAudioRecorder on macOS yet; use RecordFormat::Aac or RecordFormat::Wav".into());
            }
        }
    }
    let keys: Vec<*const AnyObject> = entries.iter().map(|(k, _)| *k).collect();
    let values: Vec<*const AnyObject> = entries.iter().map(|(_, v)| v.as_objc_ptr().cast_const()).collect();
    // SAFETY: every key is a static AVFoundation `NSString *` and every value is a live `NSNumber` owned by `entries`.
    let settings = unsafe { NSDictionary::from_pairs(&keys, &values) };
    // SAFETY: `url` is a live file `NSURL` and `settings` maps valid `AVAudioSettings` keys to matching `NSNumber` values.
    unsafe { AVAudioRecorder::with_url_settings(&url, &settings) }.map_err(|e| {
        let msg = e.map_or_else(|| "unknown error".to_owned(), |e| e.localized_description().to_string());
        format!("couldn't record to {}: {msg}", path.display())
    })
}

thread_local! {
    static ON_RECORDER_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) struct Session {
    commands: Sender<Command>,
}

pub(super) enum Command {
    Pause,
    Resume,
    Stop(Sender<Result<f64, String>>),
    Cancel(Sender<()>),
}

pub(super) fn start(shared: &Arc<Shared>, attempt: Attempt, path: &Path, opts: &Options) -> Result<Session, String> {
    let (commands, rx) = mpsc::channel();
    let (weak, path, opts) = (Arc::downgrade(shared), path.to_path_buf(), opts.clone());
    std::thread::Builder::new()
        .name("rune-recorder".into())
        .spawn(move || run(weak, attempt, path, opts, rx))
        .map_err(|e| format!("couldn't start the recorder thread: {e}"))?;
    Ok(Session { commands })
}

pub(super) fn pause(session: &Session) {
    session.commands.send(Command::Pause).ok();
}

pub(super) fn resume(session: &Session) {
    session.commands.send(Command::Resume).ok();
}

fn stop_blocking(session: Session) -> Result<StoppedDevice, String> {
    let (reply, done) = mpsc::channel();
    session.commands.send(Command::Stop(reply)).map_err(|_| "the recording already ended".to_string())?;
    done.recv_timeout(REPLY_PATIENCE)
        .unwrap_or_else(|_| Err("the recorder didn't stop".into()))
        .map(StoppedDevice::from_duration)
}

pub(super) fn stop(_shared: &Arc<Shared>, _attempt: Attempt, session: Session) -> StopOutcome {
    StopOutcome::Ready(stop_blocking(session))
}

/// The last handle dropped: stop and finalize the file (an m4a is unplayable until the
/// recorder writes its index), waiting a bounded time. On the recorder thread itself (the last
/// handle dropped while it reported) waiting would deadlock; dropping the session disconnects
/// it instead, and the thread stops the recorder as soon as its report returns.
pub(super) fn finish(session: Session) {
    if !ON_RECORDER_THREAD.try_with(|on| on.get()).unwrap_or(true) {
        stop_blocking(session).ok();
    }
}

#[cfg(test)]
pub(super) fn mark_recorder_thread() {
    ON_RECORDER_THREAD.set(true);
}

#[cfg(test)]
pub(super) fn idle_session() -> (Session, Receiver<Command>) {
    let (commands, rx) = mpsc::channel();
    (Session { commands }, rx)
}

pub(super) fn cancel(session: Session) {
    let (reply, done) = mpsc::channel();
    if session.commands.send(Command::Cancel(reply)).is_ok() {
        done.recv_timeout(REPLY_PATIENCE).ok();
    }
}

/// Prepares and starts the recorder: (recorder, the input device it started on).
fn open(path: &Path, opts: &Options) -> Result<(Retained<AVAudioRecorder>, Option<u32>), String> {
    let default = default_input().ok_or("no microphone is connected")?;
    let device = match opts.device_id.as_deref() {
        Some(uid) => {
            let found = crate::audio::input::macos::find_input_device_id(uid)
                .ok_or_else(|| format!("input device '{uid}' was not found"))?;
            if found != default {
                return Err(format!(
                    "recording to a non-default device ('{uid}') isn't supported by AVAudioRecorder yet; use AudioInputStream for per-device capture"
                ));
            }
            found
        }
        None => default,
    };
    let recorder = make_recorder(path, opts)?;
    recorder.set_metering_enabled(true);
    if !recorder.prepare_to_record() {
        return Err(format!("couldn't create {}", path.display()));
    }
    if !recorder.record() {
        let _deleted = recorder.delete_recording();
        return Err("couldn't start recording from the microphone".into());
    }
    Ok((recorder, Some(device)))
}

fn run(weak: Weak<Shared>, attempt: Attempt, path: PathBuf, opts: Options, commands: Receiver<Command>) {
    ON_RECORDER_THREAD.set(true);
    let opened = autoreleasepool(|| open(&path, &opts));
    let (recorder, device) = match opened {
        Ok(opened) => opened,
        Err(e) => {
            if let Some(shared) = weak.upgrade() {
                shared.failed(attempt, e);
            }
            return;
        }
    };
    if let Some(shared) = weak.upgrade() {
        shared.began(attempt);
    }
    let recorder = &*recorder;
    let current_time = || -> f64 { recorder.current_time() };
    let stop = || recorder.stop();
    let (mut meter, mut last, mut ticks, mut paused, mut recorded) = (Meter::default(), rune_core::time::now(), 0u32, false, 0f64);
    loop {
        let command = commands.recv_timeout(Recorder::METER_INTERVAL);
        let done = autoreleasepool(|| match command {
            Ok(Command::Pause) => {
                recorded = recorded.max(current_time());
                recorder.pause();
                paused = true;
                false
            }
            Ok(Command::Resume) => {
                let _started = recorder.record();
                (paused, last) = (false, rune_core::time::now());
                false
            }
            Ok(Command::Stop(reply)) => {
                // currentTime reads 0 once stopped.
                recorded = recorded.max(current_time());
                stop();
                reply.send(Ok(recorded)).ok();
                true
            }
            Ok(Command::Cancel(reply)) => {
                stop();
                let _deleted = recorder.delete_recording();
                reply.send(()).ok();
                true
            }
            Err(RecvTimeoutError::Timeout) if paused => false,
            Err(RecvTimeoutError::Timeout) => {
                let Some(shared) = weak.upgrade() else {
                    stop();
                    return true;
                };
                recorder.update_meters();
                let (peak, average, recording) = (
                    recorder.peak_power_for_channel(0),
                    recorder.average_power_for_channel(0),
                    recorder.is_recording(),
                );
                recorded = recorded.max(current_time());
                let now = rune_core::time::now();
                meter.push_db(peak, average, (now - last).as_secs_f64());
                last = now;
                shared.metered(attempt, meter.level());
                ticks += 1;
                let lost = if !recording {
                    Some("recording stopped: the input device went away")
                } else if ticks % DEVICE_CHECK_TICKS == 0 && default_input() != device {
                    Some("the input device changed")
                } else {
                    None
                };
                match lost {
                    Some(reason) => {
                        stop();
                        shared.interrupted(attempt, reason.into(), recorded);
                        true
                    }
                    None => false,
                }
            }
            // Every handle is gone: keep the file.
            Err(RecvTimeoutError::Disconnected) => {
                stop();
                true
            }
        });
        if done {
            break;
        }
    }
}

#[cfg(test)]
#[path = "macos_tests.rs"]
mod tests;
