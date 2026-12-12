//! Sole-ownership wrappers for `wgpu::Texture` and `wgpu::Buffer` that explicitly release GPU
//! allocations on `wasm32` without waiting for JS garbage collection, while deferring destruction
//! past `Queue::submit` whenever an unsubmitted `CommandEncoder` is open (W3C WebGPU §6.1).

use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Sole-ownership wrapper around [`wgpu::Texture`] (`!Clone`, zero size overhead).
///
/// On native targets, dropping simply drops the underlying handle. On `wasm32`, dropping calls
/// [`wgpu::Texture::destroy`] immediately when no tracked `CommandEncoder` is open, or defers
/// destruction until every active encoder open at drop time has submitted or dropped unsubmitted.
#[derive(Debug)]
pub struct OwnedTexture(Option<wgpu::Texture>);

/// Sole-ownership wrapper around [`wgpu::Buffer`] (`!Clone`, zero size overhead).
///
/// On native targets, dropping simply drops the underlying handle. On `wasm32`, dropping calls
/// [`wgpu::Buffer::destroy`] immediately when no tracked `CommandEncoder` is open, or defers
/// destruction until every active encoder open at drop time has submitted or dropped unsubmitted.
#[derive(Debug)]
pub struct OwnedBuffer(Option<wgpu::Buffer>);

const _: () = {
    assert!(std::mem::size_of::<OwnedTexture>() == std::mem::size_of::<wgpu::Texture>());
    assert!(std::mem::size_of::<OwnedBuffer>() == std::mem::size_of::<wgpu::Buffer>());
};

impl OwnedTexture {
    /// Takes sole ownership of `texture`.
    #[inline]
    pub fn new(texture: wgpu::Texture) -> Self {
        Self(Some(texture))
    }

    /// Consumes this wrapper and returns the inner [`wgpu::Texture`] without destroying it.
    #[inline]
    pub fn into_inner(mut self) -> wgpu::Texture {
        self.0.take().expect("OwnedTexture inner handle missing")
    }

    /// Clones a non-owning [`wgpu::Texture`] handle for secondary views or staging copies.
    #[inline]
    pub fn clone_handle(&self) -> wgpu::Texture {
        self.as_ref().clone()
    }
}

impl From<wgpu::Texture> for OwnedTexture {
    #[inline]
    fn from(texture: wgpu::Texture) -> Self {
        Self::new(texture)
    }
}

impl Deref for OwnedTexture {
    type Target = wgpu::Texture;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.0.as_ref().expect("OwnedTexture inner handle missing")
    }
}

impl AsRef<wgpu::Texture> for OwnedTexture {
    #[inline]
    fn as_ref(&self) -> &wgpu::Texture {
        self
    }
}

impl PartialEq for OwnedTexture {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_ref() == other.as_ref()
    }
}

impl PartialEq<wgpu::Texture> for OwnedTexture {
    #[inline]
    fn eq(&self, other: &wgpu::Texture) -> bool {
        self.as_ref() == other
    }
}

impl Drop for OwnedTexture {
    #[inline]
    fn drop(&mut self) {
        #[cfg(target_arch = "wasm32")]
        if let Some(texture) = self.0.take() {
            retire_texture(texture);
        }
    }
}

impl OwnedBuffer {
    /// Takes sole ownership of `buffer`.
    #[inline]
    pub fn new(buffer: wgpu::Buffer) -> Self {
        Self(Some(buffer))
    }

    /// Consumes this wrapper and returns the inner [`wgpu::Buffer`] without destroying it.
    #[inline]
    pub fn into_inner(mut self) -> wgpu::Buffer {
        self.0.take().expect("OwnedBuffer inner handle missing")
    }

    /// Clones a non-owning [`wgpu::Buffer`] handle for secondary bindings or staging copies.
    #[inline]
    pub fn clone_handle(&self) -> wgpu::Buffer {
        self.as_ref().clone()
    }
}

impl From<wgpu::Buffer> for OwnedBuffer {
    #[inline]
    fn from(buffer: wgpu::Buffer) -> Self {
        Self::new(buffer)
    }
}

impl Deref for OwnedBuffer {
    type Target = wgpu::Buffer;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.0.as_ref().expect("OwnedBuffer inner handle missing")
    }
}

impl AsRef<wgpu::Buffer> for OwnedBuffer {
    #[inline]
    fn as_ref(&self) -> &wgpu::Buffer {
        self
    }
}

