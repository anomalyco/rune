use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

const ENCODE_PENDING: u8 = 0;
const ENCODE_SUBMITTED: u8 = 1;
const ENCODE_COMPLETED: u8 = 2;
const ENCODE_DROPPED: u8 = 3;

/// Collision-free identity of a `wgpu::CommandEncoder`, using a monotonic non-reusable ID on
/// Rune's native Metal backend and the exact generational backend handle ID fed to
/// `wgpu::CommandEncoder::hash` on `wgpu-core` and WebGPU backends (zero heap allocation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EncoderKey {
    Metal(u64),
    Inline { len: u8, bytes: [u8; 32] },
    Heap(Box<[u8]>),
}

struct ExactHashCapture {
    len: usize,
    inline: [u8; 32],
    heap: Vec<u8>,
}

impl ExactHashCapture {
    #[inline]
    fn new() -> Self {
        Self {
            len: 0,
            inline: [0u8; 32],
            heap: Vec::new(),
        }
    }

    #[inline]
    fn push_raw(&mut self, slice: &[u8]) {
        if self.heap.is_empty() && self.len.saturating_add(slice.len()) <= self.inline.len() {
            self.inline[self.len..self.len + slice.len()].copy_from_slice(slice);
            self.len += slice.len();
        } else {
            if self.heap.is_empty() {
                self.heap.reserve(self.len.saturating_add(slice.len()));
                self.heap.extend_from_slice(&self.inline[..self.len]);
            }
            self.heap.extend_from_slice(slice);
            self.len += slice.len();
        }
    }

    #[inline]
    fn into_key(self) -> EncoderKey {
        if self.heap.is_empty() {
            EncoderKey::Inline {
                len: self.len as u8,
                bytes: self.inline,
            }
        } else {
            EncoderKey::Heap(self.heap.into_boxed_slice())
        }
    }
}

impl Hasher for ExactHashCapture {
    #[inline]
    fn finish(&self) -> u64 {
        0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let len = (bytes.len() as u64).to_le_bytes();
        self.push_raw(&len);
        self.push_raw(bytes);
    }
}

impl EncoderKey {
    #[inline]
    pub fn from_encoder(encoder: &rune_gpu::CommandEncoder) -> Self {
        if let Some(id) = rune_gpu::metal_encoder_id(encoder) {
            return Self::Metal(id);
        }
        let mut capture = ExactHashCapture::new();
        encoder.hash(&mut capture);
        capture.into_key()
    }
}

/// Lock-free per-physical-target encode/submission synchronization shared between one `Target`
/// and every live unsubmitted `EncodeToken` whose `CommandEncoder` recorded a render pass
/// (cached or uncached) into that physical target texture.
#[derive(Default)]
pub struct TargetEncodeSync {
    /// Non-zero monotonic sequence of the latest render pass recorded into this physical target
    /// (`0` = never encoded or invalidated).
    latest_seq: AtomicU64,
    /// Sequence confirmed as the most recent submitted write to this physical target
    /// (`0` = unconfirmed or invalidated).
    confirmed_seq: AtomicU64,
    /// Live unsubmitted encoders that recorded a render pass into this physical target and
    /// have neither passed through `before_submit` nor dropped/completed.
    unsubmitted: AtomicU32,
    /// Live unsubmitted encoders that recorded a pass sampling this physical target without
    /// re-encoding it (e.g. cached backdrop-blur pyramid reuse).
    unsubmitted_readers: AtomicU32,
}

impl TargetEncodeSync {
    #[inline]
    pub fn is_confirmed(&self) -> bool {
        if self.unsubmitted.load(Ordering::Acquire) != 0 {
            return false;
        }
        let latest = self.latest_seq.load(Ordering::Acquire);
        latest != 0 && self.confirmed_seq.load(Ordering::Acquire) == latest
    }

    #[inline]
    pub fn has_unsubmitted(&self) -> bool {
        self.unsubmitted.load(Ordering::Acquire) != 0
    }

    #[inline]
    pub fn has_unsubmitted_readers(&self) -> bool {
        self.unsubmitted_readers.load(Ordering::Acquire) != 0
    }

    #[inline]
    #[doc(hidden)]
    pub fn on_read(&self) {
        self.unsubmitted_readers.fetch_add(1, Ordering::AcqRel);
    }

    #[inline]
    fn on_read_finish(&self) {
        self.unsubmitted_readers.fetch_sub(1, Ordering::AcqRel);
    }

