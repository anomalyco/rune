//! Single-active-utterance FIFO speech state machine, bounded event ring, and backend trait.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::num::NonZeroU64;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use rune_core::Waker;

use crate::model::{
    MAX_UTTERANCE_BYTES, SpeechError, SpeechEvent, SpeechOptions, SpeechState, SpeechVoice,
    UtteranceId,
};

/// Maximum number of unread events buffered per [`Speech`](crate::Speech) handle.
pub(crate) const MAX_EVENTS: usize = 256;

/// Platform or fake speech backend driven by the Rust FIFO state machine.
pub(crate) trait SpeechBackend: Send + Sync {
    fn is_available(&self) -> bool;
    fn voices(&self) -> Arc<[SpeechVoice]>;
    fn refresh_voices(&self);
    fn speak_utterance(
        &self,
        id: UtteranceId,
        text: &str,
        options: &SpeechOptions,
    ) -> Result<(), SpeechError>;
    fn pause(&self) -> Result<(), SpeechError>;
    fn resume(&self) -> Result<(), SpeechError>;
    fn stop(&self);
    fn shutdown(&self) {
        self.stop();
    }
}

#[derive(Clone, Debug)]
struct QueuedUtterance {
    id: UtteranceId,
    text: String,
    options: SpeechOptions,
}

#[derive(Debug)]
struct ActiveUtterance {
    id: UtteranceId,
    text: String,
    started_emitted: bool,
    word: Option<Range<usize>>,
    sentence: Option<Range<usize>>,
}

struct MachineState {
    state: SpeechState,
    active: Option<ActiveUtterance>,
    queue: VecDeque<QueuedUtterance>,
    events: VecDeque<SpeechEvent>,
    waker: Option<Waker>,
    shut_down: bool,
}

impl MachineState {
    fn new(waker: Option<Waker>) -> Self {
        Self {
            state: SpeechState::Idle,
            active: None,
            queue: VecDeque::new(),
            events: VecDeque::new(),
            waker,
            shut_down: false,
        }
    }

    fn push_event(&mut self, event: SpeechEvent) {
        if self.events.len() >= MAX_EVENTS {
            if let Some(idx) = self.events.iter().position(SpeechEvent::is_boundary) {
                self.events.remove(idx);
            } else if event.is_boundary() {
                // Ring is full of lifecycle events: never evict a lifecycle event for a boundary.
                return;
            } else {
                self.events.pop_front();
            }
        }
        self.events.push_back(event);
    }

    fn cancel_active_and_queue(&mut self) -> bool {
        let mut had_active = false;
        if let Some(active) = self.active.take() {
            had_active = true;
            self.push_event(SpeechEvent::Cancelled { id: active.id });
        }
        while let Some(queued) = self.queue.pop_front() {
            self.push_event(SpeechEvent::Cancelled { id: queued.id });
        }
        self.state = SpeechState::Idle;
        had_active
    }

    /// Pops queued utterances until a non-empty one becomes active or the queue drains.
    /// Empty/whitespace-only queued utterances finish deterministically in FIFO order.
    fn advance_queue(&mut self) -> Option<QueuedUtterance> {
        while let Some(next) = self.queue.pop_front() {
            if next.text.trim().is_empty() {
                self.push_event(SpeechEvent::Finished { id: next.id });
                continue;
            }
            self.active = Some(ActiveUtterance {
                id: next.id,
                text: next.text.clone(),
                started_emitted: false,
                word: None,
                sentence: None,
            });
            self.state = SpeechState::Speaking;
            return Some(next);
        }
        self.state = SpeechState::Idle;
        None
    }
}

/// Core shared state and backend reference owned by [`Speech`](crate::Speech)'s `Owner`.
pub(crate) struct SpeechEngine {
    next_id: AtomicU64,
    state: Mutex<MachineState>,
    backend: OnceLock<Arc<dyn SpeechBackend>>,
}

impl SpeechEngine {
    pub(crate) fn new(
        waker: Option<Waker>,
        make_backend: impl FnOnce(SpeechSink) -> Arc<dyn SpeechBackend>,
    ) -> Arc<Self> {
        let engine = Arc::new(Self {
            next_id: AtomicU64::new(1),
            state: Mutex::new(MachineState::new(waker)),
            backend: OnceLock::new(),
        });
        let sink = SpeechSink { engine: Arc::downgrade(&engine) };
        let backend = make_backend(sink);
        let _set = engine.backend.set(backend).is_ok();
        engine
    }

