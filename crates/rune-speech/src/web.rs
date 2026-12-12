//! Browser (`wasm32-unknown-unknown`) Web Speech API backend via `js_sys::Reflect`.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use js_sys::{Array, Function, Reflect};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

use crate::machine::{SpeechBackend, SpeechSink};
use crate::model::{
    SpeechError, SpeechOptions, SpeechVoice, SpeechVoiceQuality, UtteranceId,
};
use crate::utf16::{Utf16Map, word_range_from_utf16};

static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);

/// Keeps the active `SpeechSynthesisUtterance` and all of its event closures pinned against
/// V8/WebKit GC until completion, cancellation, or shutdown.
struct ActiveUtterancePin {
    id: UtteranceId,
    utterance: JsValue,
    _onstart: Closure<dyn FnMut(JsValue)>,
    _onend: Closure<dyn FnMut(JsValue)>,
    _onerror: Closure<dyn FnMut(JsValue)>,
    _onpause: Closure<dyn FnMut(JsValue)>,
    _onresume: Closure<dyn FnMut(JsValue)>,
    _onboundary: Closure<dyn FnMut(JsValue)>,
}

struct VoicesListener {
    closure: Closure<dyn FnMut(JsValue)>,
    via_event_listener: bool,
}

struct WebInstance {
    synth: JsValue,
    active: Option<ActiveUtterancePin>,
    voices_listener: Option<VoicesListener>,
}

thread_local! {
    static INSTANCES: RefCell<HashMap<u64, WebInstance>> = RefCell::new(HashMap::new());
    static ACTIVE_OWNER: Cell<Option<u64>> = const { Cell::new(None) };
    static CALLBACK_DEPTH: Cell<usize> = const { Cell::new(0) };
    static DEFERRED_DROPS: RefCell<Vec<ActiveUtterancePin>> = const { RefCell::new(Vec::new()) };
}

/// Defers dropping any `ActiveUtterancePin` (and its JS closures) until the outermost
/// browser event callback exits, preventing re-entrant Wasm closure destruction panics.
struct CallbackGuard;

impl CallbackGuard {
    fn enter() -> Self {
        CALLBACK_DEPTH.with(|d| d.set(d.get().saturating_add(1)));
        Self
    }
}

impl Drop for CallbackGuard {
    fn drop(&mut self) {
        let remaining = CALLBACK_DEPTH.with(|d| {
            let next = d.get().saturating_sub(1);
            d.set(next);
            next
        });
        if remaining == 0 {
            let to_drop = DEFERRED_DROPS.with(|q| std::mem::take(&mut *q.borrow_mut()));
            drop(to_drop);
        }
    }
}

fn detach_utterance_handlers(utt: &JsValue) {
    for prop in ["onstart", "onend", "onerror", "onpause", "onresume", "onboundary"] {
        let _ok = Reflect::set(utt, &JsValue::from_str(prop), &JsValue::NULL);
    }
}

fn retire_pin(pin: Option<ActiveUtterancePin>) {
    let Some(pin) = pin else { return };
    detach_utterance_handlers(&pin.utterance);
    let in_cb = CALLBACK_DEPTH.with(|d| d.get() > 0);
    if in_cb {
        DEFERRED_DROPS.with(|q| q.borrow_mut().push(pin));
    } else {
        drop(pin);
    }
}

pub(crate) struct WebBackend {
    instance_id: u64,
    sink: SpeechSink,
    voices: Arc<Mutex<Arc<[SpeechVoice]>>>,
    available: bool,
}

impl WebBackend {
    pub(crate) fn new(sink: SpeechSink) -> Arc<dyn SpeechBackend> {
        let instance_id = NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed);
        let voices = Arc::new(Mutex::new(Arc::from([])));
        let Some(synth) = browser_speech_synthesis() else {
            return Arc::new(Self {
                instance_id,
                sink,
                voices,
                available: false,
            });
        };

        let initial = read_voices(&synth);
        *voices.lock().unwrap_or_else(|e| e.into_inner()) = initial;

        let listener = install_voices_changed(&synth, voices.clone(), sink.clone());
        INSTANCES.with(|map| {
            map.borrow_mut().insert(
                instance_id,
                WebInstance { synth, active: None, voices_listener: listener },
            );
        });

        Arc::new(Self { instance_id, sink, voices, available: true })
    }

    fn synth(&self) -> Option<JsValue> {
        INSTANCES.with(|map| map.borrow().get(&self.instance_id).map(|i| i.synth.clone()))
    }
}