    #[inline]
    pub fn invalidate(&self) {
        self.confirmed_seq.store(0, Ordering::Release);
        self.latest_seq.store(0, Ordering::Release);
    }

    #[inline]
    #[doc(hidden)]
    pub fn on_record(&self, seq: u64) {
        self.unsubmitted.fetch_add(1, Ordering::AcqRel);
        self.confirmed_seq.store(0, Ordering::Release);
        self.latest_seq.store(seq, Ordering::Release);
    }

    #[inline]
    fn on_submit(&self, seq: u64) {
        if self.latest_seq.load(Ordering::Acquire) == seq {
            self.confirmed_seq.store(seq, Ordering::Release);
        } else {
            // An older held encoder submitted out of order after a newer pass or invalidation and
            // will overwrite this physical target's GPU texture: invalidate unconditionally.
            self.confirmed_seq.store(0, Ordering::Release);
            self.latest_seq.store(0, Ordering::Release);
        }
        self.unsubmitted.fetch_sub(1, Ordering::AcqRel);
    }

    #[inline]
    fn on_drop_unsubmitted(&self, seq: u64) {
        let _cleared_confirmed =
            self.confirmed_seq
                .compare_exchange(seq, 0, Ordering::AcqRel, Ordering::Acquire);
        let _cleared_latest =
            self.latest_seq
                .compare_exchange(seq, 0, Ordering::AcqRel, Ordering::Acquire);
        self.unsubmitted.fetch_sub(1, Ordering::AcqRel);
    }

    #[inline]
    fn on_drop_after_before_submit(&self, seq: u64) {
        let _cleared_confirmed =
            self.confirmed_seq
                .compare_exchange(seq, 0, Ordering::AcqRel, Ordering::Acquire);
        let _cleared_latest =
            self.latest_seq
                .compare_exchange(seq, 0, Ordering::AcqRel, Ordering::Acquire);
    }

    #[inline]
    fn on_untracked_complete(&self) {
        self.confirmed_seq.store(0, Ordering::Release);
        self.latest_seq.store(0, Ordering::Release);
        self.unsubmitted.fetch_sub(1, Ordering::AcqRel);
    }
}

struct EncodeToken {
    encoder_key: EncoderKey,
    targets: Vec<(Arc<TargetEncodeSync>, u64)>,
    readers: Vec<Arc<TargetEncodeSync>>,
    state: AtomicU8,
}

struct EncodeDropGuard {
    token: Arc<EncodeToken>,
    completed: bool,
}

impl EncodeDropGuard {
    #[inline]
    fn complete(&mut self) {
        self.completed = true;
        if self
            .token
            .state
            .compare_exchange(
                ENCODE_PENDING,
                ENCODE_COMPLETED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            for (sync, _) in &self.token.targets {
                sync.on_untracked_complete();
            }
            for sync in &self.token.readers {
                sync.on_read_finish();
            }
        }
    }
}

impl Drop for EncodeDropGuard {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        match self.token.state.swap(ENCODE_DROPPED, Ordering::AcqRel) {
            ENCODE_PENDING => {
                for (sync, seq) in &self.token.targets {
                    sync.on_drop_unsubmitted(*seq);
                }
                for sync in &self.token.readers {
                    sync.on_read_finish();
                }
            }
            ENCODE_SUBMITTED => {
                for (sync, seq) in &self.token.targets {
                    sync.on_drop_after_before_submit(*seq);
                }
            }
            _ => {}
        }
    }
}

/// Tracks all live unsubmitted `CommandEncoder`s that recorded isolated layer passes (cached or
/// uncached) so `Renderer::before_submit` confirms each touched physical target ONLY when that
/// encoder is its newest writer, and invalidates any target overwritten out of order by a
/// late-submitted encoder.
pub struct EncodeTracker {
    has_pending: AtomicBool,
    next_seq: AtomicU64,
    pending: Mutex<Vec<Arc<EncodeToken>>>,
}

impl Default for EncodeTracker {
    fn default() -> Self {
        Self {
            has_pending: AtomicBool::new(false),
            next_seq: AtomicU64::new(1),
            pending: Mutex::new(Vec::new()),
        }
    }
}

impl EncodeTracker {
    #[inline]
    pub fn alloc_seq(&self) -> u64 {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        if seq == 0 {
            self.next_seq.fetch_add(1, Ordering::Relaxed)
        } else {
            seq
        }
    }

