use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use rune_core::SmallBuf;

const ENCODE_PENDING: u8 = 0;
const ENCODE_SUBMITTED: u8 = 1;
const ENCODE_COMPLETED: u8 = 2;
const ENCODE_DROPPED: u8 = 3;

/// Lossless capture of a `rune_gpu::CommandEncoder`'s `Hash` stream, collision-free within the
/// active backend's encoder-ID scope: captures a single `u64` directly as [`Self::Id`] across all
/// direct backends (process-wide monotonic on Metal, DX12, Vulkan, and WebGPU; per-device starting
/// at `1` on `Noop`), and falls back to the exact length-prefixed byte stream for multi-write
/// encoders.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum EncoderKey {
    Id(u64),
    Inline { len: u8, bytes: [u8; 32] },
    Heap(Box<[u8]>),
}

enum ExactHashCapture {
    Empty,
    OneU64(u64),
    Inline { len: u8, bytes: [u8; 32] },
    Heap(Vec<u8>),
}

impl ExactHashCapture {
    #[inline]
    fn push_raw(&mut self, slice: &[u8]) {
        match self {
            Self::Empty => {
                if slice.len() <= 32 {
                    let mut bytes = [0u8; 32];
                    bytes[..slice.len()].copy_from_slice(slice);
                    *self = Self::Inline { len: slice.len() as u8, bytes };
                } else {
                    *self = Self::Heap(slice.to_vec());
                }
            }
            Self::OneU64(first) => {
                let first = *first;
                let mut bytes = [0u8; 32];
                bytes[..8].copy_from_slice(&8u64.to_le_bytes());
                bytes[8..16].copy_from_slice(&first.to_ne_bytes());
                *self = Self::Inline { len: 16, bytes };
                self.push_raw(slice);
            }
            Self::Inline { len, bytes } => {
                let cur = usize::from(*len);
                if cur.saturating_add(slice.len()) <= bytes.len() {
                    bytes[cur..cur + slice.len()].copy_from_slice(slice);
                    *len = (cur + slice.len()) as u8;
                } else {
                    let mut heap = Vec::with_capacity(cur.saturating_add(slice.len()));
                    heap.extend_from_slice(&bytes[..cur]);
                    heap.extend_from_slice(slice);
                    *self = Self::Heap(heap);
                }
            }
            Self::Heap(heap) => {
                heap.extend_from_slice(slice);
            }
        }
    }