impl PartialEq for OwnedBuffer {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_ref() == other.as_ref()
    }
}

impl PartialEq<wgpu::Buffer> for OwnedBuffer {
    #[inline]
    fn eq(&self, other: &wgpu::Buffer) -> bool {
        self.as_ref() == other
    }
}

impl Drop for OwnedBuffer {
    #[inline]
    fn drop(&mut self) {
        #[cfg(target_arch = "wasm32")]
        if let Some(buffer) = self.0.take() {
            retire_buffer(buffer);
        }
    }
}

/// Explicit callback-attachment state for an open tracked `CommandEncoder`.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
enum EncoderCallback {
    /// RAII-guarded encoder (such as `OwnedEncoder` or `Renderer::submit`): settles synchronously
    /// on submit or drop without ever attaching `on_submitted_work_done`.
    Guarded,
    /// External encoder tracked with zero parked resources so far (zero WebGPU callback IPC).
    LazyUnarmed,
    /// At least one resource parked while this external encoder was open; the next
    /// `track_encoder` call lazily attaches `on_submitted_work_done` once.
    LazyPendingArm,
    /// `on_submitted_work_done` callback attached with an idempotent settlement token.
    Armed(Arc<AtomicBool>),
}

#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
struct ActiveEncoder {
    key: u64,
    callback: EncoderCallback,
}

#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
struct ParkedResource<R> {
    resource: R,
    waiting_on: Vec<u64>,
}

/// Per-encoder deferral registry: retires immediately when no encoder is active, or snapshots the
/// keys of every currently open encoder and destroys a parked resource only once every encoder
/// that was active when it was dropped has either submitted or been dropped unsubmitted.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) struct DeferRegistry<R> {
    active_encoders: Vec<ActiveEncoder>,
    parked: Vec<ParkedResource<R>>,
}

#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
impl<R> Default for DeferRegistry<R> {
    fn default() -> Self {
        Self {
            active_encoders: Vec::new(),
            parked: Vec::new(),
        }
    }
}

#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
impl<R> DeferRegistry<R> {
    /// Returns `Some(resource)` to destroy immediately when no encoder is open, or parks it
    /// waiting on all currently open encoders and returns `None`. Any open `LazyUnarmed` external
    /// encoder transitions to `LazyPendingArm` so its next `track_encoder` attaches a fallback
    /// `on_submitted_work_done` guard lazily.
    #[inline]
    pub(crate) fn retire(&mut self, resource: R) -> Option<R> {
        if self.active_encoders.is_empty() {
            Some(resource)
        } else {
            let mut waiting_on = Vec::with_capacity(self.active_encoders.len());
            for enc in &mut self.active_encoders {
                if matches!(enc.callback, EncoderCallback::LazyUnarmed) {
                    enc.callback = EncoderCallback::LazyPendingArm;
                }
                waiting_on.push(enc.key);
            }
            self.parked.push(ParkedResource { resource, waiting_on });
            None
        }
    }

