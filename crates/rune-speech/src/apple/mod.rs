//! Apple (`macOS` and `iOS`) text-to-speech backend via `AVSpeechSynthesizer`.

#![allow(unsafe_code)]

mod delegate;

use std::ptr;
use std::sync::{Arc, Mutex};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{class, msg_send};
use objc2_foundation::NSString;

use crate::machine::{SpeechBackend, SpeechSink};
use crate::model::{
    SpeechError, SpeechOptions, SpeechVoice, SpeechVoiceQuality, UtteranceId,
};
use crate::utf16::Utf16Map;

/// `AVSpeechBoundaryImmediate = 0`.
const AV_SPEECH_BOUNDARY_IMMEDIATE: isize = 0;

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static AVSpeechUtteranceMinimumSpeechRate: f32;
    static AVSpeechUtteranceDefaultSpeechRate: f32;
    static AVSpeechUtteranceMaximumSpeechRate: f32;
}

struct SynthPair {
    synth: Retained<AnyObject>,
    delegate: Retained<AnyObject>,
    delegate_ptr: usize,
}

// SAFETY: `AVSpeechSynthesizer` and `RuneSpeechDelegate` are Objective-C reference-counted
// objects whose methods are dispatched on Apple's main dispatch queue.
unsafe impl Send for SynthPair {}
// SAFETY: Objective-C messaging to `AVSpeechSynthesizer` is serialized on the main queue.
unsafe impl Sync for SynthPair {}

struct SynthSlot {
    pair: Mutex<Option<Arc<SynthPair>>>,
}

pub(crate) struct AppleBackend {
    slot: Arc<SynthSlot>,
    sink: SpeechSink,
    voices: Mutex<Arc<[SpeechVoice]>>,
    available: bool,
}

impl AppleBackend {
    pub(crate) fn new(sink: SpeechSink) -> Arc<dyn SpeechBackend> {
        let pair = create_synthesizer(&sink);
        let available = pair.is_some();
        let initial_voices = if available {
            enumerate_voices()
        } else {
            Arc::from([])
        };
        Arc::new(Self {
            slot: Arc::new(SynthSlot { pair: Mutex::new(pair.map(Arc::new)) }),
            sink,
            voices: Mutex::new(initial_voices),
            available,
        })
    }
}

impl SpeechBackend for AppleBackend {
    fn is_available(&self) -> bool {
        self.available
    }

    fn voices(&self) -> Arc<[SpeechVoice]> {
        self.voices.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn refresh_voices(&self) {
        if !self.available {
            return;
        }
        let refreshed = enumerate_voices();
        *self.voices.lock().unwrap_or_else(|e| e.into_inner()) = refreshed;
        self.sink.on_voices_changed();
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
        run_on_main_or_inline(move || {
            let pair = slot.pair.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let Some(pair) = pair else {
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
            autoreleasepool(|_| {
                // SAFETY: `pair.synth` is a live `AVSpeechSynthesizer`.
                let _: bool = unsafe {
                    msg_send![&*pair.synth, pauseSpeakingAtBoundary: AV_SPEECH_BOUNDARY_IMMEDIATE]
                };
            });
        });
        Ok(())
    }

    fn resume(&self) -> Result<(), SpeechError> {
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
            autoreleasepool(|_| {
                // SAFETY: `pair.synth` is a live `AVSpeechSynthesizer`.
                let _: bool = unsafe { msg_send![&*pair.synth, continueSpeaking] };
            });
        });
        Ok(())
    }

    fn stop(&self) {
        if !self.available {
            return;
        }
        let slot = self.slot.clone();
        run_on_main_or_inline(move || {
            let pair = slot.pair.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let Some(pair) = pair else {
                return;
            };
            delegate::clear_utterances(pair.delegate_ptr);
            autoreleasepool(|_| {
                // SAFETY: `pair.synth` is a live `AVSpeechSynthesizer`.
                let _: bool = unsafe {
                    msg_send![&*pair.synth, stopSpeakingAtBoundary: AV_SPEECH_BOUNDARY_IMMEDIATE]
                };
            });
        });
    }

