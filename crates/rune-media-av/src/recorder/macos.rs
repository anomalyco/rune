//! AVAudioRecorder on a thread of its own: it encodes AAC (or writes WAV) and meters the
//! input, so Rune never touches samples. The thread creates, drives and releases the recorder;
//! nothing about it needs the main thread. AVCaptureDevice reports and asks for microphone
//! access. CoreAudio's default input device is watched for changes.

#![allow(unsafe_code)]

use super::container::{AudioSink, WavFileWriter, create_output_file};
use super::control::{StopOutcome, StoppedDevice};
use super::meter::Meter;
use super::pcm;
use super::{MicPermission, Options, RecordFormat, Recorder, RecorderError, Shared};

pub(super) const IS_SUPPORTED: bool = true;
use crate::audio::{AudioInputConfig, AudioInputStream};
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
pub(super) fn preflight() -> Result<(), RecorderError> {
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
        None => Err(RecorderError::PermissionDenied(
            "the app's Info.plist has no NSMicrophoneUsageDescription, so macOS won't let it record".into(),
        )),
    }
}

/// An AVAudioRecorder for `path`, not yet prepared or recording: no file and no capture.
pub(super) fn make_recorder(path: &Path, opts: &Options) -> Result<Retained<AVAudioRecorder>, RecorderError> {
    if lookup_class(c"AVAudioRecorder").is_none() {
        return Err(RecorderError::Unsupported("the system recorder (AVAudioRecorder) is unavailable".into()));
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
                return Err(RecorderError::Unsupported(
                    "Opus/WebM recording isn't supported by AVAudioRecorder on macOS yet; use RecordFormat::Aac or RecordFormat::Wav".into(),
                ));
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
        RecorderError::Io(format!("couldn't record to {}: {msg}", path.display()))
    })
}

thread_local! {
    static ON_RECORDER_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) enum Session {
    Av(Sender<Command>),
    Pcm(pcm::Session),
}

pub(super) enum Command {
    Pause,
    Resume,
    Stop(Sender<Result<f64, RecorderError>>),
    Cancel(Sender<()>),
}

fn open_pcm_session(
    path: Option<&Path>,
    opts: &Options,
) -> Result<(AudioInputStream, Box<dyn AudioSink>), RecorderError> {
    let capture_rate = opts.sample_rate;
    let channels = opts.channels.clamp(1, 2);
    let mut cfg = AudioInputConfig::new(capture_rate, channels)
        .buffer_duration(Duration::from_millis(500));
    if let Some(id) = opts.device_id.as_deref() {
        cfg = cfg.device_id(id);
    }
    let stream = AudioInputStream::open(cfg)
        .map_err(|err| RecorderError::from_input(err, opts.device_id.as_deref()))?;
    let sink: Box<dyn AudioSink> = match path {
        Some(p) => Box::new(WavFileWriter::create_with_privacy(p, capture_rate, channels, opts.private_file)?),
        None => Box::new(WavFileWriter::create_memory(capture_rate, channels)),
    };
    Ok((stream, sink))
}

fn enforce_private_file(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    if let Ok(file) = std::fs::File::open(path) {
        file.set_permissions(std::fs::Permissions::from_mode(0o600)).ok();
    }
}

pub(super) fn start(
    shared: &Arc<Shared>,
    attempt: Attempt,
    path: Option<&Path>,
    opts: &Options,
) -> Result<Session, RecorderError> {
    match opts.format {
        RecordFormat::OpusWebM => {
            return Err(RecorderError::Unsupported(
                "Opus/WebM recording isn't supported by AVAudioRecorder on macOS yet; use RecordFormat::Aac or RecordFormat::Wav".into(),
            ));
        }
        RecordFormat::Aac if path.is_none() => {
            return Err(RecorderError::Unsupported(
                "in-memory AAC recording isn't supported on macOS; use RecordFormat::Wav".into(),
            ));
        }
        RecordFormat::Wav if path.is_none() || opts.private_file || opts.max_duration.is_some() => {
            let path_owned = path.map(Path::to_path_buf);
            let path_for_pcm = path_owned.clone();
            let opts_owned = opts.clone();
            let max_duration = opts.max_duration;
            let session = pcm::start_with(shared, attempt, path_for_pcm, max_duration, move || {
                open_pcm_session(path_owned.as_deref(), &opts_owned)
            })?;
            return Ok(Session::Pcm(session));
        }
        RecordFormat::Aac | RecordFormat::Wav => {}
    }
    let path = path
        .ok_or_else(|| {
            RecorderError::Unsupported("in-memory recording requires RecordFormat::Wav on macOS".into())
        })?
        .to_path_buf();
    let (commands, rx) = mpsc::channel();
    let (weak, opts) = (Arc::downgrade(shared), opts.clone());
    std::thread::Builder::new()
        .name("rune-recorder".into())
        .spawn(move || run(weak, attempt, path, opts, rx))
        .map_err(|e| RecorderError::Backend(format!("couldn't start the recorder thread: {e}")))?;
    Ok(Session::Av(commands))
}

pub(super) fn pause(session: &Session) {
    match session {
        Session::Av(commands) => {
            commands.send(Command::Pause).ok();
        }
        Session::Pcm(s) => pcm::pause(s),
    }
}

pub(super) fn resume(session: &Session) {
    match session {
        Session::Av(commands) => {
            commands.send(Command::Resume).ok();
        }
        Session::Pcm(s) => pcm::resume(s),
    }
}