    /// Registers one encoder and the `(TargetEncodeSync, seq)` pairs it wrote, attaching its
    /// completion/drop guard to `encoder.on_submitted_work_done`.
    pub fn record_encoder(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        targets: Vec<(Arc<TargetEncodeSync>, u64)>,
    ) {
        if targets.is_empty() {
            return;
        }
        let token = Arc::new(EncodeToken {
            encoder_key: EncoderKey::from_encoder(encoder),
            targets,
            readers: Vec::new(),
            state: AtomicU8::new(ENCODE_PENDING),
        });
        {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            pending.retain(|t| t.state.load(Ordering::Acquire) == ENCODE_PENDING);
            pending.push(Arc::clone(&token));
            self.has_pending.store(true, Ordering::Release);
        }
        let mut guard = EncodeDropGuard {
            token,
            completed: false,
        };
        encoder.on_submitted_work_done(move || {
            guard.complete();
        });
    }

    /// Registers one encoder holding a read dependency on a confirmed physical target (such as a
    /// reused backdrop-blur pyramid) so later writers allocate a fresh target while this encoder
    /// remains unsubmitted, preventing out-of-order submission overwrites.
    pub fn record_reader(&self, encoder: &mut rune_gpu::CommandEncoder, target: Arc<TargetEncodeSync>) {
        self.record_readers(encoder, vec![target]);
    }

    /// Registers one encoder holding read dependencies on multiple physical targets in a single
    /// pending token and completion guard (used by tiled cache compositing).
    #[doc(hidden)]
    pub fn record_readers(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        readers: Vec<Arc<TargetEncodeSync>>,
    ) {
        if readers.is_empty() {
            return;
        }
        for target in &readers {
            target.on_read();
        }
        let token = Arc::new(EncodeToken {
            encoder_key: EncoderKey::from_encoder(encoder),
            targets: Vec::new(),
            readers,
            state: AtomicU8::new(ENCODE_PENDING),
        });
        {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            pending.retain(|t| t.state.load(Ordering::Acquire) == ENCODE_PENDING);
            pending.push(Arc::clone(&token));
            self.has_pending.store(true, Ordering::Release);
        }
        let mut guard = EncodeDropGuard {
            token,
            completed: false,
        };
        encoder.on_submitted_work_done(move || {
            guard.complete();
        });
    }

    /// Processes `encoder` at `Renderer::before_submit`: removes its pending entry (if any),
    /// confirms every touched physical target iff `encoder` is its newest writer, and invalidates
    /// any target whose texture `encoder` is overwriting out of order.
    /// Steady frames with no pending layer encodes return after one atomic load.
    pub fn confirm_submit(&self, encoder: &rune_gpu::CommandEncoder) {
        if !self.has_pending.load(Ordering::Acquire) {
            return;
        }
        let key = EncoderKey::from_encoder(encoder);
        let mut first_match: Option<Arc<EncodeToken>> = None;
        let mut extra_matches: Vec<Arc<EncodeToken>> = Vec::new();
        {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            pending.retain(|tok| {
                if tok.state.load(Ordering::Acquire) != ENCODE_PENDING {
                    return false;
                }
                if tok.encoder_key == key {
                    if tok
                        .state
                        .compare_exchange(
                            ENCODE_PENDING,
                            ENCODE_SUBMITTED,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_ok()
                    {
                        if first_match.is_none() {
                            first_match = Some(Arc::clone(tok));
                        } else {
                            extra_matches.push(Arc::clone(tok));
                        }
                    }
                    return false;
                }
                true
            });
            self.has_pending.store(!pending.is_empty(), Ordering::Release);
        }
        for tok in first_match.iter().chain(&extra_matches) {
            for (sync, seq) in &tok.targets {
                sync.on_submit(*seq);
            }
            for sync in &tok.readers {
                sync.on_read_finish();
            }
        }
    }

    /// Prunes already-submitted or dropped encoder tokens at `prepare` time while keeping all live
    /// unsubmitted encoders tracked so any late out-of-order submit still invalidates its targets.
    pub fn prune_finished(&mut self) {
        if self.has_pending.load(Ordering::Acquire) {
            let pending = self.pending.get_mut().unwrap_or_else(|e| e.into_inner());
            pending.retain(|tok| tok.state.load(Ordering::Acquire) == ENCODE_PENDING);
            self.has_pending.store(!pending.is_empty(), Ordering::Release);
        }
    }
}
