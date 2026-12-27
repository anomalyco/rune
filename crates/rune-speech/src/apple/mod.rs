//! Apple (`macOS` and `iOS`) text-to-speech backend via `AVSpeechSynthesizer`.

#![allow(unsafe_code)]

mod delegate;
#[cfg(target_os = "ios")]
mod session;

use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rune_objc::{AnyObject, BOOL, NSString, Retained, autoreleasepool, lookup_class, msg_send};

use crate::machine::{SpeechBackend, SpeechSink};
use crate::model::{
    SpeechError, SpeechOptions, SpeechVoice, SpeechVoiceQuality, UtteranceId,
};
use crate::utf16::Utf16Map;
use crate::voice_catalog::VoiceCatalog;

/// `AVSpeechBoundaryImmediate = 0`.
const AV_SPEECH_BOUNDARY_IMMEDIATE: isize = 0;

#[link(name = "System", kind = "dylib")]
unsafe extern "C" {
    fn pthread_main_np() -> std::ffi::c_int;
}

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static AVSpeechUtteranceMinimumSpeechRate: f32;
    static AVSpeechUtteranceDefaultSpeechRate: f32;
    static AVSpeechUtteranceMaximumSpeechRate: f32;
}

/// Owns the Objective-C `AVSpeechSynthesizer` and `RuneSpeechDelegate` pair.
///
/// Created, messaged, and dropped strictly on Apple's main thread/queue.
struct SynthPair {
    synth: Retained<AnyObject>,
    /// Kept retained for the synthesizer's lifetime because `AVSpeechSynthesizer.delegate` is weak.
    _delegate: Retained<AnyObject>,
    delegate_ptr: usize,
}

// SAFETY: Every creation, message send, and drop of `SynthPair` is routed through
// `run_on_main_or_inline` (verified via `pthread_main_np() != 0`), so no Objective-C
// pointer inside `SynthPair` is ever accessed or released off the main thread.
unsafe impl Send for SynthPair {}
// SAFETY: All access to `SynthPair` occurs strictly on the single main thread/queue.
unsafe impl Sync for SynthPair {}

struct SynthSlot {
    pair: Mutex<Option<Arc<SynthPair>>>,
    delegate_ptr: AtomicUsize,
    shut_down: AtomicBool,
}

pub(crate) struct AppleBackend {
    slot: Arc<SynthSlot>,
    sink: SpeechSink,
    voices: Arc<VoiceCatalog>,
    #[cfg(target_os = "ios")]
    session: Arc<session::IosSessionController>,
    available: bool,
}

impl AppleBackend {
    pub(crate) fn new(sink: SpeechSink) -> Arc<dyn SpeechBackend> {
        // `lookup_class` is a thread-safe read of the Objective-C runtime class table.
        let available = lookup_class(c"AVSpeechSynthesizer").is_some();
        let slot = Arc::new(SynthSlot {
            pair: Mutex::new(None),
            delegate_ptr: AtomicUsize::new(0),
            shut_down: AtomicBool::new(false),
        });
        let voices = Arc::new(VoiceCatalog::new(!available));

        if available {
            let init_slot = slot.clone();
            let init_sink = sink.clone();
            run_on_main_or_inline(move || {
                if init_slot.shut_down.load(Ordering::Acquire) {
                    return;
                }
                let _synth = ensure_synth_on_main(&init_slot, &init_sink);
            });
            schedule_voice_load(&voices, &slot, &sink);
        }

        #[cfg(target_os = "ios")]
        let session = Arc::new(session::IosSessionController::new());
        #[cfg(target_os = "ios")]
        if available {
            let int_slot = slot.clone();
            let int_sink = sink.clone();
            let int_session = session.clone();
            session.install_interruption_observer(move || {
                if int_slot.shut_down.load(Ordering::Acquire) {
                    return;
                }
                int_sink.on_interrupted();
                int_session.release();
                let slot = int_slot.clone();
                run_on_main_or_inline(move || {
                    let pair = slot.pair.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let Some(pair) = pair else {
                        return;
                    };
                    autoreleasepool(|| {
                        // SAFETY: Running on the main thread; `pair.synth` is a live `AVSpeechSynthesizer`.
                        let _: BOOL = unsafe {
                            msg_send![&*pair.synth, pauseSpeakingAtBoundary: AV_SPEECH_BOUNDARY_IMMEDIATE]
                        };
                    });
                });
            });
        }

        Arc::new(Self {
            slot,
            sink,
            voices,
            #[cfg(target_os = "ios")]
            session,
            available,
        })
    }
}

