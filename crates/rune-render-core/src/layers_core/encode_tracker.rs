use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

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

#[cfg(test)]
mod tests {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    use super::{EncoderKey, ExactHashCapture};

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
}