    /// Registers an RAII-guarded encoder whose submit/drop path settles `key` synchronously via
    /// `finish_encoder(key)` without attaching `on_submitted_work_done`. Returns `true` if newly
    /// inserted.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn begin_guarded_encoder(&mut self, key: u64) -> bool {
        if let Some(enc) = self.active_encoders.iter_mut().find(|e| e.key == key) {
            if matches!(enc.callback, EncoderCallback::LazyUnarmed | EncoderCallback::LazyPendingArm) {
                enc.callback = EncoderCallback::Guarded;
            }
            return false;
        }
        self.active_encoders.push(ActiveEncoder { key, callback: EncoderCallback::Guarded });
        true
    }

    /// Tracks an external `CommandEncoder` lazily without attaching `on_submitted_work_done` while
    /// no resources have parked against it. Returns `Some(token)` once when at least one resource
    /// has parked on `key` (`LazyPendingArm` -> `Armed`), telling the caller to attach a single
    /// `on_submitted_work_done` fallback guard.
    pub(crate) fn track_external_encoder(&mut self, key: u64) -> Option<Arc<AtomicBool>> {
        if let Some(enc) = self.active_encoders.iter_mut().find(|e| e.key == key) {
            if matches!(enc.callback, EncoderCallback::LazyPendingArm) {
                let token = Arc::new(AtomicBool::new(false));
                enc.callback = EncoderCallback::Armed(Arc::clone(&token));
                return Some(token);
            }
            return None;
        }
        self.active_encoders.push(ActiveEncoder { key, callback: EncoderCallback::LazyUnarmed });
        None
    }

    /// Settles `key` when that specific encoder submits (via `flush_retired_for_encoder`) or
    /// completes / drops unsubmitted (via an RAII guard or lazy `on_submitted_work_done` guard).
    /// Returns only parked resources whose every open-at-drop encoder has now closed, keeping
    /// resources still referenced by other unsubmitted encoders safely parked.
    pub(crate) fn finish_encoder(&mut self, key: u64) -> Vec<R> {
        let Some(pos) = self.active_encoders.iter().position(|e| e.key == key) else {
            return Vec::new();
        };
        let entry = self.active_encoders.swap_remove(pos);
        if let EncoderCallback::Armed(token) = entry.callback {
            token.store(true, Ordering::Release);
        }
        let mut ready = Vec::new();
        let mut i = 0;
        while i < self.parked.len() {
            self.parked[i].waiting_on.retain(|&k| k != key);
            if self.parked[i].waiting_on.is_empty() {
                ready.push(self.parked.swap_remove(i).resource);
            } else {
                i += 1;
            }
        }
        ready
    }

    /// Settles a lazy `on_submitted_work_done` guard only if its token has not already settled.
    pub(crate) fn end_encoder_token(&mut self, key: u64, token: &Arc<AtomicBool>) -> Vec<R> {
        if token.swap(true, Ordering::AcqRel) {
            return Vec::new();
        }
        self.finish_encoder(key)
    }

    #[cfg(test)]
    pub(crate) fn active_encoders(&self) -> usize {
        self.active_encoders.len()
    }

    #[cfg(test)]
    pub(crate) fn retired_len(&self) -> usize {
        self.parked.len()
    }

    #[cfg(test)]
    pub(crate) fn armed_callbacks(&self) -> usize {
        self.active_encoders
            .iter()
            .filter(|e| matches!(e.callback, EncoderCallback::Armed(_)))
            .count()
    }

    #[cfg(test)]
    pub(crate) fn pending_callbacks(&self) -> usize {
        self.active_encoders
            .iter()
            .filter(|e| matches!(e.callback, EncoderCallback::LazyPendingArm))
            .count()
    }
}

/// Returns a move-invariant key identifying `encoder` (derived from `wgpu::CommandEncoder`'s
/// backend identity `Hash`) for pairing [`track_encoder`] with [`flush_retired_for_encoder`].
#[inline]
pub fn encoder_key(encoder: &wgpu::CommandEncoder) -> u64 {
    #[cfg(any(target_arch = "wasm32", test))]
    {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        encoder.hash(&mut hasher);
        hasher.finish()
    }
    #[cfg(not(any(target_arch = "wasm32", test)))]
    {
        let _ = encoder;
        0
    }
}

#[cfg(target_arch = "wasm32")]
mod wasm_defer {
    use std::cell::RefCell;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use super::{DeferRegistry, encoder_key};

    pub(super) enum RetiredResource {
        Texture(wgpu::Texture),
        Buffer(wgpu::Buffer),
    }

    impl RetiredResource {
        fn destroy(self) {
            match self {
                Self::Texture(tex) => tex.destroy(),
                Self::Buffer(buf) => buf.destroy(),
            }
        }
    }

    thread_local! {
        static DEFER: RefCell<DeferRegistry<RetiredResource>> = RefCell::new(DeferRegistry::default());
    }

    struct EncoderGuard {
        key: u64,
        token: Arc<AtomicBool>,
    }

    impl EncoderGuard {
        fn settle(&self) {
            let batch = DEFER
                .try_with(|cell| cell.borrow_mut().end_encoder_token(self.key, &self.token))
                .unwrap_or_default();
            for res in batch {
                res.destroy();
            }
        }
    }

    impl Drop for EncoderGuard {
        fn drop(&mut self) {
            self.settle();
        }
    }