impl SpeechBackend for AppleBackend {
    fn is_available(&self) -> bool {
        self.available
    }

    fn voices(&self) -> Arc<[SpeechVoice]> {
        self.voices.voices()
    }

    fn voices_loaded(&self) -> bool {
        self.voices.is_loaded()
    }

    fn refresh_voices(&self) {
        if !self.available {
            return;
        }
        schedule_voice_load(&self.voices, &self.slot, &self.sink);
    }

    fn speak_utterance(
        &self,
        id: UtteranceId,
        text: &str,
        options: &SpeechOptions,
    ) -> Result<(), SpeechError> {
        if !self.available {
            return Err(SpeechError::Unavailable(
                "AVSpeechSynthesizer class is unavailable".into(),
            ));
        }
        let slot = self.slot.clone();
        let sink = self.sink.clone();
        let text_owned = text.to_owned();
        let opts = options.clone();
        #[cfg(target_os = "ios")]
        {
            let session = self.session.clone();
            let policy = opts.audio_session_policy();
            self.session.acquire_then(policy, move |token| {
                if slot.shut_down.load(Ordering::Acquire) || !session.is_current(token) {
                    return;
                }
                run_on_main_or_inline(move || {
                    if slot.shut_down.load(Ordering::Acquire) || !session.is_current(token) {
                        return;
                    }
                    let Some(pair) = ensure_synth_on_main(&slot, &sink) else {
                        sink.on_failed(
                            id,
                            SpeechError::Unavailable("AVSpeechSynthesizer initialization failed".into()),
                        );
                        return;
                    };
                    if let Err(err) = speak_on_synth(&pair, id, &text_owned, &opts) {
                        sink.on_failed(id, err);
                    }
                });
            });
        }
        #[cfg(not(target_os = "ios"))]
        run_on_main_or_inline(move || {
            if slot.shut_down.load(Ordering::Acquire) {
                return;
            }
            let Some(pair) = ensure_synth_on_main(&slot, &sink) else {
                sink.on_failed(
                    id,
                    SpeechError::Unavailable("AVSpeechSynthesizer initialization failed".into()),
                );
                return;
            };
            if let Err(err) = speak_on_synth(&pair, id, &text_owned, &opts) {
                sink.on_failed(id, err);
            }
        });
        Ok(())
    }

    fn pause(&self) -> Result<(), SpeechError> {
        if !self.available {
            return Err(SpeechError::Unavailable(
                "AVSpeechSynthesizer class is unavailable".into(),
            ));
        }
        let slot = self.slot.clone();
        run_on_main_or_inline(move || {
            let pair = slot.pair.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let Some(pair) = pair else {
                return;
            };
            autoreleasepool(|| {
                // SAFETY: Running on the main thread; `pair.synth` is a live `AVSpeechSynthesizer`.
                let _: BOOL = unsafe {
                    msg_send![&*pair.synth, pauseSpeakingAtBoundary: AV_SPEECH_BOUNDARY_IMMEDIATE]
                };
            });
        });
        #[cfg(target_os = "ios")]
        self.session.release();
        Ok(())
    }