    #[inline]
    fn into_key(self) -> EncoderKey {
        match self {
            Self::Empty => EncoderKey::Inline { len: 0, bytes: [0u8; 32] },
            Self::OneU64(id) => EncoderKey::Id(id),
            Self::Inline { len, bytes } => EncoderKey::Inline { len, bytes },
            Self::Heap(heap) => EncoderKey::Heap(heap.into_boxed_slice()),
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

    #[inline]
    fn write_u64(&mut self, i: u64) {
        if matches!(self, Self::Empty) {
            *self = Self::OneU64(i);
        } else {
            self.write(&i.to_ne_bytes());
        }
    }
}

impl EncoderKey {
    #[inline]
    pub fn from_encoder(encoder: &rune_gpu::CommandEncoder) -> Self {
        if let Some(id) = rune_gpu::metal_encoder_id(encoder) {
            return Self::Id(id);
        }
        let mut capture = ExactHashCapture::Empty;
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

const INLINE_SUBMIT_MATCHES: usize = 4;
const INLINE_TOKEN_TARGETS: usize = 8;

type TargetEntry = (Arc<TargetEncodeSync>, u64);

enum TokenTargets {
    Empty,
    One(TargetEntry),
    Many(SmallBuf<TargetEntry, INLINE_TOKEN_TARGETS>),
}

impl TokenTargets {
    #[inline]
    fn from_vec(mut targets: Vec<TargetEntry>) -> Self {
        match targets.len() {
            0 => Self::Empty,
            1 => targets.pop().map_or(Self::Empty, Self::One),
            _ => Self::Many(SmallBuf::from_vec(targets)),
        }
    }

    #[inline]
    fn from_buf<const N: usize>(mut targets: SmallBuf<TargetEntry, N>) -> Self {
        match targets.len() {
            0 => Self::Empty,
            1 => targets.pop().map_or(Self::Empty, Self::One),
            _ if targets.spilled() => Self::Many(SmallBuf::from_vec(targets.into_vec())),
            _ => Self::Many(targets.into_iter().collect()),
        }
    }

    #[inline]
    fn for_each(&self, mut f: impl FnMut(&TargetEntry)) {
        match self {
            Self::Empty => {}
            Self::One(entry) => f(entry),
            Self::Many(entries) => {
                for entry in entries {
                    f(entry);
                }
            }
        }
    }
}

enum TokenReaders {
    Empty,
    One(Arc<TargetEncodeSync>),
    Many(Vec<Arc<TargetEncodeSync>>),
}

impl TokenReaders {
    #[inline]
    fn from_vec(mut readers: Vec<Arc<TargetEncodeSync>>) -> Self {
        match readers.len() {
            0 => Self::Empty,
            1 => readers.pop().map_or(Self::Empty, Self::One),
            _ => Self::Many(readers),
        }
    }

    #[inline]
    fn as_slice(&self) -> &[Arc<TargetEncodeSync>] {
        match self {
            Self::Empty => &[],
            Self::One(entry) => core::slice::from_ref(entry),
            Self::Many(entries) => entries.as_slice(),
        }
    }
}

struct EncodeToken {
    encoder_key: EncoderKey,
    targets: TokenTargets,
    readers: TokenReaders,
    state: AtomicU8,
}

#[cold]
#[inline(never)]
fn push_extra_match(extra: &mut Vec<Arc<EncodeToken>>, tok: Arc<EncodeToken>) {
    extra.push(tok);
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
            self.token.targets.for_each(|(sync, _)| sync.on_untracked_complete());
            for sync in self.token.readers.as_slice() {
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
                self.token.targets.for_each(|(sync, seq)| sync.on_drop_unsubmitted(*seq));
                for sync in self.token.readers.as_slice() {
                    sync.on_read_finish();
                }
            }
            ENCODE_SUBMITTED => {
                self.token.targets.for_each(|(sync, seq)| sync.on_drop_after_before_submit(*seq));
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

    fn push_token(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        targets: TokenTargets,
        readers: TokenReaders,
    ) {
        let token = Arc::new(EncodeToken {
            encoder_key: EncoderKey::from_encoder(encoder),
            targets,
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
        self.push_token(encoder, TokenTargets::from_vec(targets), TokenReaders::Empty);
    }

    /// Registers one encoder and the single `(TargetEncodeSync, seq)` pair it wrote without
    /// allocating a temporary `Vec`, attaching its completion/drop guard to
    /// `encoder.on_submitted_work_done`.
    pub fn record_encoder_one(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        sync: Arc<TargetEncodeSync>,
        seq: u64,
    ) {
        self.push_token(encoder, TokenTargets::One((sync, seq)), TokenReaders::Empty);
    }

    /// Registers one encoder and the `(TargetEncodeSync, seq)` pairs collected in an inline-backed
    /// buffer without allocating a temporary `Vec` when the batch fits inline.
    #[doc(hidden)]
    pub fn record_encoder_buf<const N: usize>(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        targets: SmallBuf<(Arc<TargetEncodeSync>, u64), N>,
    ) {
        if targets.is_empty() {
            return;
        }
        self.push_token(encoder, TokenTargets::from_buf(targets), TokenReaders::Empty);
    }

    /// Registers one encoder holding a read dependency on a confirmed physical target (such as a
    /// reused backdrop-blur pyramid) so later writers allocate a fresh target while this encoder
    /// remains unsubmitted, preventing out-of-order submission overwrites.
    pub fn record_reader(&self, encoder: &mut rune_gpu::CommandEncoder, target: Arc<TargetEncodeSync>) {
        target.on_read();
        self.push_token(encoder, TokenTargets::Empty, TokenReaders::One(target));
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
        self.push_token(encoder, TokenTargets::Empty, TokenReaders::from_vec(readers));
    }

    /// Compacts `pending` in place (preserving relative FIFO order), drops stale entries, and moves
    /// matched `Arc<EncodeToken>` handles out without cloning so the caller notifies targets and
    /// releases tokens outside the mutex.
    fn take_submitted(
        &self,
        key: &EncoderKey,
    ) -> ([Option<Arc<EncodeToken>>; INLINE_SUBMIT_MATCHES], usize, Vec<Arc<EncodeToken>>) {
        let mut inline_matches: [Option<Arc<EncodeToken>>; INLINE_SUBMIT_MATCHES] =
            [const { None }; INLINE_SUBMIT_MATCHES];
        let mut inline_len = 0usize;
        let mut extra_matches: Vec<Arc<EncodeToken>> = Vec::new();
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        for tok in pending.extract_if(.., |tok| {
            tok.state.load(Ordering::Acquire) != ENCODE_PENDING || tok.encoder_key == *key
        }) {
            if tok.state.load(Ordering::Acquire) == ENCODE_PENDING
                && tok.encoder_key == *key
                && tok
                    .state
                    .compare_exchange(
                        ENCODE_PENDING,
                        ENCODE_SUBMITTED,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
            {
                if inline_len < inline_matches.len() {
                    inline_matches[inline_len] = Some(tok);
                    inline_len += 1;
                } else {
                    push_extra_match(&mut extra_matches, tok);
                }
            }
        }
        self.has_pending.store(!pending.is_empty(), Ordering::Release);
        (inline_matches, inline_len, extra_matches)
    }

    fn confirm_submit_key(&self, key: &EncoderKey) {
        let (inline_matches, inline_len, extra_matches) = self.take_submitted(key);
        for tok in inline_matches[..inline_len].iter().flatten().chain(&extra_matches) {
            tok.targets.for_each(|(sync, seq)| sync.on_submit(*seq));
            for sync in tok.readers.as_slice() {
                sync.on_read_finish();
            }
        }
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
        self.confirm_submit_key(&key);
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

#[cfg(test)]
mod tests {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::{Arc, Weak};

    use rune_core::SmallBuf;

    use super::{
        ENCODE_COMPLETED, ENCODE_DROPPED, ENCODE_PENDING, ENCODE_SUBMITTED, EncodeDropGuard,
        EncodeToken, EncodeTracker, EncoderKey, ExactHashCapture, INLINE_SUBMIT_MATCHES,
        INLINE_TOKEN_TARGETS, TargetEncodeSync, TokenReaders, TokenTargets,
    };

    fn capture_key<T: Hash>(value: &T) -> EncoderKey {
        let mut capture = ExactHashCapture::Empty;
        value.hash(&mut capture);
        capture.into_key()
    }

    fn hash_of(key: &EncoderKey) -> u64 {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        hasher.finish()
    }

    #[test]
    fn exact_hash_capture_single_u64_and_lossless_transitions() {
        // Single u64 writes capture directly as EncoderKey::Id.
        assert_eq!(capture_key(&0u64), EncoderKey::Id(0));
        assert_eq!(capture_key(&42u64), EncoderKey::Id(42));
        assert_eq!(capture_key(&u64::MAX), EncoderKey::Id(u64::MAX));
        assert_ne!(capture_key(&1u64), capture_key(&2u64));
        assert_eq!(hash_of(&capture_key(&42u64)), hash_of(&EncoderKey::Id(42)));

        // Second write transitions OneU64 into the exact length-prefixed inline byte buffer.
        let one = capture_key(&1u64);
        let pair = capture_key(&(1u64, 2u64));
        let swapped = capture_key(&(2u64, 1u64));
        assert!(matches!(pair, EncoderKey::Inline { len: 32, .. }));
        assert_ne!(pair, one);
        assert_ne!(pair, swapped);
        assert_eq!(pair.clone(), pair);

        // Matches raw framed writes of the same two u64 values.
        let mut raw = ExactHashCapture::Empty;
        raw.write(&1u64.to_ne_bytes());
        raw.write(&2u64.to_ne_bytes());
        assert_eq!(pair, raw.into_key());

        // Single u64 followed by an empty slice stays distinct from the bare u64.
        let mut with_empty = ExactHashCapture::Empty;
        with_empty.write_u64(1);
        with_empty.write(&[]);
        let with_empty_key = with_empty.into_key();
        assert!(matches!(with_empty_key, EncoderKey::Inline { len: 24, .. }));
        assert_ne!(with_empty_key, one);

        // Overflowing past 32 bytes spills cleanly to Heap (48 bytes for three u64s).
        let triple = capture_key(&(1u64, 2u64, 3u64));
        assert!(matches!(&triple, EncoderKey::Heap(bytes) if bytes.len() == 48));
        assert_ne!(triple, pair);

        // Empty capture stays distinct from Id(0).
        let empty = ExactHashCapture::Empty.into_key();
        assert_eq!(empty, EncoderKey::Inline { len: 0, bytes: [0u8; 32] });
        assert_ne!(empty, EncoderKey::Id(0));
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn test_device() -> Option<rune_gpu::Device> {
        let instance =
            rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
        if let Ok(adapter) = rune_core::task::block_on(
            instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
        ) && let Ok((device, _queue)) = rune_core::task::block_on(
            adapter.request_device(&rune_gpu::DeviceDescriptor::default()),
        ) {
            return Some(device);
        }
        #[cfg(feature = "test-gpu-noop")]
        {
            let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
            descriptor.backends = rune_gpu::Backends::NOOP;
            descriptor.backend_options.noop.enable = true;
            let instance = rune_gpu::Instance::new(descriptor);
            let adapter = rune_core::task::block_on(
                instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
            )
            .expect("request noop adapter");
            let (device, _queue) = rune_core::task::block_on(
                adapter.request_device(&rune_gpu::DeviceDescriptor::default()),
            )
            .expect("request noop device");
            Some(device)
        }
        #[cfg(not(feature = "test-gpu-noop"))]
        {
            None
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn from_encoder_returns_stable_distinct_id_keys() {
        #[cfg(feature = "test-gpu-noop")]
        let device = test_device().expect("noop test device");
        #[cfg(not(feature = "test-gpu-noop"))]
        let Some(device) = test_device() else {
            return;
        };
        let enc_a = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor::default());
        let enc_b = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor::default());
        let key_a1 = EncoderKey::from_encoder(&enc_a);
        let key_a2 = EncoderKey::from_encoder(&enc_a);
        let key_b = EncoderKey::from_encoder(&enc_b);
        assert!(matches!(key_a1, EncoderKey::Id(_)), "expected Id key, got {key_a1:?}");
        assert!(matches!(key_b, EncoderKey::Id(_)), "expected Id key, got {key_b:?}");
        assert_eq!(key_a1, key_a2);
        assert_ne!(key_a1, key_b);
    }

    #[test]
    fn token_storage_inlines_single_and_spills_many() {
        let s1 = Arc::new(TargetEncodeSync::default());
        let s2 = Arc::new(TargetEncodeSync::default());

        let empty_t = TokenTargets::from_vec(Vec::new());
        assert!(matches!(empty_t, TokenTargets::Empty));
        assert_eq!(empty_t.len(), 0);

        let one_t = TokenTargets::from_vec(vec![(Arc::clone(&s1), 7)]);
        assert!(matches!(one_t, TokenTargets::One(_)));
        assert_eq!(one_t.len(), 1);
        assert!(Arc::ptr_eq(&one_t.get(0).unwrap().0, &s1));
        assert_eq!(one_t.get(0).unwrap().1, 7);

        let many_t = TokenTargets::from_vec(vec![(Arc::clone(&s1), 1), (Arc::clone(&s2), 2)]);
        assert!(matches!(many_t, TokenTargets::Many(_)));
        assert_eq!(many_t.len(), 2);
        assert!(Arc::ptr_eq(&many_t.get(1).unwrap().0, &s2));
        assert_eq!(many_t.get(1).unwrap().1, 2);

        let empty_r = TokenReaders::from_vec(Vec::new());
        assert!(matches!(empty_r, TokenReaders::Empty));
        assert!(empty_r.as_slice().is_empty());

        let one_r = TokenReaders::from_vec(vec![Arc::clone(&s1)]);
        assert!(matches!(one_r, TokenReaders::One(_)));
        assert_eq!(one_r.as_slice().len(), 1);
        assert!(Arc::ptr_eq(&one_r.as_slice()[0], &s1));

        let many_r = TokenReaders::from_vec(vec![Arc::clone(&s1), Arc::clone(&s2)]);
        assert!(matches!(many_r, TokenReaders::Many(_)));
        assert_eq!(many_r.as_slice().len(), 2);
        assert!(Arc::ptr_eq(&many_r.as_slice()[1], &s2));
    }

    #[test]
    fn confirm_submit_moves_tokens_without_cloning_preserves_order_and_spills() {
        let tracker = EncodeTracker::default();
        let key_a = EncoderKey::Id(1);
        let key_b = EncoderKey::Id(2);
        let key_c = EncoderKey::Id(3);
        let writer_b = Arc::new(TargetEncodeSync::default());
        let reader_b = Arc::new(TargetEncodeSync::default());
        writer_b.on_record(42);
        reader_b.on_read();

        let make_target_tok = |key: &EncoderKey, seq: u64, state: u8| {
            Arc::new(EncodeToken {
                encoder_key: key.clone(),
                targets: TokenTargets::One((Arc::new(TargetEncodeSync::default()), seq)),
                readers: TokenReaders::Empty,
                state: AtomicU8::new(state),
            })
        };

        let count_a = INLINE_SUBMIT_MATCHES + 2;
        let mut weaks: Vec<Weak<EncodeToken>> = Vec::with_capacity(count_a);
        {
            let mut pending = tracker.pending.lock().unwrap();
            pending.push(make_target_tok(&key_a, 99, ENCODE_DROPPED));
            for i in 0..count_a {
                let tok = make_target_tok(&key_a, (i + 1) as u64, ENCODE_PENDING);
                weaks.push(Arc::downgrade(&tok));
                pending.push(tok);
                if i == 1 {
                    pending.push(Arc::new(EncodeToken {
                        encoder_key: key_b.clone(),
                        targets: TokenTargets::One((Arc::clone(&writer_b), 42)),
                        readers: TokenReaders::Empty,
                        state: AtomicU8::new(ENCODE_PENDING),
                    }));
                } else if i == 3 {
                    pending.push(make_target_tok(&key_c, 100, ENCODE_COMPLETED));
                    pending.push(Arc::new(EncodeToken {
                        encoder_key: key_b.clone(),
                        targets: TokenTargets::Empty,
                        readers: TokenReaders::One(Arc::clone(&reader_b)),
                        state: AtomicU8::new(ENCODE_PENDING),
                    }));
                }
            }
            tracker.has_pending.store(true, Ordering::Release);
        }
        assert!(weaks.iter().all(|w| w.strong_count() == 1));

        let (inline, inline_len, extra) = tracker.take_submitted(&key_a);
        assert_eq!(inline_len, INLINE_SUBMIT_MATCHES);
        assert_eq!(extra.len(), count_a - INLINE_SUBMIT_MATCHES);
        let seqs: Vec<u64> = inline[..inline_len]
            .iter()
            .flatten()
            .chain(&extra)
            .map(|tok| {
                assert_eq!(Arc::strong_count(tok), 1, "matched token must move without cloning");
                assert_eq!(tok.state.load(Ordering::Acquire), ENCODE_SUBMITTED);
                tok.targets.get(0).unwrap().1
            })
            .collect();
        assert_eq!(seqs, (1..=count_a as u64).collect::<Vec<_>>());
        assert!(weaks.iter().all(|w| w.strong_count() == 1));

        {
            let pending = tracker.pending.lock().unwrap();
            assert_eq!(pending.len(), 2);
            assert!(matches!(pending[0].targets, TokenTargets::One(_)));
            assert!(matches!(pending[1].readers, TokenReaders::One(_)));
        }
        assert!(tracker.has_pending.load(Ordering::Acquire));

        drop((inline, extra));
        assert!(weaks.iter().all(|w| w.strong_count() == 0));

        tracker.confirm_submit_key(&key_b);
        assert!(writer_b.is_confirmed());
        assert!(!reader_b.has_unsubmitted_readers());
        assert!(!tracker.has_pending.load(Ordering::Acquire));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn record_reader_inlines_single_entry_and_confirm_submit_releases() {
        #[cfg(feature = "test-gpu-noop")]
        let device = test_device().expect("noop test device");
        #[cfg(not(feature = "test-gpu-noop"))]
        let Some(device) = test_device() else {
            return;
        };
        let mut enc = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor::default());
        let tracker = EncodeTracker::default();
        let sync = Arc::new(TargetEncodeSync::default());
        tracker.record_reader(&mut enc, Arc::clone(&sync));
        assert!(sync.has_unsubmitted_readers());
        {
            let pending = tracker.pending.lock().unwrap();
            assert_eq!(pending.len(), 1);
            assert!(matches!(pending[0].targets, TokenTargets::Empty));
            assert!(matches!(&pending[0].readers, TokenReaders::One(r) if Arc::ptr_eq(r, &sync)));
        }
        tracker.confirm_submit(&enc);
        assert!(!sync.has_unsubmitted_readers());
        assert!(!tracker.has_pending.load(Ordering::Acquire));
    }

    impl TokenTargets {
        fn len(&self) -> usize {
            match self {
                Self::Empty => 0,
                Self::One(_) => 1,
                Self::Many(entries) => entries.len(),
            }
        }

        fn get(&self, index: usize) -> Option<&(Arc<TargetEncodeSync>, u64)> {
            match self {
                Self::Empty => None,
                Self::One(entry) => (index == 0).then_some(entry),
                Self::Many(entries) => entries.get(index),
            }
        }
    }

    fn collect_target_entries(targets: &TokenTargets) -> Vec<(Arc<TargetEncodeSync>, u64)> {
        let mut out = Vec::new();
        targets.for_each(|(sync, seq)| out.push((Arc::clone(sync), *seq)));
        out
    }

    #[test]
    fn token_targets_from_buf_inlines_and_spills_preserving_order() {
        assert!(matches!(TokenTargets::from_buf(SmallBuf::<_, 4>::new()), TokenTargets::Empty));
        assert!(matches!(TokenTargets::from_buf(SmallBuf::<_, 8>::new()), TokenTargets::Empty));

        let single_sync = Arc::new(TargetEncodeSync::default());
        let mut one_buf: SmallBuf<_, 4> = SmallBuf::new();
        one_buf.push((Arc::clone(&single_sync), 11));
        let one = TokenTargets::from_buf(one_buf);
        assert!(matches!(&one, TokenTargets::One((s, 11)) if Arc::ptr_eq(s, &single_sync)));
        let one_entries = collect_target_entries(&one);
        assert_eq!(one_entries.len(), 1);
        assert!(Arc::ptr_eq(&one_entries[0].0, &single_sync));

        // 4 entries from SmallBuf<_, 4> stay inline inside TokenTargets::Many.
        let syncs_4: Vec<_> = (0..4).map(|_| Arc::new(TargetEncodeSync::default())).collect();
        let mut buf_4: SmallBuf<_, 4> = SmallBuf::new();
        for (i, s) in syncs_4.iter().enumerate() {
            buf_4.push((Arc::clone(s), (i + 1) as u64));
        }
        let many_4 = TokenTargets::from_buf(buf_4);
        assert!(matches!(&many_4, TokenTargets::Many(b) if !b.spilled() && b.len() == 4));
        let got_4 = collect_target_entries(&many_4);
        assert_eq!(got_4.iter().map(|(_, seq)| *seq).collect::<Vec<_>>(), vec![1, 2, 3, 4]);
        assert!(got_4.iter().zip(&syncs_4).all(|((a, _), b)| Arc::ptr_eq(a, b)));

        // Caller-spilled SmallBuf<_, 4> of 5 entries reuses its existing Vec in order.
        let syncs_5: Vec<_> = (0..5).map(|_| Arc::new(TargetEncodeSync::default())).collect();
        let mut buf_5: SmallBuf<_, 4> = SmallBuf::new();
        for (i, s) in syncs_5.iter().enumerate() {
            buf_5.push((Arc::clone(s), (i + 10) as u64));
        }
        assert!(buf_5.spilled());
        let many_5 = TokenTargets::from_buf(buf_5);
        assert!(matches!(&many_5, TokenTargets::Many(b) if b.spilled() && b.len() == 5));
        assert_eq!(
            collect_target_entries(&many_5).iter().map(|(_, seq)| *seq).collect::<Vec<_>>(),
            vec![10, 11, 12, 13, 14],
        );

        // Exact inline cap (INLINE_TOKEN_TARGETS) stays inline; cap + 1 spills.
        let mut buf_cap: SmallBuf<_, INLINE_TOKEN_TARGETS> = SmallBuf::new();
        for i in 0..INLINE_TOKEN_TARGETS {
            buf_cap.push((Arc::new(TargetEncodeSync::default()), (i + 1) as u64));
        }
        let many_cap = TokenTargets::from_buf(buf_cap);
        assert!(matches!(
            &many_cap,
            TokenTargets::Many(b) if !b.spilled() && b.len() == INLINE_TOKEN_TARGETS,
        ));

        let mut buf_spill: SmallBuf<_, INLINE_TOKEN_TARGETS> = SmallBuf::new();
        for i in 0..=INLINE_TOKEN_TARGETS {
            buf_spill.push((Arc::new(TargetEncodeSync::default()), (i + 1) as u64));
        }
        let many_spill = TokenTargets::from_buf(buf_spill);
        assert!(matches!(
            &many_spill,
            TokenTargets::Many(b) if b.spilled() && b.len() == INLINE_TOKEN_TARGETS + 1,
        ));
        assert_eq!(
            collect_target_entries(&many_spill).iter().map(|(_, seq)| *seq).collect::<Vec<_>>(),
            (1..=(INLINE_TOKEN_TARGETS + 1) as u64).collect::<Vec<_>>(),
        );

        // Inline caller buffer larger than INLINE_TOKEN_TARGETS spills cleanly into Many.
        let mut buf_wide: SmallBuf<_, { INLINE_TOKEN_TARGETS + 4 }> = SmallBuf::new();
        for i in 0..(INLINE_TOKEN_TARGETS + 2) {
            buf_wide.push((Arc::new(TargetEncodeSync::default()), (i + 100) as u64));
        }
        assert!(!buf_wide.spilled());
        let many_wide = TokenTargets::from_buf(buf_wide);
        assert!(matches!(
            &many_wide,
            TokenTargets::Many(b) if b.spilled() && b.len() == INLINE_TOKEN_TARGETS + 2,
        ));
        assert_eq!(
            collect_target_entries(&many_wide).iter().map(|(_, seq)| *seq).collect::<Vec<_>>(),
            (100..(100 + INLINE_TOKEN_TARGETS + 2) as u64).collect::<Vec<_>>(),
        );
    }

    #[test]
    fn token_targets_many_confirms_and_drops_all_entries() {
        for count in [3usize, INLINE_TOKEN_TARGETS + 1] {
            let tracker = EncodeTracker::default();
            let syncs: Vec<_> = (0..count)
                .map(|i| {
                    let s = Arc::new(TargetEncodeSync::default());
                    s.on_record((i + 1) as u64);
                    s
                })
                .collect();
            let mut buf: SmallBuf<_, INLINE_TOKEN_TARGETS> = SmallBuf::new();
            for (i, s) in syncs.iter().enumerate() {
                buf.push((Arc::clone(s), (i + 1) as u64));
            }
            let key = EncoderKey::Id(count as u64);
            let tok = Arc::new(EncodeToken {
                encoder_key: key.clone(),
                targets: TokenTargets::from_buf(buf),
                readers: TokenReaders::Empty,
                state: AtomicU8::new(ENCODE_PENDING),
            });
            let guard = EncodeDropGuard { token: Arc::clone(&tok), completed: false };
            tracker.pending.lock().unwrap().push(tok);
            tracker.has_pending.store(true, Ordering::Release);

            tracker.confirm_submit_key(&key);
            assert!(syncs.iter().all(|s| s.is_confirmed()));
            assert!(!tracker.has_pending.load(Ordering::Acquire));

            // Dropping the guard after before_submit without completion invalidates every entry.
            drop(guard);
            assert!(syncs.iter().all(|s| !s.is_confirmed() && !s.has_unsubmitted()));
        }

        // Dropping while still pending clears unsubmitted on every entry without confirming.
        let syncs: Vec<_> = (0..3)
            .map(|i| {
                let s = Arc::new(TargetEncodeSync::default());
                s.on_record((i + 1) as u64);
                s
            })
            .collect();
        let mut buf: SmallBuf<_, 4> = SmallBuf::new();
        for (i, s) in syncs.iter().enumerate() {
            buf.push((Arc::clone(s), (i + 1) as u64));
        }
        let guard = EncodeDropGuard {
            token: Arc::new(EncodeToken {
                encoder_key: EncoderKey::Id(99),
                targets: TokenTargets::from_buf(buf),
                readers: TokenReaders::Empty,
                state: AtomicU8::new(ENCODE_PENDING),
            }),
            completed: false,
        };
        drop(guard);
        assert!(syncs.iter().all(|s| !s.is_confirmed() && !s.has_unsubmitted()));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn record_encoder_one_and_buf_track_and_confirm_submit() {
        #[cfg(feature = "test-gpu-noop")]
        let device = test_device().expect("noop test device");
        #[cfg(not(feature = "test-gpu-noop"))]
        let Some(device) = test_device() else {
            return;
        };
        let tracker = EncodeTracker::default();

        // Empty buffer is a no-op.
        let mut enc_empty =
            device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor::default());
        tracker.record_encoder_buf(&mut enc_empty, SmallBuf::<_, 4>::new());
        assert!(!tracker.has_pending.load(Ordering::Acquire));

        // Single target via record_encoder_one stores TokenTargets::One and confirms.
        let mut enc_one =
            device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor::default());
        let s_one = Arc::new(TargetEncodeSync::default());
        let seq_one = tracker.alloc_seq();
        s_one.on_record(seq_one);
        tracker.record_encoder_one(&mut enc_one, Arc::clone(&s_one), seq_one);
        assert!(matches!(
            &tracker.pending.lock().unwrap()[0].targets,
            TokenTargets::One((s, seq)) if Arc::ptr_eq(s, &s_one) && *seq == seq_one,
        ));
        tracker.confirm_submit(&enc_one);
        assert!(s_one.is_confirmed());
        drop(enc_one);

        // Multi-target buffers stay inline up to INLINE_TOKEN_TARGETS and spill beyond it.
        for (count, expect_spilled) in [(3usize, false), (INLINE_TOKEN_TARGETS, false), (INLINE_TOKEN_TARGETS + 1, true)] {
            let mut enc =
                device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor::default());
            let mut syncs = Vec::with_capacity(count);
            let mut buf: SmallBuf<_, INLINE_TOKEN_TARGETS> = SmallBuf::new();
            for _ in 0..count {
                let sync = Arc::new(TargetEncodeSync::default());
                let seq = tracker.alloc_seq();
                sync.on_record(seq);
                buf.push((Arc::clone(&sync), seq));
                syncs.push(sync);
            }
            tracker.record_encoder_buf(&mut enc, buf);
            assert!(matches!(
                &tracker.pending.lock().unwrap()[0].targets,
                TokenTargets::Many(b) if b.len() == count && b.spilled() == expect_spilled,
            ));
            tracker.confirm_submit(&enc);
            assert!(syncs.iter().all(|s| s.is_confirmed()));
            drop(enc);
        }
        assert!(!tracker.has_pending.load(Ordering::Acquire));
    }
}