    pub(super) fn retire(resource: RetiredResource) {
        let immediate = DEFER
            .try_with(|cell| cell.borrow_mut().retire(resource))
            .unwrap_or(None);
        if let Some(res) = immediate {
            res.destroy();
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn begin_guarded_encoder(key: u64) {
        let _ = DEFER.try_with(|cell| cell.borrow_mut().begin_guarded_encoder(key));
    }

    pub(super) fn track_encoder(encoder: &mut wgpu::CommandEncoder) {
        let key = encoder_key(encoder);
        let Ok(Some(token)) =
            DEFER.try_with(|cell| cell.borrow_mut().track_external_encoder(key))
        else {
            return;
        };
        let guard = EncoderGuard { key, token };
        encoder.on_submitted_work_done(move || {
            guard.settle();
        });
    }

    pub(super) fn flush_retired_for_encoder(key: u64) {
        let batch = DEFER
            .try_with(|cell| cell.borrow_mut().finish_encoder(key))
            .unwrap_or_default();
        for res in batch {
            res.destroy();
        }
    }
}

/// RAII drop/submit guard around a `wgpu::CommandEncoder` that registers it in the `wasm32`
/// deferral registry without attaching `on_submitted_work_done` and settles retired resources
/// synchronously after `Queue::submit` or deterministically in `Drop` if dropped unsubmitted.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct OwnedEncoder {
    key: u64,
    encoder: Option<wgpu::CommandEncoder>,
}

#[cfg_attr(not(test), allow(dead_code))]
impl OwnedEncoder {
    #[inline]
    pub(crate) fn new(encoder: wgpu::CommandEncoder) -> Self {
        let key = encoder_key(&encoder);
        #[cfg(target_arch = "wasm32")]
        wasm_defer::begin_guarded_encoder(key);
        Self { key, encoder: Some(encoder) }
    }

    #[inline]
    pub(crate) fn encoder_mut(&mut self) -> &mut wgpu::CommandEncoder {
        self.encoder.as_mut().expect("OwnedEncoder inner encoder already taken")
    }

    #[inline]
    pub(crate) fn submit(mut self, queue: &wgpu::Queue) -> wgpu::SubmissionIndex {
        let encoder = self.encoder.take().expect("OwnedEncoder inner encoder already taken");
        let index = queue.submit([encoder.finish()]);
        drop(self);
        index
    }
}

impl Drop for OwnedEncoder {
    #[inline]
    fn drop(&mut self) {
        // Drop any unsubmitted encoder before settling its retired handles.
        drop(self.encoder.take());
        flush_retired_for_encoder(self.key);
    }
}

/// Registers an open [`wgpu::CommandEncoder`] so any [`OwnedTexture`] or [`OwnedBuffer`] dropped
/// before submission defers `.destroy()` until every encoder open at drop time has submitted
/// ([`flush_retired_for_encoder`]) or dropped unsubmitted. Attaches `on_submitted_work_done`
/// lazily only once a resource has actually parked on this encoder (zero per-frame WebGPU
/// callback IPC on steady frames). No-op off `wasm32`.
#[inline]
pub fn track_encoder(encoder: &mut wgpu::CommandEncoder) {
    #[cfg(target_arch = "wasm32")]
    wasm_defer::track_encoder(encoder);
    #[cfg(not(target_arch = "wasm32"))]
    let _ = encoder;
}

/// Destroys any deferred `wasm32` GPU textures and buffers that were only waiting on the encoder
/// identified by `key` (obtained from [`encoder_key`] before `encoder.finish()`). Resources still
/// referenced by another open unsubmitted encoder remain parked until that encoder also closes.
/// Call strictly after `Queue::submit([encoder.finish()])`. No-op off `wasm32`.
#[inline]
pub fn flush_retired_for_encoder(key: u64) {
    #[cfg(target_arch = "wasm32")]
    wasm_defer::flush_retired_for_encoder(key);
    #[cfg(not(target_arch = "wasm32"))]
    let _ = key;
}

/// Explicitly retires a standalone [`wgpu::Texture`] through the `wasm32` active-encoder deferral
/// registry (destroying immediately when no encoder is open). Drops normally off `wasm32`.
#[inline]
pub fn retire_texture(texture: wgpu::Texture) {
    #[cfg(target_arch = "wasm32")]
    wasm_defer::retire(wasm_defer::RetiredResource::Texture(texture));
    #[cfg(not(target_arch = "wasm32"))]
    drop(texture);
}

/// Explicitly retires a standalone [`wgpu::Buffer`] through the `wasm32` active-encoder deferral
/// registry (destroying immediately when no encoder is open). Drops normally off `wasm32`.
#[inline]
pub fn retire_buffer(buffer: wgpu::Buffer) {
    #[cfg(target_arch = "wasm32")]
    wasm_defer::retire(wasm_defer::RetiredResource::Buffer(buffer));
    #[cfg(not(target_arch = "wasm32"))]
    drop(buffer);
}

#[cfg(test)]
#[path = "owned_tests.rs"]
mod owned_tests;