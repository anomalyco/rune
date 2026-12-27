//! Platform text-to-speech synthesis for Rune.
//!
//! Provides a unified, non-blocking speech synthesizer with word/sentence boundary tracking
//! (as guaranteed-valid UTF-8 byte ranges suitable for `TextHighlight`), FIFO utterance
//! queueing, voice discovery, and a deterministic [`FakeSpeech`] backend for headless tests:
//!
//! - **macOS & iOS**: `AVSpeechSynthesizer` / `AVSpeechSynthesisVoice` via `rune-objc`.
//! - **Windows**: SAPI 5 (`ISpVoice`) on a dedicated lazy STA worker thread, enumerating both
//!   classic SAPI and OneCore voices.
//! - **Linux**: pure-Rust SSIP (`speech-dispatcher`) client with SSML word checkpoints.
//! - **Web (`wasm32`)**: browser Web Speech API (`globalThis.speechSynthesis`) via `js-sys`.
//! - **Android & other targets**: graceful [`SpeechError::Unsupported`] fallback while
//!   [`Speech::fake`] remains available everywhere.

#![cfg_attr(
    not(any(target_os = "macos", target_os = "ios", target_os = "windows")),
    forbid(unsafe_code)
)]

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod apple;
mod fake;
#[cfg(any(target_os = "linux", test))]
mod linux;
mod machine;
mod model;
#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "linux",
    all(target_arch = "wasm32", target_os = "unknown"),
)))]
mod unsupported;
mod utf16;
#[cfg(any(target_os = "macos", target_os = "ios", test))]
mod voice_catalog;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod web;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(test)]
mod fake_tests;
#[cfg(test)]
mod machine_tests;
#[cfg(test)]
mod utf16_tests;
#[cfg(test)]
mod voice_catalog_tests;

use std::ops::Range;
use std::sync::Arc;

use rune_core::Waker;

use crate::machine::{SpeechBackend, SpeechEngine, SpeechSink};

pub use crate::fake::{FakeSpeech, FakeUtterance};
pub use crate::model::{
    MAX_UTTERANCE_BYTES, SpeechAudioSession, SpeechError, SpeechEvent, SpeechOptions, SpeechState,
    SpeechVoice,
    SpeechVoiceQuality, UtteranceId,
};

struct Owner {
    engine: Arc<SpeechEngine>,
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.engine.shutdown();
    }
}

/// Cloneable handle to a platform or fake text-to-speech synthesizer.
///
/// Dropping the last clone stops any active playback and shuts down the underlying backend.
#[derive(Clone)]
pub struct Speech {
    owner: Arc<Owner>,
}

impl std::fmt::Debug for Speech {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Speech")
            .field("available", &self.is_available())
            .field("state", &self.state())
            .field("active_utterance", &self.active_utterance())
            .field("queued_count", &self.queued_count())
            .finish()
    }
}

impl Default for Speech {
    fn default() -> Self {
        Self::new()
    }
}

impl Speech {
    /// Creates a new platform text-to-speech synthesizer with no wake callback.
    pub fn new() -> Self {
        Self::from_engine(SpeechEngine::new(None, create_platform_backend))
    }

    /// Creates a new platform text-to-speech synthesizer that invokes `waker` whenever new
    /// events arrive or playback state changes.
    pub fn with_waker(waker: Waker) -> Self {
        Self::from_engine(SpeechEngine::new(Some(waker), create_platform_backend))
    }

    /// Creates a synthesizer backed by a deterministic [`FakeSpeech`] test driver.
    pub fn fake(fake: &FakeSpeech) -> Self {
        let driver = fake.clone();
        Self::from_engine(SpeechEngine::new(None, move |sink| driver.into_backend(sink)))
    }

    fn from_engine(engine: Arc<SpeechEngine>) -> Self {
        Self { owner: Arc::new(Owner { engine }) }
    }

    /// Installs or replaces the wake callback invoked when speech events or state changes arrive.
    pub fn set_waker(&self, waker: Waker) {
        self.owner.engine.set_waker(waker);
    }

    /// Returns `true` when the underlying speech synthesizer is available on this platform.
    ///
    /// On Linux (SSIP) and Windows (SAPI 5), the first call lazily starts or connects to the
    /// platform speech service and may block the calling thread briefly (bounded by connect and
    /// handshake timeouts on Linux).
    pub fn is_available(&self) -> bool {
        self.owner.engine.is_available()
    }

    /// Returns the currently known platform voice catalog.
    ///
    /// On macOS and iOS, [`Self::new`] lists voices on a background thread and emits
    /// [`SpeechEvent::VoicesChanged`] when ready; this returns an empty slice until that initial
    /// listing finishes. Use [`Self::voices_loaded`] to distinguish a pending initial listing from
    /// an empty installed catalog.
    ///
    /// On Linux (SSIP) and Windows (SAPI 5), the first call lazily starts or connects to the
    /// platform speech service and may block the calling thread briefly while loading the initial
    /// voice list. Call [`Self::refresh_voices`] to request an asynchronous refresh later.
    pub fn voices(&self) -> Arc<[SpeechVoice]> {
        self.owner.engine.voices()
    }

