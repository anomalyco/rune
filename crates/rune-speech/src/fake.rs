//! Deterministic headless test driver for [`Speech`](crate::Speech).

#![forbid(unsafe_code)]

use std::ops::Range;
use std::sync::{Arc, Mutex};

use crate::machine::{SpeechBackend, SpeechSink};
use crate::model::{SpeechError, SpeechOptions, SpeechVoice, UtteranceId};
use crate::utf16::{Utf16Map, next_word_range};

/// Record of an utterance submitted to [`FakeSpeech`].
#[derive(Clone, Debug, PartialEq)]
pub struct FakeUtterance {
    /// Assigned utterance identifier.
    pub id: UtteranceId,
    /// Utterance text passed to the synthesizer.
    pub text: String,
    /// Clamped synthesis options passed with the utterance.
    pub options: SpeechOptions,
}

struct ActiveFake {
    id: UtteranceId,
    text: String,
    utf16: Utf16Map,
    started: bool,
    word_cursor: usize,
}

struct FakeInner {
    available: bool,
    voices: Arc<[SpeechVoice]>,
    voices_loaded: bool,
    spoken: Vec<FakeUtterance>,
    active: Option<ActiveFake>,
    sink: Option<SpeechSink>,
    stop_count: usize,
}

/// Cloneable deterministic test driver backing [`Speech::fake`](crate::Speech::fake).
///
/// Works on every platform (including headless CI and unsupported targets) so UI code can
/// test word/sentence highlighting, queueing, pause/resume, cancellation, and error recovery
/// without touching OS audio hardware.
#[derive(Clone)]
pub struct FakeSpeech {
    inner: Arc<Mutex<FakeInner>>,
}

impl std::fmt::Debug for FakeSpeech {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let g = self.lock();
        f.debug_struct("FakeSpeech")
            .field("available", &g.available)
            .field("voices", &g.voices.len())
            .field("spoken", &g.spoken.len())
            .field("active", &g.active.as_ref().map(|a| a.id))
            .finish()
    }
}