    fn resume(&self) -> Result<(), SpeechError> {
        if !self.available {
            return Err(SpeechError::Unavailable(
                "AVSpeechSynthesizer class is unavailable".into(),
            ));
        }
        let slot = self.slot.clone();
        #[cfg(target_os = "ios")]
        {
            let session = self.session.clone();
            self.session.reacquire_then(move |token| {
                if slot.shut_down.load(Ordering::Acquire) || !session.is_current(token) {
                    return;
                }
                run_on_main_or_inline(move || {
                    if slot.shut_down.load(Ordering::Acquire) || !session.is_current(token) {
                        return;
                    }
                    let pair = slot.pair.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let Some(pair) = pair else {
                        return;
                    };
                    autoreleasepool(|| {
                        // SAFETY: Running on the main thread; `pair.synth` is a live `AVSpeechSynthesizer`.
                        let _: BOOL = unsafe { msg_send![&*pair.synth, continueSpeaking] };
                    });
                });
            });
        }
        #[cfg(not(target_os = "ios"))]
        run_on_main_or_inline(move || {
            let pair = slot.pair.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let Some(pair) = pair else {
                return;
            };
            autoreleasepool(|| {
                // SAFETY: Running on the main thread; `pair.synth` is a live `AVSpeechSynthesizer`.
                let _: BOOL = unsafe { msg_send![&*pair.synth, continueSpeaking] };
            });
        });
        Ok(())
    }

    fn stop(&self) {
        if !self.available {
            return;
        }
        #[cfg(target_os = "ios")]
        self.session.release();
        let slot = self.slot.clone();
        run_on_main_or_inline(move || {
            let pair = slot.pair.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let Some(pair) = pair else {
                return;
            };
            delegate::clear_utterances(pair.delegate_ptr);
            autoreleasepool(|| {
                // SAFETY: Running on the main thread; `pair.synth` is a live `AVSpeechSynthesizer`.
                let _: BOOL = unsafe {
                    msg_send![&*pair.synth, stopSpeakingAtBoundary: AV_SPEECH_BOUNDARY_IMMEDIATE]
                };
            });
        });
    }

    fn on_idle(&self) {
        #[cfg(target_os = "ios")]
        self.session.release();
    }

    fn shutdown(&self) {
        self.slot.shut_down.store(true, Ordering::Release);
        self.voices.shutdown();
        #[cfg(target_os = "ios")]
        self.session.shutdown();
        let dptr = self.slot.delegate_ptr.swap(0, Ordering::AcqRel);
        if dptr != 0 {
            delegate::unregister_delegate(dptr);
        }
        let slot = self.slot.clone();
        run_on_main_or_inline(move || {
            let taken = slot.pair.lock().unwrap_or_else(|e| e.into_inner()).take();
            let Some(pair) = taken else {
                return;
            };
            delegate::unregister_delegate(pair.delegate_ptr);
            autoreleasepool(|| {
                // SAFETY: Running on the main thread; `pair.synth` is a live `AVSpeechSynthesizer`.
                // Detaching its delegate and stopping speech before release prevents late callbacks.
                unsafe {
                    let _: () = msg_send![&*pair.synth, setDelegate: ptr::null_mut::<AnyObject>()];
                    let _: BOOL = msg_send![
                        &*pair.synth,
                        stopSpeakingAtBoundary: AV_SPEECH_BOUNDARY_IMMEDIATE
                    ];
                }
            });
            drop(pair);
        });
    }
}

fn is_main_thread() -> bool {
    // SAFETY: `pthread_main_np` takes no arguments and is safe to call from any thread on Darwin.
    unsafe { pthread_main_np() != 0 }
}

fn run_on_main_or_inline(f: impl FnOnce() + Send + 'static) {
    if is_main_thread() {
        f();
    } else {
        rune_core::main_queue::on_main(f);
    }
}

/// Initializes `AVSpeechSynthesizer` and its delegate on the main thread if not yet created.
fn ensure_synth_on_main(slot: &SynthSlot, sink: &SpeechSink) -> Option<Arc<SynthPair>> {
    debug_assert!(is_main_thread());
    if slot.shut_down.load(Ordering::Acquire) {
        return None;
    }
    if let Some(existing) = slot.pair.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return Some(existing);
    }
    let created = create_synthesizer_on_main(sink)?;
    let dptr = created.delegate_ptr;
    let arc = Arc::new(created);
    let mut guard = slot.pair.lock().unwrap_or_else(|e| e.into_inner());
    if slot.shut_down.load(Ordering::Acquire) {
        drop(guard);
        delegate::unregister_delegate(dptr);
        // SAFETY: Running on the main thread; detach delegate before dropping `arc`.
        unsafe {
            let _: () = msg_send![&*arc.synth, setDelegate: ptr::null_mut::<AnyObject>()];
        }
        return None;
    }
    slot.delegate_ptr.store(dptr, Ordering::Release);
    *guard = Some(arc.clone());
    Some(arc)
}