impl SpeechBackend for WebBackend {
    fn is_available(&self) -> bool {
        self.available
    }

    fn voices(&self) -> Arc<[SpeechVoice]> {
        if let Some(synth) = self.synth() {
            let current = read_voices(&synth);
            if !current.is_empty() {
                *self.voices.lock().unwrap_or_else(|e| e.into_inner()) = current.clone();
                return current;
            }
        }
        self.voices.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn refresh_voices(&self) {
        let Some(synth) = self.synth() else { return };
        let current = read_voices(&synth);
        *self.voices.lock().unwrap_or_else(|e| e.into_inner()) = current;
        self.sink.on_voices_changed();
    }

    fn speak_utterance(
        &self,
        id: UtteranceId,
        text: &str,
        options: &SpeechOptions,
    ) -> Result<(), SpeechError> {
        let Some(synth) = self.synth() else {
            return Err(SpeechError::Unavailable("Web Speech API is unavailable".into()));
        };
        let ctor = utterance_ctor()
            .ok_or_else(|| SpeechError::Unavailable("SpeechSynthesisUtterance unavailable".into()))?;
        let args = Array::of1(&JsValue::from_str(text));
        let utt = Reflect::construct(&ctor, &args)
            .map_err(|_| SpeechError::Backend("failed to construct SpeechSynthesisUtterance".into()))?;

        let _ok = Reflect::set(&utt, &JsValue::from_str("rate"), &JsValue::from_f64(f64::from(options.rate_value())));
        let _ok = Reflect::set(&utt, &JsValue::from_str("pitch"), &JsValue::from_f64(f64::from(options.pitch_value())));
        let _ok = Reflect::set(&utt, &JsValue::from_str("volume"), &JsValue::from_f64(f64::from(options.volume_value())));
        if let Some(lang) = options.language_tag() {
            let _ok = Reflect::set(&utt, &JsValue::from_str("lang"), &JsValue::from_str(lang));
        }
        if let Some(voice_id) = options.voice_id() {
            if let Some(voice_obj) = find_voice_object(&synth, voice_id) {
                let _ok = Reflect::set(&utt, &JsValue::from_str("voice"), &voice_obj);
            }
        }

        let inst_id = self.instance_id;
        let onstart = {
            let sink = self.sink.clone();
            Closure::<dyn FnMut(JsValue)>::new(move |_ev: JsValue| {
                let _guard = CallbackGuard::enter();
                sink.on_started(id);
            })
        };
        let onpause = {
            let sink = self.sink.clone();
            Closure::<dyn FnMut(JsValue)>::new(move |_ev: JsValue| {
                let _guard = CallbackGuard::enter();
                sink.on_paused(id);
            })
        };
        let onresume = {
            let sink = self.sink.clone();
            Closure::<dyn FnMut(JsValue)>::new(move |_ev: JsValue| {
                let _guard = CallbackGuard::enter();
                sink.on_resumed(id);
            })
        };
        let onend = {
            let sink = self.sink.clone();
            Closure::<dyn FnMut(JsValue)>::new(move |_ev: JsValue| {
                let _guard = CallbackGuard::enter();
                clear_active_if_matches(inst_id, id);
                sink.on_finished(id);
            })
        };
        let onerror = {
            let sink = self.sink.clone();
            Closure::<dyn FnMut(JsValue)>::new(move |ev: JsValue| {
                let _guard = CallbackGuard::enter();
                clear_active_if_matches(inst_id, id);
                let code = Reflect::get(&ev, &JsValue::from_str("error"))
                    .ok()
                    .and_then(|v| v.as_string())
                    .unwrap_or_else(|| "unknown".into());
                if code == "canceled" || code == "interrupted" {
                    sink.on_cancelled(id);
                } else {
                    sink.on_failed(id, SpeechError::Backend(code));
                }
            })
        };
        let onboundary = {
            let sink = self.sink.clone();
            let text_owned = text.to_owned();
            let utf16_map = Utf16Map::new(text);
            Closure::<dyn FnMut(JsValue)>::new(move |ev: JsValue| {
                let _guard = CallbackGuard::enter();
                let name = Reflect::get(&ev, &JsValue::from_str("name"))
                    .ok()
                    .and_then(|v| v.as_string())
                    .unwrap_or_default();
                let char_index = js_usize_prop(&ev, "charIndex");
                let char_length = js_usize_prop(&ev, "charLength");
                if name == "sentence" {
                    if char_length > 0 {
                        let range = utf16_map.range(char_index, char_length);
                        sink.on_sentence(id, range);
                    }
                } else {
                    let range = word_range_from_utf16(&text_owned, &utf16_map, char_index, char_length);
                    sink.on_word(id, range);
                }
            })
        };

        let _ok = Reflect::set(&utt, &JsValue::from_str("onstart"), onstart.as_ref());
        let _ok = Reflect::set(&utt, &JsValue::from_str("onpause"), onpause.as_ref());
        let _ok = Reflect::set(&utt, &JsValue::from_str("onresume"), onresume.as_ref());
        let _ok = Reflect::set(&utt, &JsValue::from_str("onend"), onend.as_ref());
        let _ok = Reflect::set(&utt, &JsValue::from_str("onerror"), onerror.as_ref());
        let _ok = Reflect::set(&utt, &JsValue::from_str("onboundary"), onboundary.as_ref());

        let old_pin = INSTANCES.with(|map| {
            map.borrow_mut().get_mut(&inst_id).and_then(|inst| {
                inst.active.replace(ActiveUtterancePin {
                    id,
                    utterance: utt.clone(),
                    _onstart: onstart,
                    _onend: onend,
                    _onerror: onerror,
                    _onpause: onpause,
                    _onresume: onresume,
                    _onboundary: onboundary,
                })
            })
        });
        retire_pin(old_pin);
        ACTIVE_OWNER.with(|o| o.set(Some(inst_id)));

        call_method(&synth, "speak", &Array::of1(&utt))
            .map_err(|_| SpeechError::Backend("speechSynthesis.speak threw".into()))?;
        Ok(())
    }

    fn pause(&self) -> Result<(), SpeechError> {
        let Some(synth) = self.synth() else {
            return Err(SpeechError::Unavailable("Web Speech API is unavailable".into()));
        };
        call_method(&synth, "pause", &Array::new())
            .map_err(|_| SpeechError::Backend("speechSynthesis.pause threw".into()))?;
        Ok(())
    }

    fn resume(&self) -> Result<(), SpeechError> {
        let Some(synth) = self.synth() else {
            return Err(SpeechError::Unavailable("Web Speech API is unavailable".into()));
        };
        call_method(&synth, "resume", &Array::new())
            .map_err(|_| SpeechError::Backend("speechSynthesis.resume threw".into()))?;
        Ok(())
    }

    fn stop(&self) {
        let old_pin = INSTANCES.with(|map| {
            map.borrow_mut()
                .get_mut(&self.instance_id)
                .and_then(|inst| inst.active.take())
        });
        let owns_playback = old_pin.is_some()
            || ACTIVE_OWNER.with(|o| o.get() == Some(self.instance_id));
        if let Some(ref pin) = old_pin {
            detach_utterance_handlers(&pin.utterance);
        }
        if owns_playback {
            ACTIVE_OWNER.with(|o| {
                if o.get() == Some(self.instance_id) {
                    o.set(None);
                }
            });
            if let Some(synth) = self.synth() {
                let _ok = call_method(&synth, "cancel", &Array::new());
            }
        }
        // Drop/retire Rust closures strictly AFTER detaching JS handlers and cancelling synthesis.
        retire_pin(old_pin);
    }

    fn shutdown(&self) {
        let taken = INSTANCES.with(|map| map.borrow_mut().remove(&self.instance_id));
        let Some(mut inst) = taken else { return };

        if let Some(listener) = inst.voices_listener.take() {
            if listener.via_event_listener {
                let _ok = call_method(
                    &inst.synth,
                    "removeEventListener",
                    &Array::of2(&JsValue::from_str("voiceschanged"), listener.closure.as_ref()),
                );
            } else {
                let _ok = Reflect::set(
                    &inst.synth,
                    &JsValue::from_str("onvoiceschanged"),
                    &JsValue::NULL,
                );
            }
            drop(listener);
        }

        let old_pin = inst.active.take();
        let owns_playback = old_pin.is_some()
            || ACTIVE_OWNER.with(|o| o.get() == Some(self.instance_id));
        if let Some(ref pin) = old_pin {
            detach_utterance_handlers(&pin.utterance);
        }
        if owns_playback {
            ACTIVE_OWNER.with(|o| {
                if o.get() == Some(self.instance_id) {
                    o.set(None);
                }
            });
            let _ok = call_method(&inst.synth, "cancel", &Array::new());
        }
        retire_pin(old_pin);
    }
}

fn clear_active_if_matches(inst_id: u64, id: UtteranceId) {
    let old = INSTANCES.with(|map| {
        map.borrow_mut().get_mut(&inst_id).and_then(|inst| {
            if inst.active.as_ref().is_some_and(|a| a.id == id) {
                inst.active.take()
            } else {
                None
            }
        })
    });
    if old.is_some() {
        ACTIVE_OWNER.with(|o| {
            if o.get() == Some(inst_id) {
                o.set(None);
            }
        });
    }
    retire_pin(old);
}

fn browser_speech_synthesis() -> Option<JsValue> {
    let global = js_sys::global();
    let synth = Reflect::get(&global, &JsValue::from_str("speechSynthesis")).ok()?;
    if synth.is_undefined() || synth.is_null() {
        return None;
    }
    let _ctor = utterance_ctor()?;
    Some(synth)
}

fn utterance_ctor() -> Option<Function> {
    let global = js_sys::global();
    let val = Reflect::get(&global, &JsValue::from_str("SpeechSynthesisUtterance")).ok()?;
    val.dyn_into::<Function>().ok()
}

fn call_method(target: &JsValue, name: &str, args: &Array) -> Result<JsValue, JsValue> {
    let func_val = Reflect::get(target, &JsValue::from_str(name))?;
    let func = func_val
        .dyn_into::<Function>()
        .map_err(|_| JsValue::from_str("property is not a function"))?;
    Reflect::apply(&func, target, args)
}

fn read_voices(synth: &JsValue) -> Arc<[SpeechVoice]> {
    let Ok(val) = call_method(synth, "getVoices", &Array::new()) else {
        return Arc::from([]);
    };
    let Ok(arr) = val.dyn_into::<Array>() else {
        return Arc::from([]);
    };
    let len = arr.length();
    let mut out = Vec::with_capacity(len as usize);
    for idx in 0..len {
        let item = arr.get(idx);
        let name = js_string_prop(&item, "name").unwrap_or_default();
        let id = js_string_prop(&item, "voiceURI")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| name.clone());
        let lang = js_string_prop(&item, "lang").unwrap_or_default();
        if id.is_empty() && name.is_empty() {
            continue;
        }
        let is_default = js_bool_prop(&item, "default");
        let local_service = js_bool_prop(&item, "localService");
        out.push(
            SpeechVoice::new(id, name, lang)
                .quality(SpeechVoiceQuality::Standard)
                .is_default(is_default)
                .local_service(local_service),
        );
    }
    Arc::from(out)
}