    /// Returns `true` once the initial platform voice catalog listing has completed (including
    /// when zero voices are installed or speech is unavailable).
    ///
    /// This check never blocks. On macOS and iOS it starts `false` while the background listing
    /// started by [`Self::new`] is running, flips to `true` before [`SpeechEvent::VoicesChanged`]
    /// is emitted, and stays `true` during subsequent [`Self::refresh_voices`] calls while the
    /// previous catalog remains readable. On Linux (SSIP) and Windows (SAPI 5) it returns `false`
    /// until the first lazy connect (triggered by [`Self::voices`], [`Self::refresh_voices`],
    /// [`Self::is_available`], or [`Self::speak`]) finishes. On web, unsupported targets, and a
    /// default [`FakeSpeech`], it returns `true` (browsers may still emit
    /// [`SpeechEvent::VoicesChanged`] later as voices populate).
    pub fn voices_loaded(&self) -> bool {
        self.owner.engine.voices_loaded()
    }

    /// Requests a refresh of the platform voice catalog.
    pub fn refresh_voices(&self) {
        self.owner.engine.refresh_voices();
    }

    /// Cancels any active and queued utterances and immediately starts speaking `text`.
    pub fn speak(&self, text: impl Into<String>, options: &SpeechOptions) -> UtteranceId {
        self.owner.engine.speak(text.into(), options)
    }

    /// Appends `text` to the FIFO utterance queue, starting immediately when idle.
    pub fn enqueue(&self, text: impl Into<String>, options: &SpeechOptions) -> UtteranceId {
        self.owner.engine.enqueue(text.into(), options)
    }

    /// Pauses the active utterance if one is currently speaking.
    pub fn pause(&self) {
        self.owner.engine.pause();
    }

    /// Resumes the active utterance if it is currently paused or interrupted.
    pub fn resume(&self) {
        self.owner.engine.resume();
    }

    /// Stops active playback and cancels every queued utterance.
    pub fn stop(&self) {
        self.owner.engine.stop();
    }

    /// Cancels a specific active or queued utterance, returning `true` if it was found.
    ///
    /// Cancelling the active utterance immediately advances to the next queued utterance.
    pub fn cancel(&self, id: UtteranceId) -> bool {
        self.owner.engine.cancel(id)
    }

    /// Returns the current playback [`SpeechState`].
    pub fn state(&self) -> SpeechState {
        self.owner.engine.state()
    }

    /// Returns `true` when an utterance is actively speaking.
    pub fn is_speaking(&self) -> bool {
        self.state() == SpeechState::Speaking
    }

    /// Returns `true` when the active utterance is paused.
    pub fn is_paused(&self) -> bool {
        self.state() == SpeechState::Paused
    }

    /// Returns `true` when the active utterance was interrupted by the OS audio session.
    pub fn is_interrupted(&self) -> bool {
        self.state() == SpeechState::Interrupted
    }

    /// Returns `true` when an utterance is active (either speaking or paused).
    pub fn is_active(&self) -> bool {
        self.active_utterance().is_some()
    }

    /// Returns the number of utterances waiting in the FIFO queue behind the active utterance.
    pub fn queued_count(&self) -> usize {
        self.owner.engine.queued_count()
    }

    /// Returns the [`UtteranceId`] of the currently active utterance, if any.
    pub fn active_utterance(&self) -> Option<UtteranceId> {
        self.owner.engine.active_utterance()
    }

    /// Returns the latest word boundary `(id, utf8_byte_range)` for the active utterance.
    pub fn active_word(&self) -> Option<(UtteranceId, Range<usize>)> {
        self.owner.engine.active_word()
    }

    /// Returns the latest sentence boundary `(id, utf8_byte_range)` for the active utterance.
    pub fn active_sentence(&self) -> Option<(UtteranceId, Range<usize>)> {
        self.owner.engine.active_sentence()
    }

    /// Drains and returns all buffered [`SpeechEvent`]s in FIFO order.
    pub fn take_events(&self) -> Vec<SpeechEvent> {
        self.owner.engine.take_events()
    }
}

fn create_platform_backend(sink: SpeechSink) -> Arc<dyn SpeechBackend> {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        apple::AppleBackend::new(sink)
    }
    #[cfg(target_os = "windows")]
    {
        windows::WindowsBackend::new(sink)
    }
    #[cfg(target_os = "linux")]
    {
        linux::LinuxBackend::new(sink)
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        web::WebBackend::new(sink)
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "linux",
        all(target_arch = "wasm32", target_os = "unknown"),
    )))]
    {
        unsupported::UnsupportedBackend::new(sink)
    }
}