fn create_synthesizer_on_main(sink: &SpeechSink) -> Option<SynthPair> {
    debug_assert!(is_main_thread());
    autoreleasepool(|| {
        let synth_cls = lookup_class(c"AVSpeechSynthesizer")?;
        // SAFETY: Running on the main thread; `AVSpeechSynthesizer` and `RuneSpeechDelegate`
        // respond to `new`, each returning a `+1` retained instance (or null).
        let (synth, delegate) = unsafe {
            let synth_raw: *mut AnyObject = msg_send![synth_cls, new];
            let delegate_raw: *mut AnyObject = msg_send![delegate::delegate_class(), new];
            (Retained::from_retained(synth_raw), Retained::from_retained(delegate_raw))
        };
        let (synth, delegate) = (synth?, delegate?);
        let delegate_ptr = delegate.as_ptr() as usize;
        delegate::register_delegate(delegate_ptr, sink.clone());
        // SAFETY: Both `synth` and `delegate` are live retained Objective-C objects on the main thread.
        unsafe {
            let _: () = msg_send![&*synth, setDelegate: delegate.as_ptr()];
        }
        Some(SynthPair { synth, _delegate: delegate, delegate_ptr })
    })
}

fn speak_on_synth(
    pair: &SynthPair,
    id: UtteranceId,
    text: &str,
    options: &SpeechOptions,
) -> Result<(), SpeechError> {
    debug_assert!(is_main_thread());
    autoreleasepool(|| {
        let utt_cls = lookup_class(c"AVSpeechUtterance")
            .ok_or_else(|| SpeechError::Unavailable("AVSpeechUtterance unavailable".into()))?;
        let ns_text = NSString::from_str(text);
        // SAFETY: `utt_cls` is `AVSpeechUtterance` and `ns_text` is a live `NSString`;
        // `speechUtteranceWithString:` returns an autoreleased (`+0`) instance (or null).
        let utterance = unsafe {
            let raw: *mut AnyObject =
                msg_send![utt_cls, speechUtteranceWithString: ns_text.as_objc_ptr()];
            Retained::retain_raw(raw)
        };
        let utterance = utterance
            .ok_or_else(|| SpeechError::Backend("failed to create AVSpeechUtterance".into()))?;

        let rate = map_rate_to_apple(options.rate_value());
        let pitch = options.pitch_value();
        let volume = options.volume_value();

        // SAFETY: `utterance` is a live `AVSpeechUtterance`; setters accept `f32`.
        unsafe {
            let _: () = msg_send![&*utterance, setRate: rate];
            let _: () = msg_send![&*utterance, setPitchMultiplier: pitch];
            let _: () = msg_send![&*utterance, setVolume: volume];
        }

        if let Some(voice_cls) = lookup_class(c"AVSpeechSynthesisVoice") {
            let voice_ptr: *mut AnyObject = if let Some(voice_id) = options.voice_id() {
                let ns_id = NSString::from_str(voice_id);
                // SAFETY: `voice_cls` is `AVSpeechSynthesisVoice`, `ns_id` is a live `NSString`.
                unsafe { msg_send![voice_cls, voiceWithIdentifier: ns_id.as_objc_ptr()] }
            } else if let Some(lang) = options.language_tag() {
                let ns_lang = NSString::from_str(lang);
                // SAFETY: `voice_cls` is `AVSpeechSynthesisVoice`, `ns_lang` is a live `NSString`.
                unsafe { msg_send![voice_cls, voiceWithLanguage: ns_lang.as_objc_ptr()] }
            } else {
                ptr::null_mut()
            };
            if !voice_ptr.is_null() {
                // SAFETY: `utterance` and `voice_ptr` are live objects in this autorelease pool.
                unsafe {
                    let _: () = msg_send![&*utterance, setVoice: voice_ptr];
                }
            }
        }

        let utt_ptr = utterance.as_ptr() as usize;
        delegate::register_utterance(pair.delegate_ptr, utt_ptr, id, Utf16Map::new(text));

        // SAFETY: `pair.synth` and `utterance` are live on the main thread; `AVSpeechSynthesizer`
        // retains `utterance`.
        unsafe {
            let _: () = msg_send![&*pair.synth, speakUtterance: utterance.as_ptr()];
        }
        Ok(())
    })
}