fn stop_blocking(session: Session) -> Result<StoppedDevice, RecorderError> {
    match session {
        Session::Av(commands) => {
            let (reply, done) = mpsc::channel();
            commands
                .send(Command::Stop(reply))
                .map_err(|_| RecorderError::Backend("the recording already ended".to_string()))?;
            done.recv_timeout(REPLY_PATIENCE)
                .unwrap_or_else(|_| Err(RecorderError::Backend("the recorder didn't stop".into())))
                .map(StoppedDevice::from_duration)
        }
        Session::Pcm(s) => pcm::stop(s),
    }
}

pub(super) fn stop(_shared: &Arc<Shared>, _attempt: Attempt, session: Session) -> StopOutcome {
    StopOutcome::Ready(stop_blocking(session))
}

/// The last handle dropped: stop and finalize the file (an m4a is unplayable until the
/// recorder writes its index), waiting a bounded time. On the recorder thread itself (the last
/// handle dropped while it reported) waiting would deadlock; dropping the session disconnects
/// it instead, and the thread stops the recorder as soon as its report returns.
pub(super) fn finish(session: Session) {
    match session {
        Session::Av(commands) => {
            if !ON_RECORDER_THREAD.try_with(|on| on.get()).unwrap_or(true) {
                stop_blocking(Session::Av(commands)).ok();
            }
        }
        Session::Pcm(s) => pcm::finish(s),
    }
}

#[cfg(test)]
pub(super) fn mark_recorder_thread() {
    ON_RECORDER_THREAD.set(true);
}

#[cfg(test)]
pub(super) fn idle_session() -> (Session, Receiver<Command>) {
    let (commands, rx) = mpsc::channel();
    (Session::Av(commands), rx)
}

pub(super) fn cancel(session: Session) {
    match session {
        Session::Av(commands) => {
            let (reply, done) = mpsc::channel();
            if commands.send(Command::Cancel(reply)).is_ok() {
                done.recv_timeout(REPLY_PATIENCE).ok();
            }
        }
        Session::Pcm(s) => pcm::cancel(s),
    }
}

/// Prepares and starts the recorder: (recorder, the input device it started on).
fn open(path: &Path, opts: &Options) -> Result<(Retained<AVAudioRecorder>, Option<u32>), RecorderError> {
    let default = default_input()
        .ok_or_else(|| RecorderError::DeviceNotFound("no microphone is connected".into()))?;
    let device = match opts.device_id.as_deref() {
        Some(uid) => {
            let found = crate::audio::input::macos::find_input_device_id(uid)
                .ok_or_else(|| RecorderError::DeviceNotFound(format!("input device '{uid}' was not found")))?;
            if found != default {
                return Err(RecorderError::Unsupported(format!(
                    "recording to a non-default device ('{uid}') isn't supported by AVAudioRecorder yet; use AudioInputStream for per-device capture"
                )));
            }
            found
        }
        None => default,
    };
    let precreated = if opts.private_file {
        let existed = path.exists();
        if let Err(e) = create_output_file(path, true) {
            return Err(RecorderError::Io(format!("couldn't write {}: {e}", path.display())));
        }
        !existed
    } else {
        false
    };
    let recorder = match make_recorder(path, opts) {
        Ok(recorder) => recorder,
        Err(e) => {
            if precreated {
                std::fs::remove_file(path).ok();
            }
            return Err(e);
        }
    };
    recorder.set_metering_enabled(true);
    if !recorder.prepare_to_record() {
        if precreated {
            std::fs::remove_file(path).ok();
        }
        return Err(RecorderError::Io(format!("couldn't create {}", path.display())));
    }
    if opts.private_file {
        enforce_private_file(path);
    }
    if !recorder.record() {
        let _deleted = recorder.delete_recording();
        if precreated {
            std::fs::remove_file(path).ok();
        }
        return Err(RecorderError::Backend("couldn't start recording from the microphone".into()));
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
    let max_secs = opts.max_duration.map(|d| d.as_secs_f64());
    if max_secs == Some(0.0) {
        autoreleasepool(|| stop());
        if opts.private_file {
            enforce_private_file(&path);
        }
        if let Some(shared) = weak.upgrade() {
            shared.stopped(attempt, Ok(StoppedDevice::from_duration(0.0)));
        }
        return;
    }
    let (mut meter, mut last, mut ticks, mut paused, mut recorded) = (Meter::default(), rune_core::time::now(), 0u32, false, 0f64);
    loop {
        let timeout = if paused {
            Recorder::METER_INTERVAL
        } else if let Some(limit) = max_secs {
            let remaining = (limit - recorded).max(0.0);
            if remaining.is_finite() {
                Duration::from_secs_f64(remaining.min(Recorder::METER_INTERVAL.as_secs_f64()))
            } else {
                Recorder::METER_INTERVAL
            }
        } else {
            Recorder::METER_INTERVAL
        };
        let command = commands.recv_timeout(timeout);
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
                if opts.private_file {
                    enforce_private_file(&path);
                }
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
                if let Some(limit) = max_secs && recorded >= limit {
                    stop();
                    if opts.private_file {
                        enforce_private_file(&path);
                    }
                    shared.stopped(attempt, Ok(StoppedDevice::from_duration(limit)));
                    return true;
                }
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
                        if opts.private_file {
                            enforce_private_file(&path);
                        }
                        shared.interrupted(attempt, RecorderError::DeviceLost(reason.into()), recorded);
                        true
                    }
                    None => false,
                }
            }
            // Every handle is gone: keep the file.
            Err(RecvTimeoutError::Disconnected) => {
                stop();
                if opts.private_file {
                    enforce_private_file(&path);
                }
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
