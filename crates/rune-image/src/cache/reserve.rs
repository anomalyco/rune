//! Caller-driven keyed image reservations (`ImageCache::reserve_keyed*` and `ImageSlot`).
//!
//! Apps that run their own fetcher or priority queue reserve a pending [`Image`] up front, mount
//! [`Image::pixels`] immediately so arriving bytes never require a view rebuild, and fulfill the
//! returned [`ImageSlot`] from any thread once encoded bytes arrive.

use std::fmt;
use std::sync::{Arc, Mutex, Weak};

use super::fetch::keyed_id;
use super::load::{fit_tag, resized_pixels};
use super::{CacheEntries, Image, ImageCache, ImageId, ImageLimits, Input, Pixels, ReloadSpec, SvgFontSnapshot};
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
use super::fetch::decode_input_web;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::decode::{Job, JobTarget, decode_later};
use crate::decode::{hash_limits, wanted};
use crate::mips::ResizeTarget;
use crate::place::SurfaceFit;
use crate::{ImageError, State};

/// One-shot handle that fulfills or fails a pending [`Image`] returned by
/// [`ImageCache::reserve_keyed`] (and its `_with_limits` / `_resized` variants).
///
/// `ImageSlot` is `Send + Sync + 'static`, so a caller-owned fetcher can move it onto its own
/// worker pool or async task and fulfill it when encoded bytes arrive. Dropping an unfulfilled
/// `ImageSlot` fails the pending [`Image`], wakes the cache's waker, and removes the entry from
/// the cache so a later reservation for the same key starts a fresh attempt.
#[must_use = "dropping an unfulfilled ImageSlot immediately fails the reserved Image"]
pub struct ImageSlot {
    inner: Option<SlotInner>,
}

struct SlotInner {
    id: ImageId,
    entries: Weak<Mutex<CacheEntries>>,
    state: Weak<State>,
    resize: Option<ResizeTarget>,
    limits: ImageLimits,
    svg_fonts: SvgFontSnapshot,
    waker: rune_core::Waker,
}

impl fmt::Debug for ImageSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.inner {
            Some(inner) => f
                .debug_struct("ImageSlot")
                .field("id", &inner.id)
                .field("wanted", &wanted(&inner.state))
                .finish(),
            None => f.debug_struct("ImageSlot").field("fulfilled", &true).finish(),
        }
    }
}

impl ImageSlot {
    /// Returns `true` while at least one [`Image`] handle or cloned [`Pixels`] from the
    /// reservation is still alive.
    ///
    /// Fetchers can check this before starting or continuing a download to skip cancelled items.
    #[inline]
    pub fn is_wanted(&self) -> bool {
        self.inner.as_ref().is_some_and(|inner| wanted(&inner.state))
    }

    /// Supplies encoded image `bytes` for the reserved [`Image`] and queues decoding off the UI
    /// thread (or in the browser / synchronously on `wasm32`).
    ///
    /// If no [`Image`] or [`Pixels`] handle remains alive, this returns immediately without
    /// converting `bytes`. If `bytes.len()` exceeds the reservation's
    /// [`ImageLimits::max_encoded_bytes`], the image fails and is evicted from the cache just like
    /// [`ImageSlot::fail`].
    #[inline]
    pub fn load(mut self, bytes: impl Into<Arc<[u8]>>) {
        if !self.is_wanted() {
            self.inner.take();
            return;
        }
        // Convert before taking `inner` so a panicking `Into` still fail-closes in `Drop`.
        let bytes = bytes.into();
        if let Some(inner) = self.inner.take() {
            inner.load_arc(bytes);
        }
    }

    /// Fails the reserved [`Image`] with `err`, removes it from the cache if it is still the
    /// current entry for its key, and wakes the cache's waker.
    ///
    /// A subsequent reservation for the same key starts a fresh attempt.
    pub fn fail(mut self, err: ImageError) {
        if let Some(inner) = self.inner.take() {
            fail_slot(&inner.entries, &inner.id, &inner.state, &inner.waker, err);
        }
    }
}

impl Drop for ImageSlot {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            fail_slot(
                &inner.entries,
                &inner.id,
                &inner.state,
                &inner.waker,
                ImageError("image reservation dropped without loading".into()),
            );
        }
    }
}