impl Default for FakeSpeech {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeSpeech {
    /// Creates a new available [`FakeSpeech`] driver with an empty voice list.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(FakeInner {
                available: true,
                voices: Arc::from([]),
                voices_loaded: true,
                spoken: Vec::new(),
                active: None,
                sink: None,
                stop_count: 0,
            })),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FakeInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn into_backend(&self, sink: SpeechSink) -> Arc<dyn SpeechBackend> {
        self.lock().sink = Some(sink);
        Arc::new(FakeBackend { inner: self.inner.clone() })
    }

    /// Sets whether [`Speech::is_available`](crate::Speech::is_available) returns `true`.
    pub fn set_available(&self, available: bool) {
        self.lock().available = available;
    }

    /// Sets whether [`Speech::voices_loaded`](crate::Speech::voices_loaded) returns `true`.
    ///
    /// Defaults to `true`; pass `false` to simulate an in-flight initial voice listing before
    /// calling [`Self::set_voices`].
    pub fn set_voices_loaded(&self, loaded: bool) {
        self.lock().voices_loaded = loaded;
    }

    /// Replaces the exposed voice catalog, marks it loaded, and emits
    /// [`SpeechEvent::VoicesChanged`](crate::SpeechEvent::VoicesChanged).
    pub fn set_voices(&self, voices: impl Into<Vec<SpeechVoice>>) {
        let sink = {
            let mut g = self.lock();
            g.voices = Arc::from(voices.into());
            g.voices_loaded = true;
            g.sink.clone()
        };
        if let Some(sink) = sink {
            sink.on_voices_changed();
        }
    }

    /// Returns all utterances submitted to this driver in order.
    pub fn spoken(&self) -> Vec<FakeUtterance> {
        self.lock().spoken.clone()
    }

    /// Returns how many times the backend received `stop()` (or `shutdown()`).
    pub fn stop_count(&self) -> usize {
        self.lock().stop_count
    }

    /// Emits [`SpeechEvent::Started`](crate::SpeechEvent::Started) for the active utterance.
    pub fn emit_started(&self) -> bool {
        let (sink, id) = {
            let mut g = self.lock();
            let Some(active) = g.active.as_mut() else {
                return false;
            };
            active.started = true;
            let id = active.id;
            (g.sink.clone(), id)
        };
        if let Some(sink) = sink {
            sink.on_started(id);
            true
        } else {
            false
        }
    }

    /// Emits [`SpeechEvent::Word`](crate::SpeechEvent::Word) with an explicit UTF-8 byte range.
    pub fn emit_word(&self, byte_range: Range<usize>) -> bool {
        let (sink, id) = {
            let g = self.lock();
            let Some(active) = g.active.as_ref() else {
                return false;
            };
            (g.sink.clone(), active.id)
        };
        if let Some(sink) = sink {
            sink.on_word(id, byte_range);
            true
        } else {
            false
        }
    }

    /// Maps a UTF-16 `(utf16_start, utf16_len)` span against the active utterance's text and
    /// emits [`SpeechEvent::Word`](crate::SpeechEvent::Word).
    pub fn emit_word_utf16(&self, utf16_start: usize, utf16_len: usize) -> bool {
        let (sink, id, range) = {
            let g = self.lock();
            let Some(active) = g.active.as_ref() else {
                return false;
            };
            let range = active.utf16.range(utf16_start, utf16_len);
            (g.sink.clone(), active.id, range)
        };
        if let Some(sink) = sink {
            sink.on_word(id, range);
            true
        } else {
            false
        }
    }

    /// Emits [`SpeechEvent::Sentence`](crate::SpeechEvent::Sentence) with an explicit UTF-8 byte range.
    pub fn emit_sentence(&self, byte_range: Range<usize>) -> bool {
        let (sink, id) = {
            let g = self.lock();
            let Some(active) = g.active.as_ref() else {
                return false;
            };
            (g.sink.clone(), active.id)
        };
        if let Some(sink) = sink {
            sink.on_sentence(id, byte_range);
            true
        } else {
            false
        }
    }

    /// Advances to the next word in the active utterance, emitting `Started` on the first step
    /// if not yet emitted, followed by `Word`, and returns that word's UTF-8 byte range.
    pub fn step_word(&self) -> Option<Range<usize>> {
        let (sink, id, emit_start, range) = {
            let mut g = self.lock();
            let active = g.active.as_mut()?;
            let range = next_word_range(&active.text, active.word_cursor)?;
            active.word_cursor = range.end;
            let emit_start = !active.started;
            active.started = true;
            let id = active.id;
            (g.sink.clone(), id, emit_start, range)
        };
        if let Some(sink) = sink {
            if emit_start {
                sink.on_started(id);
            }
            sink.on_word(id, range.clone());
        }
        Some(range)
    }

    /// Simulates an OS audio-session interruption on the active utterance, transitioning it to
    /// [`SpeechState::Interrupted`](crate::SpeechState::Interrupted) and emitting
    /// [`SpeechEvent::Interrupted`](crate::SpeechEvent::Interrupted) when currently speaking.
    pub fn interrupt_active(&self) -> bool {
        let sink = {
            let g = self.lock();
            if g.active.is_none() {
                return false;
            }
            g.sink.clone()
        };
        if let Some(sink) = sink {
            sink.on_interrupted();
            true
        } else {
            false
        }
    }

    /// Completes the active utterance by emitting [`SpeechEvent::Finished`](crate::SpeechEvent::Finished),
    /// which advances the FIFO queue to the next utterance if one is waiting.
    pub fn finish_active(&self) -> bool {
        let (sink, id) = {
            let mut g = self.lock();
            let Some(active) = g.active.take() else {
                return false;
            };
            (g.sink.clone(), active.id)
        };
        if let Some(sink) = sink {
            sink.on_finished(id);
            true
        } else {
            false
        }
    }

    /// Fails the active utterance with `error`, emitting [`SpeechEvent::Failed`](crate::SpeechEvent::Failed)
    /// and advancing the FIFO queue to the next utterance if one is waiting.
    pub fn fail_active(&self, error: SpeechError) -> bool {
        let (sink, id) = {
            let mut g = self.lock();
            let Some(active) = g.active.take() else {
                return false;
            };
            (g.sink.clone(), active.id)
        };
        if let Some(sink) = sink {
            sink.on_failed(id, error);
            true
        } else {
            false
        }
    }
}

struct FakeBackend {
    inner: Arc<Mutex<FakeInner>>,
}

impl SpeechBackend for FakeBackend {
    fn is_available(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).available
    }

    fn voices(&self) -> Arc<[SpeechVoice]> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).voices.clone()
    }

    fn voices_loaded(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).voices_loaded
    }

    fn refresh_voices(&self) {
        let sink = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.voices_loaded = true;
            g.sink.clone()
        };
        if let Some(sink) = sink {
            sink.on_voices_changed();
        }
    }

    fn speak_utterance(
        &self,
        id: UtteranceId,
        text: &str,
        options: &SpeechOptions,
    ) -> Result<(), SpeechError> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !g.available {
            return Err(SpeechError::Unavailable("fake speech unavailable".into()));
        }
        g.spoken.push(FakeUtterance {
            id,
            text: text.to_owned(),
            options: options.clone(),
        });
        g.active = Some(ActiveFake {
            id,
            text: text.to_owned(),
            utf16: Utf16Map::new(text),
            started: false,
            word_cursor: 0,
        });
        Ok(())
    }

    fn pause(&self) -> Result<(), SpeechError> {
        let (sink, id) = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (g.sink.clone(), g.active.as_ref().map(|a| a.id))
        };
        if let (Some(sink), Some(id)) = (sink, id) {
            sink.on_paused(id);
        }
        Ok(())
    }

    fn resume(&self) -> Result<(), SpeechError> {
        let (sink, id) = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (g.sink.clone(), g.active.as_ref().map(|a| a.id))
        };
        if let (Some(sink), Some(id)) = (sink, id) {
            sink.on_resumed(id);
        }
        Ok(())
    }

    fn stop(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.active = None;
        g.stop_count += 1;
    }
}