fn find_voice_object(synth: &JsValue, voice_id: &str) -> Option<JsValue> {
    let val = call_method(synth, "getVoices", &Array::new()).ok()?;
    let arr = val.dyn_into::<Array>().ok()?;
    for idx in 0..arr.length() {
        let item = arr.get(idx);
        let uri = js_string_prop(&item, "voiceURI");
        let name = js_string_prop(&item, "name");
        if uri.as_deref() == Some(voice_id) || name.as_deref() == Some(voice_id) {
            return Some(item);
        }
    }
    None
}

fn install_voices_changed(
    synth: &JsValue,
    voices: Arc<Mutex<Arc<[SpeechVoice]>>>,
    sink: SpeechSink,
) -> Option<VoicesListener> {
    let synth_clone = synth.clone();
    let cb = Closure::<dyn FnMut(JsValue)>::new(move |_ev: JsValue| {
        let _guard = CallbackGuard::enter();
        let list = read_voices(&synth_clone);
        *voices.lock().unwrap_or_else(|e| e.into_inner()) = list;
        sink.on_voices_changed();
    });
    let args = Array::of2(&JsValue::from_str("voiceschanged"), cb.as_ref());
    if call_method(synth, "addEventListener", &args).is_ok() {
        Some(VoicesListener { closure: cb, via_event_listener: true })
    } else if Reflect::set(synth, &JsValue::from_str("onvoiceschanged"), cb.as_ref()).is_ok() {
        Some(VoicesListener { closure: cb, via_event_listener: false })
    } else {
        None
    }
}

fn js_string_prop(obj: &JsValue, key: &str) -> Option<String> {
    Reflect::get(obj, &JsValue::from_str(key)).ok().and_then(|v| v.as_string())
}

fn js_bool_prop(obj: &JsValue, key: &str) -> bool {
    Reflect::get(obj, &JsValue::from_str(key))
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

fn js_usize_prop(obj: &JsValue, key: &str) -> usize {
    Reflect::get(obj, &JsValue::from_str(key))
        .ok()
        .and_then(|v| v.as_f64())
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map_or(0, |n| n as usize)
}