    fn alloc_id(&self) -> UtteranceId {
        loop {
            let raw = self.next_id.fetch_add(1, Ordering::Relaxed);
            if let Some(nz) = NonZeroU64::new(raw) {
                return UtteranceId::from_non_zero(nz);
            }
        }
    }

    fn backend(&self) -> Option<Arc<dyn SpeechBackend>> {
        self.backend.get().cloned()
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, MachineState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn set_waker(&self, waker: Waker) {
        self.lock_state().waker = Some(waker);
    }

    pub(crate) fn is_available(&self) -> bool {
        self.backend().is_some_and(|b| b.is_available())
    }

    pub(crate) fn voices(&self) -> Arc<[SpeechVoice]> {
        self.backend().map_or_else(|| Arc::from([]), |b| b.voices())
    }

    pub(crate) fn refresh_voices(&self) {
        if let Some(b) = self.backend() {
            b.refresh_voices();
        }
    }

    /// Replaces any active and queued utterances with `text`.
    pub(crate) fn speak(&self, text: String, options: &SpeechOptions) -> UtteranceId {
        let id = self.alloc_id();
        let (need_stop, start_next, waker) = {
            let mut st = self.lock_state();
            if st.shut_down {
                return id;
            }
            let need_stop = st.cancel_active_and_queue();
            let start_next = self.begin_or_resolve_locked(&mut st, id, text, options);
            (need_stop, start_next, st.waker.clone())
        };

        self.run_backend_transition(need_stop, start_next);
        invoke_waker(waker);
        id
    }

    /// Appends `text` to the FIFO utterance queue, starting immediately if idle.
    pub(crate) fn enqueue(&self, text: String, options: &SpeechOptions) -> UtteranceId {
        let id = self.alloc_id();
        let (start_next, waker) = {
            let mut st = self.lock_state();
            if st.shut_down {
                return id;
            }
            if text.len() > MAX_UTTERANCE_BYTES {
                st.push_event(SpeechEvent::Failed {
                    id,
                    error: oversized_error(text.len()),
                });
                (None, st.waker.clone())
            } else if st.active.is_none() && st.queue.is_empty() {
                let start_next = self.begin_or_resolve_locked(&mut st, id, text, options);
                (start_next, st.waker.clone())
            } else {
                st.queue.push_back(QueuedUtterance {
                    id,
                    text,
                    options: options.clone(),
                });
                (None, None)
            }
        };

        self.run_backend_transition(false, start_next);
        invoke_waker(waker);
        id
    }

    fn begin_or_resolve_locked(
        &self,
        st: &mut MachineState,
        id: UtteranceId,
        text: String,
        options: &SpeechOptions,
    ) -> Option<QueuedUtterance> {
        if text.len() > MAX_UTTERANCE_BYTES {
            st.push_event(SpeechEvent::Failed {
                id,
                error: oversized_error(text.len()),
            });
            st.state = SpeechState::Idle;
            return None;
        }
        if text.trim().is_empty() {
            st.push_event(SpeechEvent::Finished { id });
            st.state = SpeechState::Idle;
            return None;
        }
        let queued = QueuedUtterance { id, text: text.clone(), options: options.clone() };
        st.active = Some(ActiveUtterance {
            id,
            text,
            started_emitted: false,
            word: None,
            sentence: None,
        });
        st.state = SpeechState::Speaking;
        Some(queued)
    }

    pub(crate) fn pause(&self) {
        let active_id = {
            let st = self.lock_state();
            if st.shut_down || st.state != SpeechState::Speaking {
                None
            } else {
                st.active.as_ref().map(|a| a.id)
            }
        };
        if active_id.is_some() {
            if let Some(b) = self.backend() {
                let _ok = b.pause().is_ok();
            }
        }
    }

    pub(crate) fn resume(&self) {
        let active_id = {
            let st = self.lock_state();
            if st.shut_down || st.state != SpeechState::Paused {
                None
            } else {
                st.active.as_ref().map(|a| a.id)
            }
        };
        if active_id.is_some() {
            if let Some(b) = self.backend() {
                let _ok = b.resume().is_ok();
            }
        }
    }

    pub(crate) fn stop(&self) {
        let (need_stop, had_events, waker) = {
            let mut st = self.lock_state();
            let before = st.events.len();
            let need_stop = st.cancel_active_and_queue();
            let had_events = st.events.len() > before || need_stop;
            (need_stop, had_events, st.waker.clone())
        };
        if need_stop {
            if let Some(b) = self.backend() {
                b.stop();
            }
        }
        if had_events {
            invoke_waker(waker);
        }
    }

    pub(crate) fn cancel(&self, id: UtteranceId) -> bool {
        let (found, need_stop, start_next, waker) = {
            let mut st = self.lock_state();
            if st.active.as_ref().is_some_and(|a| a.id == id) {
                st.active = None;
                st.push_event(SpeechEvent::Cancelled { id });
                let next = st.advance_queue();
                (true, true, next, st.waker.clone())
            } else if let Some(pos) = st.queue.iter().position(|q| q.id == id) {
                st.queue.remove(pos);
                st.push_event(SpeechEvent::Cancelled { id });
                (true, false, None, st.waker.clone())
            } else {
                (false, false, None, None)
            }
        };
        if !found {
            return false;
        }
        self.run_backend_transition(need_stop, start_next);
        invoke_waker(waker);
        true
    }

    pub(crate) fn shutdown(&self) {
        {
            let mut st = self.lock_state();
            if st.shut_down {
                return;
            }
            st.shut_down = true;
            st.active = None;
            st.queue.clear();
            st.state = SpeechState::Idle;
            st.waker = None;
        }
        if let Some(b) = self.backend() {
            b.shutdown();
        }
    }

    pub(crate) fn state(&self) -> SpeechState {
        self.lock_state().state
    }

    pub(crate) fn queued_count(&self) -> usize {
        self.lock_state().queue.len()
    }

    pub(crate) fn active_utterance(&self) -> Option<UtteranceId> {
        self.lock_state().active.as_ref().map(|a| a.id)
    }

    pub(crate) fn active_word(&self) -> Option<(UtteranceId, Range<usize>)> {
        let st = self.lock_state();
        let a = st.active.as_ref()?;
        a.word.clone().map(|r| (a.id, r))
    }

    pub(crate) fn active_sentence(&self) -> Option<(UtteranceId, Range<usize>)> {
        let st = self.lock_state();
        let a = st.active.as_ref()?;
        a.sentence.clone().map(|r| (a.id, r))
    }

    pub(crate) fn take_events(&self) -> Vec<SpeechEvent> {
        let mut st = self.lock_state();
        st.events.drain(..).collect()
    }

    fn run_backend_transition(&self, need_stop: bool, start_next: Option<QueuedUtterance>) {
        let Some(backend) = self.backend() else {
            return;
        };
        if need_stop {
            backend.stop();
        }
        if let Some(next) = start_next {
            if let Err(err) = backend.speak_utterance(next.id, &next.text, &next.options) {
                self.handle_failed(next.id, err);
            }
        }
    }

    fn handle_voices_changed(&self) {
        let waker = {
            let mut st = self.lock_state();
            if st.shut_down {
                return;
            }
            st.push_event(SpeechEvent::VoicesChanged);
            st.waker.clone()
        };
        invoke_waker(waker);
    }

    fn handle_started(&self, id: UtteranceId) {
        let waker = {
            let mut st = self.lock_state();
            if st.shut_down {
                return;
            }
            let Some(active) = st.active.as_mut() else {
                return;
            };
            if active.id != id || active.started_emitted {
                return;
            }
            active.started_emitted = true;
            st.state = SpeechState::Speaking;
            st.push_event(SpeechEvent::Started { id });
            st.waker.clone()
        };
        invoke_waker(waker);
    }

    fn handle_word(&self, id: UtteranceId, range: Range<usize>) {
        let waker = {
            let mut st = self.lock_state();
            if st.shut_down {
                return;
            }
            let Some(active) = st.active.as_mut() else {
                return;
            };
            if active.id != id {
                return;
            }
            let Some(valid) = validate_range(&active.text, range) else {
                return;
            };
            active.word = Some(valid.clone());
            st.push_event(SpeechEvent::Word { id, byte_range: valid });
            st.waker.clone()
        };
        invoke_waker(waker);
    }

    fn handle_sentence(&self, id: UtteranceId, range: Range<usize>) {
        let waker = {
            let mut st = self.lock_state();
            if st.shut_down {
                return;
            }
            let Some(active) = st.active.as_mut() else {
                return;
            };
            if active.id != id {
                return;
            }
            let Some(valid) = validate_range(&active.text, range) else {
                return;
            };
            active.sentence = Some(valid.clone());
            st.push_event(SpeechEvent::Sentence { id, byte_range: valid });
            st.waker.clone()
        };
        invoke_waker(waker);
    }

    fn handle_paused(&self, id: UtteranceId) {
        let waker = {
            let mut st = self.lock_state();
            if st.shut_down || st.state == SpeechState::Paused {
                return;
            }
            if st.active.as_ref().is_none_or(|a| a.id != id) {
                return;
            }
            st.state = SpeechState::Paused;
            st.push_event(SpeechEvent::Paused { id });
            st.waker.clone()
        };
        invoke_waker(waker);
    }

    fn handle_resumed(&self, id: UtteranceId) {
        let waker = {
            let mut st = self.lock_state();
            if st.shut_down || st.state != SpeechState::Paused {
                return;
            }
            if st.active.as_ref().is_none_or(|a| a.id != id) {
                return;
            }
            st.state = SpeechState::Speaking;
            st.push_event(SpeechEvent::Resumed { id });
            st.waker.clone()
        };
        invoke_waker(waker);
    }

    fn handle_terminal(&self, id: UtteranceId, event: SpeechEvent) {
        let (start_next, waker) = {
            let mut st = self.lock_state();
            if st.shut_down {
                return;
            }
            if st.active.as_ref().is_none_or(|a| a.id != id) {
                return;
            }
            st.active = None;
            st.push_event(event);
            let next = st.advance_queue();
            (next, st.waker.clone())
        };
        self.run_backend_transition(false, start_next);
        invoke_waker(waker);
    }

    fn handle_failed(&self, id: UtteranceId, error: SpeechError) {
        self.handle_terminal(id, SpeechEvent::Failed { id, error });
    }
}

/// Weak callback handle handed to a [`SpeechBackend`] to deliver platform events without
/// forming an `Arc` cycle with [`Speech`](crate::Speech)'s `Owner`.
#[derive(Clone)]
pub(crate) struct SpeechSink {
    engine: Weak<SpeechEngine>,
}

#[allow(dead_code)]
impl SpeechSink {
    pub(crate) fn on_voices_changed(&self) {
        if let Some(e) = self.engine.upgrade() {
            e.handle_voices_changed();
        }
    }