    fn shutdown(&self) {
        let taken = self.slot.pair.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(pair) = taken else {
            return;
        };
        // Immediately detach the Rust callback slot so no late delegate callback can fire.
        delegate::unregister_delegate(pair.delegate_ptr);
        run_on_main_or_inline(move || {
            autoreleasepool(|_| {
                // SAFETY: `pair.synth` is a live `AVSpeechSynthesizer`; clearing its delegate
                // and stopping speech immediately before releasing prevents dangling callbacks.
                unsafe {
                    let _: () = msg_send![&*pair.synth, setDelegate: ptr::null_mut::<AnyObject>()];
                    let _: bool = msg_send![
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
    // SAFETY: `NSThread.isMainThread` is a thread-safe class method returning `BOOL`.
    unsafe { msg_send![class!(NSThread), isMainThread] }
}

fn run_on_main_or_inline(f: impl FnOnce() + Send + 'static) {
    if is_main_thread() {
        f();
    } else {
        rune_core::main_queue::on_main(f);
    }
}

fn create_synthesizer(sink: &SpeechSink) -> Option<SynthPair> {
    autoreleasepool(|_| {
        let synth_cls = AnyClass::get(c"AVSpeechSynthesizer")?;
        // SAFETY: `AVSpeechSynthesizer` and `RuneSpeechDelegate` respond to `new`;
        // `setDelegate:` stores a non-owning reference while `SynthPair` retains `delegate`.
        let (synth, delegate): (Option<Retained<AnyObject>>, Option<Retained<AnyObject>>) = unsafe {
            (
                msg_send![synth_cls, new],
                msg_send![delegate::delegate_class(), new],
            )
        };
        let (synth, delegate) = (synth?, delegate?);
        let delegate_ptr = Retained::as_ptr(&delegate) as usize;
        delegate::register_delegate(delegate_ptr, sink.clone());
        // SAFETY: Both `synth` and `delegate` are live retained Objective-C objects.
        unsafe {
            let _: () = msg_send![&*synth, setDelegate: Retained::as_ptr(&delegate) as *mut AnyObject];
        }
        Some(SynthPair { synth, delegate, delegate_ptr })
    })
}

fn speak_on_synth(
    pair: &SynthPair,
    id: UtteranceId,
    text: &str,
    options: &SpeechOptions,
) -> Result<(), SpeechError> {
    autoreleasepool(|_| {
        let utt_cls = AnyClass::get(c"AVSpeechUtterance")
            .ok_or_else(|| SpeechError::Unavailable("AVSpeechUtterance unavailable".into()))?;
        let ns_text = NSString::from_str(text);
        // SAFETY: `utt_cls` is `AVSpeechUtterance` and `ns_text` is a live `NSString`.
        let utterance: Option<Retained<AnyObject>> =
            unsafe { msg_send![utt_cls, speechUtteranceWithString: &*ns_text] };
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

        if let Some(voice_cls) = AnyClass::get(c"AVSpeechSynthesisVoice") {
            let voice_ptr: *mut AnyObject = if let Some(voice_id) = options.voice_id() {
                let ns_id = NSString::from_str(voice_id);
                // SAFETY: `voice_cls` is `AVSpeechSynthesisVoice`, `ns_id` is a live `NSString`.
                unsafe { msg_send![voice_cls, voiceWithIdentifier: &*ns_id] }
            } else if let Some(lang) = options.language_tag() {
                let ns_lang = NSString::from_str(lang);
                // SAFETY: `voice_cls` is `AVSpeechSynthesisVoice`, `ns_lang` is a live `NSString`.
                unsafe { msg_send![voice_cls, voiceWithLanguage: &*ns_lang] }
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

        let utt_ptr = Retained::as_ptr(&utterance) as usize;
        delegate::register_utterance(pair.delegate_ptr, utt_ptr, id, Utf16Map::new(text));

        // SAFETY: `pair.synth` and `utterance` are live; `AVSpeechSynthesizer` retains `utterance`.
        unsafe {
            let _: () = msg_send![&*pair.synth, speakUtterance: &*utterance];
        }
        Ok(())
    })
}

fn enumerate_voices() -> Arc<[SpeechVoice]> {
    autoreleasepool(|_| {
        let Some(voice_cls) = AnyClass::get(c"AVSpeechSynthesisVoice") else {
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
    use crate::{Speech, SpeechState};

    #[test]
    fn macos_avspeech_synthesizer_lifecycle_and_voices() {
        let speech = Speech::new();
        assert!(
            speech.is_available(),
            "AVSpeechSynthesizer should be available on macOS"
        );
        let voices = speech.voices();
        // Enumerates cleanly; macOS systems expose system voices (or empty in minimal sandboxes).
        for v in voices.iter() {
            assert!(!v.id.is_empty() || !v.name.is_empty());
        }
        assert_eq!(speech.state(), SpeechState::Idle);
        speech.refresh_voices();
        let events = speech.take_events();
        assert!(events.contains(&crate::SpeechEvent::VoicesChanged));
        speech.stop();
        drop(speech);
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