impl SlotInner {
    #[inline(never)]
    fn load_arc(self, bytes: Arc<[u8]>) {
        let Self { id, entries, state, resize, limits, svg_fonts, waker } = self;
        let Some(strong) = state.upgrade() else {
            return;
        };
        let max_bytes = usize::try_from(limits.max_encoded_bytes()).unwrap_or(usize::MAX);
        if bytes.len() > max_bytes {
            let err = ImageError(format!(
                "fetched image payload ({} bytes) exceeds max_encoded_bytes limit ({max_bytes} bytes)",
                bytes.len(),
            ));
            drop(strong);
            fail_slot(&entries, &id, &state, &waker, err);
            return;
        }
        let input = match (resize, limits.is_default()) {
            (None, true) => Input::Encoded(bytes),
            (None, false) => Input::EncodedLimited(bytes, Box::new(limits)),
            (Some(target), _) => Input::EncodedResized(Box::new((bytes, target, limits))),
        };
        if limits.gpu_only()
            && let Some(reload_input) = crate::gpu_only::ReloadInput::from_input(&input)
        {
            *strong.reload.lock().unwrap_or_else(|e| e.into_inner()) = Some(ReloadSpec {
                input: reload_input,
                svg_fonts: svg_fonts.clone(),
                waker: waker.clone(),
            });
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            drop(strong);
            if !decode_later(Job {
                target: JobTarget::Image(state.clone()),
                input,
                svg_fonts,
                waker: waker.clone(),
                ktx2_register: None,
            }) {
                fail_slot(&entries, &id, &state, &waker, ImageError("image worker stopped".into()));
            }
        }
        #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
        {
            drop(strong);
            rune_core::web_promise::spawn_local(async move {
                let alive = || wanted(&state);
                if !alive() {
                    return;
                }
                let Some(decoded) = decode_input_web(input, svg_fonts, &state, &alive).await else {
                    return;
                };
                if decoded.is_err() {
                    evict_if_same(&entries, &id, &state);
                }
                let Some(strong) = state.upgrade() else {
                    return;
                };
                Image::new(strong).finish(decoded);
                waker();
            });
        }
        #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), not(feature = "web-browser")))]
        {
            if let Some(decoded) = input.decode(&svg_fonts, &|| true) {
                if decoded.is_err() {
                    evict_if_same(&entries, &id, &state);
                }
                Image::new(strong).finish(decoded);
                waker();
            }
        }
    }
}

fn evict_if_same(entries: &Weak<Mutex<CacheEntries>>, id: &ImageId, state: &Weak<State>) {
    if let Some(entries) = entries.upgrade() {
        entries.lock().unwrap_or_else(|e| e.into_inner()).remove_if_same(id, state);
    }
}

fn fail_slot(
    entries: &Weak<Mutex<CacheEntries>>,
    id: &ImageId,
    state: &Weak<State>,
    waker: &rune_core::Waker,
    err: ImageError,
) {
    // Evict before finishing and waking so a retry triggered from the waker or an unblocked
    // waiter immediately misses instead of seeing the failed entry.
    evict_if_same(entries, id, state);
    let Some(strong) = state.upgrade() else {
        return;
    };
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    Image::new(strong).finish_from_worker(Err(err), waker);
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        Image::new(strong).finish(Err(err));
        waker();
    }
}

fn keyed_resized_id(
    key: ImageId,
    target_w: u32,
    target_h: u32,
    fit: SurfaceFit,
    limits: ImageLimits,
    svg_fonts: &SvgFontSnapshot,
) -> ImageId {
    let mut hash = rune_core::blake3::Hasher::new();
    if limits.is_default() {
        hash.update(b"rune-keyed-resized\0");
    } else {
        hash.update(b"rune-keyed-resized-limited\0");
        hash_limits(&mut hash, limits);
    }
    hash.update(&target_w.to_le_bytes());
    hash.update(&target_h.to_le_bytes());
    hash.update(&[fit_tag(fit)]);
    hash.update(&key);
    svg_fonts.mix_hash(&mut hash);
    *hash.finalize().as_bytes()
}