    pub(crate) fn on_started(&self, id: UtteranceId) {
        if let Some(e) = self.engine.upgrade() {
            e.handle_started(id);
        }
    }

    pub(crate) fn on_word(&self, id: UtteranceId, range: Range<usize>) {
        if let Some(e) = self.engine.upgrade() {
            e.handle_word(id, range);
        }
    }

    pub(crate) fn on_sentence(&self, id: UtteranceId, range: Range<usize>) {
        if let Some(e) = self.engine.upgrade() {
            e.handle_sentence(id, range);
        }
    }

    pub(crate) fn on_paused(&self, id: UtteranceId) {
        if let Some(e) = self.engine.upgrade() {
            e.handle_paused(id);
        }
    }

    pub(crate) fn on_resumed(&self, id: UtteranceId) {
        if let Some(e) = self.engine.upgrade() {
            e.handle_resumed(id);
        }
    }

    pub(crate) fn on_finished(&self, id: UtteranceId) {
        if let Some(e) = self.engine.upgrade() {
            e.handle_terminal(id, SpeechEvent::Finished { id });
        }
    }

    pub(crate) fn on_cancelled(&self, id: UtteranceId) {
        if let Some(e) = self.engine.upgrade() {
            e.handle_terminal(id, SpeechEvent::Cancelled { id });
        }
    }

    pub(crate) fn on_failed(&self, id: UtteranceId, error: SpeechError) {
        if let Some(e) = self.engine.upgrade() {
            e.handle_failed(id, error);
        }
    }
}

fn invoke_waker(waker: Option<Waker>) {
    if let Some(w) = waker {
        w();
    }
}

fn oversized_error(len: usize) -> SpeechError {
    SpeechError::InvalidInput(format!(
        "utterance length {len} bytes exceeds maximum {MAX_UTTERANCE_BYTES} bytes"
    ))
}

fn validate_range(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    let start = range.start.min(text.len());
    let end = range.end.min(text.len()).max(start);
    if text.is_char_boundary(start) && text.is_char_boundary(end) {
        Some(start..end)
    } else {
        None
    }
}