fn schedule_voice_load(
    voices: &Arc<VoiceCatalog>,
    slot: &Arc<SynthSlot>,
    sink: &SpeechSink,
) {
    let slot = slot.clone();
    let sink = sink.clone();
    voices.request_load(enumerate_voices, move || {
        if !slot.shut_down.load(Ordering::Acquire) {
            sink.on_voices_changed();
        }
    });
}

/// Enumerates installed `AVSpeechSynthesisVoice` entries on a background thread.
///
/// `AVSpeechSynthesisVoice` is `NS_SWIFT_SENDABLE` and this function never touches
/// `AVSpeechSynthesizer` or `AVSpeechUtterance`; all returned Objective-C objects stay
/// confined to the local autorelease pool and only owned Rust strings leave it.
fn enumerate_voices() -> Arc<[SpeechVoice]> {
    autoreleasepool(|| {
        let Some(voice_cls) = lookup_class(c"AVSpeechSynthesisVoice") else {
            return Arc::from([]);
        };
        // SAFETY: `speechVoices` and `voiceWithLanguage:nil` are class methods on
        // `AVSpeechSynthesisVoice` returning autoreleased Foundation objects.
        unsafe {
            let default_voice: *mut AnyObject =
                msg_send![voice_cls, voiceWithLanguage: ptr::null::<AnyObject>()];
            let default_id = if default_voice.is_null() {
                None
            } else {
                let id_obj: *mut AnyObject = msg_send![default_voice, identifier];
                delegate::nsstring_to_string(id_obj)
            };

            let list: *mut AnyObject = msg_send![voice_cls, speechVoices];
            if list.is_null() {
                return Arc::from([]);
            }
            let count: usize = msg_send![list, count];
            let mut out = Vec::with_capacity(count);
            for idx in 0..count {
                let v: *mut AnyObject = msg_send![list, objectAtIndex: idx];
                if v.is_null() {
                    continue;
                }
                let id_obj: *mut AnyObject = msg_send![v, identifier];
                let name_obj: *mut AnyObject = msg_send![v, name];
                let lang_obj: *mut AnyObject = msg_send![v, language];
                let quality_raw: isize = msg_send![v, quality];

                let id = delegate::nsstring_to_string(id_obj).unwrap_or_default();
                let name = delegate::nsstring_to_string(name_obj).unwrap_or_default();
                let language = delegate::nsstring_to_string(lang_obj).unwrap_or_default();
                if id.is_empty() && name.is_empty() {
                    continue;
                }
                let quality = map_voice_quality(quality_raw);
                let is_default = default_id.as_deref() == Some(id.as_str());
                out.push(
                    SpeechVoice::new(id, name, language)
                        .quality(quality)
                        .is_default(is_default)
                        .local_service(true),
                );
            }
            Arc::from(out)
        }
    })
}

/// Maps `AVSpeechSynthesisVoiceQuality` (`1 = Default`, `2 = Enhanced`, `3 = Premium`).
fn map_voice_quality(raw: isize) -> SpeechVoiceQuality {
    match raw {
        2 => SpeechVoiceQuality::Enhanced,
        3 => SpeechVoiceQuality::Premium,
        _ => SpeechVoiceQuality::Standard,
    }
}