impl ImageCache {
    /// Returns a cached [`Image`] for `key` in O(1), or reserves a pending [`Image`] and returns a
    /// one-shot [`ImageSlot`] for a caller-owned fetcher to fulfill later.
    ///
    /// Mount [`Image::pixels`] immediately when building a view: once [`ImageSlot::load`] supplies
    /// encoded bytes, the image decodes into that same handle in place without a view rebuild.
    ///
    /// Returns `(image, None)` when `key` is already reserved, decoding, or ready (so callers do
    /// not fetch it twice), and `(image, Some(slot))` on a miss or when the prior live entry
    /// resolved to an error. Shares the same cache namespace as [`ImageCache::load_keyed`] and
    /// [`ImageCache::fetch_keyed`], and applies [`ImageCache::default_limits`].
    pub fn reserve_keyed(&self, key: ImageId) -> (Image, Option<ImageSlot>) {
        self.reserve_keyed_with_limits(key, self.default_limits)
    }

    /// Like [`ImageCache::reserve_keyed`], enforcing explicit per-load [`ImageLimits`] (including
    /// [`ImageLimits::with_max_encoded_bytes`] and [`ImageLimits::with_gpu_only`]).
    ///
    /// Shares the same cache namespace as [`ImageCache::load_keyed_with_limits`] and
    /// [`ImageCache::fetch_keyed_with_limits`].
    pub fn reserve_keyed_with_limits(
        &self,
        key: ImageId,
        limits: ImageLimits,
    ) -> (Image, Option<ImageSlot>) {
        let svg_fonts = SvgFontSnapshot::capture();
        let id = keyed_id(key, limits, &svg_fonts);
        self.reserve_request(id, None, limits, svg_fonts)
    }

    /// Like [`ImageCache::reserve_keyed`], decoding the supplied bytes directly to the rectangular
    /// logical box `size_pt` (`[width_pt, height_pt]`) at `scale` device pixels per point using
    /// `fit`, matching [`ImageCache::load_resized`].
    ///
    /// Domain-separated from unscaled [`ImageCache::reserve_keyed`] entries and applies
    /// [`ImageCache::default_limits`].
    pub fn reserve_keyed_resized(
        &self,
        key: ImageId,
        size_pt: [f32; 2],
        scale: f32,
        fit: SurfaceFit,
    ) -> (Image, Option<ImageSlot>) {
        self.reserve_keyed_resized_with_limits(key, size_pt, scale, fit, self.default_limits)
    }

    /// Like [`ImageCache::reserve_keyed_resized`], enforcing explicit per-load [`ImageLimits`]
    /// (including [`ImageLimits::with_max_encoded_bytes`] and [`ImageLimits::with_gpu_only`]).
    pub fn reserve_keyed_resized_with_limits(
        &self,
        key: ImageId,
        size_pt: [f32; 2],
        scale: f32,
        fit: SurfaceFit,
        limits: ImageLimits,
    ) -> (Image, Option<ImageSlot>) {
        let target_w = resized_pixels(size_pt[0], scale);
        let target_h = resized_pixels(size_pt[1], scale);
        let target = ResizeTarget::exact(target_w, target_h, fit);
        let svg_fonts = SvgFontSnapshot::capture();
        let id = keyed_resized_id(key, target_w, target_h, fit, limits, &svg_fonts);
        self.reserve_request(id, Some(target), limits, svg_fonts)
    }

    #[inline(never)]
    fn reserve_request(
        &self,
        id: ImageId,
        resize: Option<ResizeTarget>,
        limits: ImageLimits,
        svg_fonts: SvgFontSnapshot,
    ) -> (Image, Option<ImageSlot>) {
        let mut replaced = None;
        let (image, weak) = {
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(state) = entries.get(&id).and_then(Weak::upgrade) {
                if !state.decoded.get().is_some_and(Result::is_err) {
                    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                    state.touch_request_seq();
                    return (Image::new(state), None);
                }
                // Drop the replaced failed `State` outside the cache lock.
                replaced = Some(state);
            }
            let image = Image::new(self.new_state(id, Pixels::from_url(None, None), None));
            let weak = Arc::downgrade(image.state());
            entries.insert(id, weak.clone());
            (image, weak)
        };
        drop(replaced);
        let slot = ImageSlot {
            inner: Some(SlotInner {
                id,
                entries: Arc::downgrade(&self.entries),
                state: weak,
                resize,
                limits,
                svg_fonts,
                waker: self.waker.clone(),
            }),
        };
        (image, Some(slot))
    }
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync + 'static>() {}
    assert_send_sync::<ImageSlot>();
};

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
#[path = "reserve_tests.rs"]
mod tests;
