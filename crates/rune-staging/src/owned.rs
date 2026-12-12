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
/// destruction until the active encoder is submitted or dropped unsubmitted.
#[derive(Debug)]
pub struct OwnedTexture(Option<wgpu::Texture>);

/// Sole-ownership wrapper around [`wgpu::Buffer`] (`!Clone`, zero size overhead).
///
/// On native targets, dropping simply drops the underlying handle. On `wasm32`, dropping calls
/// [`wgpu::Buffer::destroy`] immediately when no tracked `CommandEncoder` is open, or defers
/// destruction until the active encoder is submitted or dropped unsubmitted.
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

/// Pure deferral registry: retires immediately when `active_encoders == 0`, or parks handles
/// until all tracked encoders close (submitted via `flush_after_submit`, completed via
/// `on_submitted_work_done`, or dropped unsubmitted).
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) struct DeferRegistry<R> {
    active_encoders: usize,
    active_tokens: Vec<Arc<AtomicBool>>,
    retired: Vec<R>,
}

#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
impl<R> Default for DeferRegistry<R> {
    fn default() -> Self {
        Self {
            active_encoders: 0,
            active_tokens: Vec::new(),
            retired: Vec::new(),
        }
    }
}

#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
impl<R> DeferRegistry<R> {
    /// Returns `Some(resource)` to destroy immediately when no encoder is open, or parks it and
    /// returns `None`.
    #[inline]
    pub(crate) fn retire(&mut self, resource: R) -> Option<R> {
        if self.active_encoders == 0 {
            Some(resource)
        } else {
            self.retired.push(resource);
            None
        }
    }

    /// Registers an open `CommandEncoder`, returning a completion token paired with its
    /// `on_submitted_work_done` guard.
    pub(crate) fn begin_encoder(&mut self) -> Arc<AtomicBool> {
        self.active_encoders = self.active_encoders.saturating_add(1);
        let token = Arc::new(AtomicBool::new(false));
        self.active_tokens.push(Arc::clone(&token));
        token
    }

    /// Marks `token` finished (from `on_submitted_work_done` or an unsubmitted encoder drop).
    /// Returns all parked resources once the last active encoder closes.
    pub(crate) fn end_encoder(&mut self, token: &Arc<AtomicBool>) -> Vec<R> {
        if token.swap(true, Ordering::AcqRel) {
            return Vec::new();
        }
        self.active_encoders = self.active_encoders.saturating_sub(1);
        self.active_tokens.retain(|t| !t.load(Ordering::Acquire));
        if self.active_encoders == 0 {
            std::mem::take(&mut self.retired)
        } else {
            Vec::new()
        }
    }

    /// Settles all currently open encoder tokens immediately after `Queue::submit` and returns
    /// every parked resource for synchronous destruction. Any later `on_submitted_work_done`
    /// callback for those tokens becomes a clean no-op.
    pub(crate) fn flush_after_submit(&mut self) -> Vec<R> {
        for token in self.active_tokens.drain(..) {
            token.store(true, Ordering::Release);
        }
        self.active_encoders = 0;
        std::mem::take(&mut self.retired)
    }

    #[cfg(test)]
    pub(crate) fn active_encoders(&self) -> usize {
        self.active_encoders
    }

    #[cfg(test)]
    pub(crate) fn retired_len(&self) -> usize {
        self.retired.len()
    }
}

#[cfg(target_arch = "wasm32")]
mod wasm_defer {
    use std::cell::RefCell;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use super::DeferRegistry;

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
        token: Arc<AtomicBool>,
    }

    impl EncoderGuard {
        fn settle(&self) {
            let batch = DEFER
                .try_with(|cell| cell.borrow_mut().end_encoder(&self.token))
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

    pub(super) fn track_encoder(encoder: &mut wgpu::CommandEncoder) {
        let Ok(token) = DEFER.try_with(|cell| cell.borrow_mut().begin_encoder()) else {
            return;
        };
        let guard = EncoderGuard { token };
        encoder.on_submitted_work_done(move || {
            guard.settle();
        });
    }

    pub(super) fn flush_retired_after_submit() {
        let batch = DEFER
            .try_with(|cell| cell.borrow_mut().flush_after_submit())
            .unwrap_or_default();
        for res in batch {
            res.destroy();
        }
    }
}

/// Registers an open [`wgpu::CommandEncoder`] so any [`OwnedTexture`] or [`OwnedBuffer`] dropped
/// before submission defers `.destroy()` until [`flush_retired_after_submit`] runs (or until the
/// encoder completes / drops unsubmitted). No-op off `wasm32`.
#[inline]
pub fn track_encoder(encoder: &mut wgpu::CommandEncoder) {
    #[cfg(target_arch = "wasm32")]
    wasm_defer::track_encoder(encoder);
    #[cfg(not(target_arch = "wasm32"))]
    let _ = encoder;
}

/// Immediately destroys any deferred `wasm32` GPU textures and buffers parked while encoders were
/// open. Call strictly after `Queue::submit([encoder.finish()])`. No-op off `wasm32`.
#[inline]
pub fn flush_retired_after_submit() {
    #[cfg(target_arch = "wasm32")]
    wasm_defer::flush_retired_after_submit();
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