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
    fn voices_loaded(&self) -> bool {
        true
    }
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
    fn on_idle(&self) {}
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

/// Ordered backend command queued atomically alongside each state transition so concurrent
/// callers can never dispatch a superseded utterance after its replacement.
enum BackendOp {
    Stop,
    Speak(QueuedUtterance),
    Pause,
    Resume,
    Idle,
    Shutdown,
}

struct MachineState {
    state: SpeechState,
    active: Option<ActiveUtterance>,
    queue: VecDeque<QueuedUtterance>,
    events: VecDeque<SpeechEvent>,
    pending_ops: VecDeque<BackendOp>,
    draining_ops: bool,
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
            pending_ops: VecDeque::new(),
            draining_ops: false,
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

    fn enqueue_op(&mut self, op: BackendOp) -> bool {
        self.pending_ops.push_back(op);
        if self.draining_ops {
            false
        } else {
            self.draining_ops = true;
            true
        }
    }
}

/// Ensures `draining_ops` is always cleared even if a backend call unwinds.
struct DrainGuard<'a> {
    engine: &'a SpeechEngine,
    armed: bool,
}

impl Drop for DrainGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.engine.lock_state().draining_ops = false;
        }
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

    pub(crate) fn voices_loaded(&self) -> bool {
        self.backend().is_some_and(|b| b.voices_loaded())
    }

    pub(crate) fn refresh_voices(&self) {
        if let Some(b) = self.backend() {
            b.refresh_voices();
        }
    }

    /// Replaces any active and queued utterances with `text`.
    pub(crate) fn speak(&self, text: String, options: &SpeechOptions) -> UtteranceId {
        let id = self.alloc_id();
        let (should_drain, waker) = {
            let mut st = self.lock_state();
            if st.shut_down {
                return id;
            }
            let need_stop = st.cancel_active_and_queue();
            let start_next = self.begin_or_resolve_locked(&mut st, id, text, options);
            let mut drain = false;
            if need_stop {
                drain |= st.enqueue_op(BackendOp::Stop);
            }
            if let Some(next) = start_next {
                drain |= st.enqueue_op(BackendOp::Speak(next));
            }
            (drain, st.waker.clone())
        };

        let extra_wake = if should_drain { self.drain_backend_ops() } else { None };
        invoke_waker(waker.or(extra_wake));
        id
    }

    /// Appends `text` to the FIFO utterance queue, starting immediately if idle.
    pub(crate) fn enqueue(&self, text: String, options: &SpeechOptions) -> UtteranceId {
        let id = self.alloc_id();
        let (should_drain, waker) = {
            let mut st = self.lock_state();
            if st.shut_down {
                return id;
            }
            if text.len() > MAX_UTTERANCE_BYTES {
                st.push_event(SpeechEvent::Failed {
                    id,
                    error: oversized_error(text.len()),
                });
                (false, st.waker.clone())
            } else if st.active.is_none() && st.queue.is_empty() {
                let start_next = self.begin_or_resolve_locked(&mut st, id, text, options);
                let drain = start_next.is_some_and(|next| st.enqueue_op(BackendOp::Speak(next)));
                (drain, st.waker.clone())
            } else {
                st.queue.push_back(QueuedUtterance {
                    id,
                    text,
                    options: options.clone(),
                });
                (false, None)
            }
        };

        let extra_wake = if should_drain { self.drain_backend_ops() } else { None };
        invoke_waker(waker.or(extra_wake));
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
        let should_drain = {
            let mut st = self.lock_state();
            if st.shut_down || st.state != SpeechState::Speaking || st.active.is_none() {
                false
            } else {
                st.enqueue_op(BackendOp::Pause)
            }
        };
        if should_drain {
            let wake = self.drain_backend_ops();
            invoke_waker(wake);
        }
    }

    pub(crate) fn resume(&self) {
        let should_drain = {
            let mut st = self.lock_state();
            if st.shut_down
                || !matches!(st.state, SpeechState::Paused | SpeechState::Interrupted)
                || st.active.is_none()
            {
                false
            } else {
                st.enqueue_op(BackendOp::Resume)
            }
        };
        if should_drain {
            let wake = self.drain_backend_ops();
            invoke_waker(wake);
        }
    }

    pub(crate) fn stop(&self) {
        let (should_drain, had_events, waker) = {
            let mut st = self.lock_state();
            let before = st.events.len();
            let need_stop = st.cancel_active_and_queue();
            let drain = need_stop && st.enqueue_op(BackendOp::Stop);
            let had_events = st.events.len() > before || need_stop;
            (drain, had_events, st.waker.clone())
        };
        let extra_wake = if should_drain { self.drain_backend_ops() } else { None };
        if had_events {
            invoke_waker(waker.or(extra_wake));
        } else {
            invoke_waker(extra_wake);
        }
    }

    pub(crate) fn cancel(&self, id: UtteranceId) -> bool {
        let (found, should_drain, waker) = {
            let mut st = self.lock_state();
            if st.active.as_ref().is_some_and(|a| a.id == id) {
                st.active = None;
                st.push_event(SpeechEvent::Cancelled { id });
                let mut drain = st.enqueue_op(BackendOp::Stop);
                if let Some(next) = st.advance_queue() {
                    drain |= st.enqueue_op(BackendOp::Speak(next));
                }
                (true, drain, st.waker.clone())
            } else if let Some(pos) = st.queue.iter().position(|q| q.id == id) {
                st.queue.remove(pos);
                st.push_event(SpeechEvent::Cancelled { id });
                (true, false, st.waker.clone())
            } else {
                (false, false, None)
            }
        };
        if !found {
            return false;
        }
        let extra_wake = if should_drain { self.drain_backend_ops() } else { None };
        invoke_waker(waker.or(extra_wake));
        true
    }

    pub(crate) fn shutdown(&self) {
        let should_drain = {
            let mut st = self.lock_state();
            if st.shut_down {
                return;
            }
            st.shut_down = true;
            st.active = None;
            st.queue.clear();
            st.state = SpeechState::Idle;
            st.waker = None;
            st.pending_ops.clear();
            st.enqueue_op(BackendOp::Shutdown)
        };
        if should_drain {
            let _wake = self.drain_backend_ops();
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

    /// Iteratively drains serialized backend operations in exact state-transition order.
    ///
    /// Synchronous backend failures advance the FIFO queue iteratively inside this loop
    /// rather than recursing, preventing stack overflow on long failing queues. Never holds
    /// `self.state` while calling into the backend or returning the deferred `Waker`.
    fn drain_backend_ops(&self) -> Option<Waker> {
        let mut guard = DrainGuard { engine: self, armed: true };
        let backend = self.backend();
        let mut deferred_wake: Option<Waker> = None;

        loop {
            let op = {
                let mut st = self.lock_state();
                match st.pending_ops.pop_front() {
                    Some(op) => op,
                    None => {
                        st.draining_ops = false;
                        guard.armed = false;
                        break;
                    }
                }
            };

            let Some(ref b) = backend else { continue };
            match op {
                BackendOp::Stop => b.stop(),
                BackendOp::Pause => {
                    let _ok = b.pause().is_ok();
                }
                BackendOp::Resume => {
                    let _ok = b.resume().is_ok();
                }
                BackendOp::Idle => b.on_idle(),
                BackendOp::Shutdown => b.shutdown(),
                BackendOp::Speak(next) => {
                    let still_active = {
                        let st = self.lock_state();
                        !st.shut_down && st.active.as_ref().is_some_and(|a| a.id == next.id)
                    };
                    if !still_active {
                        continue;
                    }
                    if let Err(err) = b.speak_utterance(next.id, &next.text, &next.options) {
                        let mut st = self.lock_state();
                        if !st.shut_down && st.active.as_ref().is_some_and(|a| a.id == next.id) {
                            st.active = None;
                            st.push_event(SpeechEvent::Failed { id: next.id, error: err });
                            match st.advance_queue() {
                                Some(following) => {
                                    st.pending_ops.push_back(BackendOp::Speak(following));
                                }
                                None => st.pending_ops.push_back(BackendOp::Idle),
                            }
                            if deferred_wake.is_none() {
                                deferred_wake = st.waker.clone();
                            }
                        }
                    }
                }
            }
        }
        deferred_wake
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
            if st.shut_down || matches!(st.state, SpeechState::Paused | SpeechState::Interrupted) {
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

    fn handle_interrupted(&self) {
        let waker = {
            let mut st = self.lock_state();
            if st.shut_down || st.state != SpeechState::Speaking {
                return;
            }
            let Some(active) = st.active.as_ref() else {
                return;
            };
            let id = active.id;
            st.state = SpeechState::Interrupted;
            st.push_event(SpeechEvent::Interrupted { id });
            st.waker.clone()
        };
        invoke_waker(waker);
    }

    fn handle_resumed(&self, id: UtteranceId) {
        let waker = {
            let mut st = self.lock_state();
            if st.shut_down || !matches!(st.state, SpeechState::Paused | SpeechState::Interrupted) {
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
        let (should_drain, waker) = {
            let mut st = self.lock_state();
            if st.shut_down {
                return;
            }
            if st.active.as_ref().is_none_or(|a| a.id != id) {
                return;
            }
            st.active = None;
            st.push_event(event);
            let drain = match st.advance_queue() {
                Some(next) => st.enqueue_op(BackendOp::Speak(next)),
                None => st.enqueue_op(BackendOp::Idle),
            };
            (drain, st.waker.clone())
        };
        let extra_wake = if should_drain { self.drain_backend_ops() } else { None };
        invoke_waker(waker.or(extra_wake));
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

    pub(crate) fn on_interrupted(&self) {
        if let Some(e) = self.engine.upgrade() {
            e.handle_interrupted();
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