/// Piecewise rate mapping from `0.1..=4.0` (`1.0` -> `AVSpeechUtteranceDefaultSpeechRate`).
fn map_rate_to_apple(rate: f32) -> f32 {
    // SAFETY: `AVSpeechUtterance*SpeechRate` are immutable static `f32` constants exported by AVFoundation.
    let (min_r, def_r, max_r) = unsafe {
        (
            AVSpeechUtteranceMinimumSpeechRate,
            AVSpeechUtteranceDefaultSpeechRate,
            AVSpeechUtteranceMaximumSpeechRate,
        )
    };
    let mapped = if rate <= 1.0 {
        let t = ((rate - 0.1) / 0.9).clamp(0.0, 1.0);
        min_r + t * (def_r - min_r)
    } else {
        let t = (rate.log2() / 2.0).clamp(0.0, 1.0);
        def_r + t * (max_r - def_r)
    };
    mapped.clamp(min_r, max_r)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::{Speech, SpeechEvent, SpeechOptions, SpeechState};

    #[test]
    fn macos_avspeech_synthesizer_silent_speak_stop_and_drop() {
        let speech = Speech::new();
        assert!(
            speech.is_available(),
            "AVSpeechSynthesizer should be available on macOS"
        );
        for v in speech.voices().iter() {
            assert!(!v.id.is_empty() || !v.name.is_empty());
        }
        assert_eq!(speech.state(), SpeechState::Idle);

        // Speak a short silent utterance (volume 0.0) and verify active state + stop/cancel.
        let silent = SpeechOptions::new().volume(0.0).rate(1.0);
        let id1 = speech.speak("hello macos", &silent);
        assert!(speech.is_active());
        assert_eq!(speech.state(), SpeechState::Speaking);
        assert_eq!(speech.active_utterance(), Some(id1));

        speech.stop();
        assert_eq!(speech.state(), SpeechState::Idle);
        assert!(!speech.is_active());
        let events = speech.take_events();
        assert!(events.contains(&SpeechEvent::Cancelled { id: id1 }));

        // Start a second silent utterance and drop `Speech` while active to verify clean teardown.
        let id2 = speech.speak("teardown check", &silent);
        assert_eq!(speech.active_utterance(), Some(id2));
        drop(speech);
    }

    #[test]
    fn macos_voices_load_off_main_thread() {
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(4);
        let speech = Speech::with_waker(Arc::new(move || {
            let _ok = tx.try_send(()).is_ok();
        }));
        assert!(speech.is_available());
        let deadline = std::time::Duration::from_secs(10);
        let start = rune_core::time::now();
        loop {
            if speech.take_events().contains(&SpeechEvent::VoicesChanged) {
                break;
            }
            let remaining = deadline.saturating_sub(start.elapsed());
            assert!(!remaining.is_zero(), "timed out waiting for background voice listing");
            let _ok = rx.recv_timeout(remaining).is_ok();
        }
        assert!(speech.voices_loaded());
        for v in speech.voices().iter() {
            assert!(!v.id.is_empty() || !v.name.is_empty());
        }
    }

    #[test]
    fn apple_rate_and_quality_mapping() {
        // SAFETY: Immutable static `f32` constants exported by AVFoundation.
        let (min_r, def_r, max_r) = unsafe {
            (
                AVSpeechUtteranceMinimumSpeechRate,
                AVSpeechUtteranceDefaultSpeechRate,
                AVSpeechUtteranceMaximumSpeechRate,
            )
        };
        assert!((map_rate_to_apple(1.0) - def_r).abs() < 1e-5);
        assert!((map_rate_to_apple(0.1) - min_r).abs() < 1e-5);
        assert!((map_rate_to_apple(4.0) - max_r).abs() < 1e-5);
        assert_eq!(map_voice_quality(1), SpeechVoiceQuality::Standard);
        assert_eq!(map_voice_quality(2), SpeechVoiceQuality::Enhanced);
        assert_eq!(map_voice_quality(3), SpeechVoiceQuality::Premium);
    }
}