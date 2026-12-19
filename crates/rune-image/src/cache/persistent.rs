//! `ImageCache::fetch_persistent*`: off-UI-thread persistent cache lookup, conditional
//! revalidation (`ETag` / `Last-Modified` / `Cache-Control`), and stale-while-revalidate in-place
//! pixel swap.

#![forbid(unsafe_code)]

use std::sync::{Arc, Weak};

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use super::ReloadSpec;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
use super::fetch::decode_input_web;
use super::fetch::{build_fetched_input, keyed_id, keyed_scaled_id};
use super::{Image, ImageCache, ImageError, ImageId, ImageLimits, Pixels, State, SvgFontSnapshot};
use crate::decode::scaled_pixels;
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-browser"))]
use crate::decode::wanted;
use crate::persistent::{
    CachedMeta, ConditionalRequest, FetchResponse, PersistentCache, now_unix_secs,
};

fn call_cond_fetcher<F>(fetcher: F, req: ConditionalRequest) -> Result<FetchResponse, ImageError>
where
    F: FnOnce(ConditionalRequest) -> Result<FetchResponse, ImageError>,
{
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fetcher(req))).unwrap_or_else(
        |panic| {
            let why = panic
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic.downcast_ref::<String>().map(String::as_str));
            Err(ImageError(format!(
                "image fetcher panicked: {}",
                why.unwrap_or("no message")
            )))
        },
    )
}

fn validate_bytes(bytes: &Arc<[u8]>, max_bytes: usize) -> Result<(), ImageError> {
    if bytes.len() > max_bytes {
        return Err(ImageError(format!(
            "fetched image payload ({} bytes) exceeds max_encoded_bytes limit ({max_bytes} bytes)",
            bytes.len(),
        )));
    }
    Ok(())
}

impl ImageCache {
    /// Returns a cached [`Image`] for `key`, or resolves it off the UI thread against the attached
    /// [`PersistentCache`] (if any) and caller-supplied conditional `fetcher`.
    ///
    /// Fresh persistent hits decode without calling `fetcher`. Expired entries without
    /// `must-revalidate` render immediately on frame 1 and invoke `fetcher` with cached `ETag` /
    /// `Last-Modified` validators, hot-swapping decoded pixels in place when `fetcher` returns
    /// [`FetchResponse::Fresh`] with new bytes. Expired entries marked `must-revalidate` (or
    /// `no-cache`) hold back stale pixels until revalidation completes.
    pub fn fetch_persistent<F>(&self, key: ImageId, fetcher: F) -> Image
    where
        F: FnOnce(ConditionalRequest) -> Result<FetchResponse, ImageError> + Send + 'static,
    {
        self.fetch_persistent_with_limits(key, self.default_limits, fetcher)
    }

    /// Like [`Self::fetch_persistent`], enforcing explicit per-load [`ImageLimits`].
    pub fn fetch_persistent_with_limits<F>(
        &self,
        key: ImageId,
        limits: ImageLimits,
        fetcher: F,
    ) -> Image
    where
        F: FnOnce(ConditionalRequest) -> Result<FetchResponse, ImageError> + Send + 'static,
    {
        let svg_fonts = SvgFontSnapshot::capture();
        let id = keyed_id(key, limits, &svg_fonts);
        self.fetch_persistent_inner(id, key, None, limits, svg_fonts, fetcher)
    }

    /// Like [`Self::fetch_persistent`], downsampling to fit `size_pt` points square at `scale`.
    pub fn fetch_persistent_scaled<F>(
        &self,
        key: ImageId,
        size_pt: f32,
        scale: f32,
        fetcher: F,
    ) -> Image
    where
        F: FnOnce(ConditionalRequest) -> Result<FetchResponse, ImageError> + Send + 'static,
    {
        self.fetch_persistent_scaled_with_limits(key, size_pt, scale, self.default_limits, fetcher)
    }

    /// Like [`Self::fetch_persistent_scaled`], enforcing explicit per-load [`ImageLimits`].
    pub fn fetch_persistent_scaled_with_limits<F>(
        &self,
        key: ImageId,
        size_pt: f32,
        scale: f32,
        limits: ImageLimits,
        fetcher: F,
    ) -> Image
    where
        F: FnOnce(ConditionalRequest) -> Result<FetchResponse, ImageError> + Send + 'static,
    {
        let max_px = scaled_pixels(size_pt, scale);
        let svg_fonts = SvgFontSnapshot::capture();
        let id = keyed_scaled_id(key, max_px, limits, &svg_fonts);
        self.fetch_persistent_inner(id, key, Some(max_px), limits, svg_fonts, fetcher)
    }

    fn fetch_persistent_inner<F>(
        &self,
        id: ImageId,
        key: ImageId,
        max_px: Option<u32>,
        limits: ImageLimits,
        svg_fonts: SvgFontSnapshot,
        fetcher: F,
    ) -> Image
    where
        F: FnOnce(ConditionalRequest) -> Result<FetchResponse, ImageError> + Send + 'static,
    {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = entries.get(&id).and_then(Weak::upgrade) {
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            state.touch_request_seq();
            return Image::new(state);
        }
        let image = Image::new(self.new_state(id, Pixels::from_url(None, None), None));
        entries.insert(id, Arc::downgrade(image.state()));
        drop(entries);

        let persistent = self.persistent.clone();
        let waker = self.waker.clone();
        let weak = Arc::downgrade(image.state());

        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            if !super::fetch::fetch_custom_later(weak.clone(), waker.clone(), move || {
                run_native(weak, key, max_px, limits, svg_fonts, persistent, waker, fetcher);
            }) {
                image.finish(Err(ImageError("image fetch worker stopped".into())));
            }
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
        {
            rune_core::web_promise::spawn_local(async move {
                run_web(weak, key, max_px, limits, svg_fonts, persistent, waker, fetcher).await;
            });
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-browser")))]
        {
            run_sync_no_browser(weak, key, max_px, limits, svg_fonts, persistent, waker, fetcher);
        }
        image
    }
}

fn store_meta(
    persistent: &PersistentCache,
    etag: Option<&str>,
    last_modified: Option<&str>,
    cache_control: Option<&str>,
    content_type: Option<&str>,
) -> Option<CachedMeta> {
    CachedMeta::from_headers(
        etag,
        last_modified,
        cache_control,
        content_type,
        persistent.config().default_ttl,
    )
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn prepare_reload(
    input: &crate::Input,
    limits: ImageLimits,
) -> Option<crate::gpu_only::ReloadInput> {
    limits
        .gpu_only()
        .then(|| crate::gpu_only::ReloadInput::from_input(input))
        .flatten()
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn store_reload(
    state: &State,
    reload_input: Option<crate::gpu_only::ReloadInput>,
    svg_fonts: &SvgFontSnapshot,
    waker: &rune_core::Waker,
) {
    if let Some(input) = reload_input {
        *state.reload.lock().unwrap_or_else(|e| e.into_inner()) = Some(ReloadSpec {
            input,
            svg_fonts: svg_fonts.clone(),
            waker: waker.clone(),
        });
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[allow(clippy::too_many_arguments)]
fn decode_and_finish_native(
    weak: &Weak<State>,
    key: ImageId,
    bytes: Arc<[u8]>,
    max_px: Option<u32>,
    limits: ImageLimits,
    svg_fonts: &SvgFontSnapshot,
    persistent: Option<&PersistentCache>,
    waker: &rune_core::Waker,
    alive: &impl Fn() -> bool,
) {
    let input = build_fetched_input(bytes, max_px, limits);
    let reload_input = prepare_reload(&input, limits);
    if let Some(decoded) = input.decode(svg_fonts, alive) {
        if decoded.is_err()
            && let Some(p) = persistent
        {
            p.remove(key);
        }
        if let Some(strong) = weak.upgrade() {
            store_reload(&strong, reload_input, svg_fonts, waker);
            Image::new(strong).finish_from_worker(decoded, waker);
        }
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn run_native<F>(
    weak: Weak<State>,
    key: ImageId,
    max_px: Option<u32>,
    limits: ImageLimits,
    svg_fonts: SvgFontSnapshot,
    persistent: Option<PersistentCache>,
    waker: rune_core::Waker,
    fetcher: F,
) where
    F: FnOnce(ConditionalRequest) -> Result<FetchResponse, ImageError> + Send + 'static,
{
    let alive = || wanted(&weak);
    if !alive() {
        super::fetch::drop_caught(fetcher);
        return;
    }
    let max_bytes = usize::try_from(limits.max_encoded_bytes()).unwrap_or(usize::MAX);
    let cached = persistent
        .as_ref()
        .and_then(|p| p.get(key))
        .filter(|e| e.bytes.len() <= max_bytes);

    let mut rendered_stale = false;
    let mut cached_bytes: Option<Arc<[u8]>> = None;
    let mut req = ConditionalRequest {
        max_bytes,
        etag: None,
        last_modified: None,
    };

    if let Some(entry) = cached {
        let fresh = entry.meta.is_fresh_at(now_unix_secs());
        if fresh {
            super::fetch::drop_caught(fetcher);
            decode_and_finish_native(
                &weak,
                key,
                entry.bytes,
                max_px,
                limits,
                &svg_fonts,
                persistent.as_ref(),
                &waker,
                &alive,
            );
            return;
        }
        if entry.meta.must_revalidate {
            // Do not serve expired pixels before revalidation succeeds; keep validators and bytes
            // so a 304 Not Modified can still render without re-downloading.
            req.etag = entry.meta.etag.clone();
            req.last_modified = entry.meta.last_modified.clone();
            cached_bytes = Some(entry.bytes);
        } else {
            let input = build_fetched_input(Arc::clone(&entry.bytes), max_px, limits);
            let reload_input = prepare_reload(&input, limits);
            match input.decode(&svg_fonts, &alive) {
                Some(Ok(ok_dec)) => {
                    if let Some(strong) = weak.upgrade() {
                        store_reload(&strong, reload_input, &svg_fonts, &waker);
                        Image::new(strong).finish_swappable_from_worker(
                            Ok::<_, crate::DecodeFailure>(ok_dec),
                            &waker,
                        );
                        req.etag = entry.meta.etag.clone();
                        req.last_modified = entry.meta.last_modified.clone();
                        rendered_stale = true;
                        cached_bytes = Some(entry.bytes);
                    }
                }
                Some(Err(_)) => {
                    if let Some(p) = &persistent {
                        p.remove(key);
                    }
                }
                None => {}
            }
        }
    }

    if !alive() {
        super::fetch::drop_caught(fetcher);
        return;
    }
    match call_cond_fetcher(fetcher, req) {
        Ok(FetchResponse::NotModified {
            etag,
            last_modified,
            cache_control,
        }) => {
            if cached_bytes.is_some()
                && let Some(p) = &persistent
            {
                p.touch_meta(
                    key,
                    etag.as_deref(),
                    last_modified.as_deref(),
                    cache_control.as_deref(),
                )
                .ok();
            }
            if !rendered_stale {
                if let Some(bytes) = cached_bytes {
                    decode_and_finish_native(
                        &weak,
                        key,
                        bytes,
                        max_px,
                        limits,
                        &svg_fonts,
                        persistent.as_ref(),
                        &waker,
                        &alive,
                    );
                } else if let Some(strong) = weak.upgrade() {
                    Image::new(strong).finish_from_worker(
                        Err(ImageError(
                            "unexpected 304 Not Modified without cached entry".into(),
                        )),
                        &waker,
                    );
                }
            }
        }
        Ok(FetchResponse::Fresh {
            bytes,
            etag,
            last_modified,
            cache_control,
            content_type,
        }) => {
            if let Err(err) = validate_bytes(&bytes, max_bytes) {
                if !rendered_stale && let Some(strong) = weak.upgrade() {
                    Image::new(strong).finish_from_worker(Err(err), &waker);
                }
                return;
            }
            if let Some(p) = &persistent {
                if let Some(meta) = store_meta(
                    p,
                    etag.as_deref(),
                    last_modified.as_deref(),
                    cache_control.as_deref(),
                    content_type.as_deref(),
                ) {
                    p.put(key, &bytes, meta).ok();
                } else {
                    p.remove(key);
                }
            }
            if rendered_stale
                && cached_bytes
                    .as_ref()
                    .is_some_and(|old| old.as_ref() == bytes.as_ref())
            {
                return;
            }
            let input = build_fetched_input(bytes, max_px, limits);
            let reload_input = prepare_reload(&input, limits);
            if let Some(decoded) = input.decode(&svg_fonts, &alive) {
                if rendered_stale {
                    if let Ok(new_dec) = decoded
                        && let Some(strong) = weak.upgrade()
                    {
                        store_reload(&strong, reload_input, &svg_fonts, &waker);
                        Image::new(strong).replace_decoded(Arc::new(new_dec), &waker);
                    }
                } else if let Some(strong) = weak.upgrade() {
                    store_reload(&strong, reload_input, &svg_fonts, &waker);
                    Image::new(strong).finish_from_worker(decoded, &waker);
                }
            }
        }
        Err(err) => {
            if !rendered_stale && let Some(strong) = weak.upgrade() {
                Image::new(strong).finish_from_worker(Err(err), &waker);
            }
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
#[allow(clippy::too_many_arguments)]
async fn decode_and_finish_web(
    weak: &Weak<State>,
    key: ImageId,
    bytes: Arc<[u8]>,
    max_px: Option<u32>,
    limits: ImageLimits,
    svg_fonts: SvgFontSnapshot,
    persistent: Option<&PersistentCache>,
    waker: &rune_core::Waker,
    alive: &impl Fn() -> bool,
) {
    let input = build_fetched_input(bytes, max_px, limits);
    if let Some(decoded) = decode_input_web(input, svg_fonts, weak, alive).await {
        if decoded.is_err()
            && let Some(p) = persistent
        {
            let _ = p.remove_async(key).await;
        }
        if let Some(strong) = weak.upgrade() {
            Image::new(strong).finish(decoded);
            waker();
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
async fn run_web<F>(
    weak: Weak<State>,
    key: ImageId,
    max_px: Option<u32>,
    limits: ImageLimits,
    svg_fonts: SvgFontSnapshot,
    persistent: Option<PersistentCache>,
    waker: rune_core::Waker,
    fetcher: F,
) where
    F: FnOnce(ConditionalRequest) -> Result<FetchResponse, ImageError> + Send + 'static,
{
    let alive = || wanted(&weak);
    if !alive() {
        return;
    }
    let max_bytes = usize::try_from(limits.max_encoded_bytes()).unwrap_or(usize::MAX);
    let cached = match &persistent {
        Some(p) => p
            .get_async(key)
            .await
            .filter(|e| e.bytes.len() <= max_bytes),
        None => None,
    };
    let mut rendered_stale = false;
    let mut cached_bytes: Option<Arc<[u8]>> = None;
    let mut req = ConditionalRequest {
        max_bytes,
        etag: None,
        last_modified: None,
    };
    if let Some(entry) = cached {
        let fresh = entry.meta.is_fresh_at(now_unix_secs());
        if fresh {
            decode_and_finish_web(
                &weak,
                key,
                entry.bytes,
                max_px,
                limits,
                svg_fonts,
                persistent.as_ref(),
                &waker,
                &alive,
            )
            .await;
            return;
        }
        if entry.meta.must_revalidate {
            req.etag = entry.meta.etag.clone();
            req.last_modified = entry.meta.last_modified.clone();
            cached_bytes = Some(entry.bytes);
        } else {
            let input = build_fetched_input(Arc::clone(&entry.bytes), max_px, limits);
            match decode_input_web(input, svg_fonts.clone(), &weak, &alive).await {
                Some(Ok(ok_dec)) => {
                    if let Some(strong) = weak.upgrade() {
                        Image::new(strong).finish_swappable(Ok::<_, crate::DecodeFailure>(ok_dec));
                        waker();
                        req.etag = entry.meta.etag.clone();
                        req.last_modified = entry.meta.last_modified.clone();
                        rendered_stale = true;
                        cached_bytes = Some(entry.bytes);
                    }
                }
                Some(Err(_)) => {
                    if let Some(p) = &persistent {
                        let _ = p.remove_async(key).await;
                    }
                }
                None => {}
            }
        }
    }
    if !alive() {
        return;
    }
    match call_cond_fetcher(fetcher, req) {
        Ok(FetchResponse::NotModified {
            etag,
            last_modified,
            cache_control,
        }) => {
            if cached_bytes.is_some()
                && let Some(p) = &persistent
            {
                let _ = p
                    .touch_meta_async(
                        key,
                        etag.as_deref(),
                        last_modified.as_deref(),
                        cache_control.as_deref(),
                    )
                    .await;
            }
            if !rendered_stale {
                if let Some(bytes) = cached_bytes {
                    decode_and_finish_web(
                        &weak,
                        key,
                        bytes,
                        max_px,
                        limits,
                        svg_fonts,
                        persistent.as_ref(),
                        &waker,
                        &alive,
                    )
                    .await;
                } else if let Some(strong) = weak.upgrade() {
                    Image::new(strong).finish(Err(ImageError(
                        "unexpected 304 Not Modified without cached entry".into(),
                    )));
                    waker();
                }
            }
        }
        Ok(FetchResponse::Fresh {
            bytes,
            etag,
            last_modified,
            cache_control,
            content_type,
        }) => {
            if let Err(err) = validate_bytes(&bytes, max_bytes) {
                if !rendered_stale && let Some(strong) = weak.upgrade() {
                    Image::new(strong).finish(Err(err));
                    waker();
                }
                return;
            }
            if let Some(p) = &persistent {
                if let Some(meta) = store_meta(
                    p,
                    etag.as_deref(),
                    last_modified.as_deref(),
                    cache_control.as_deref(),
                    content_type.as_deref(),
                ) {
                    p.put_async(key, &bytes, meta).await.ok();
                } else {
                    let _ = p.remove_async(key).await;
                }
            }
            if rendered_stale
                && cached_bytes
                    .as_ref()
                    .is_some_and(|old| old.as_ref() == bytes.as_ref())
            {
                return;
            }
            let input = build_fetched_input(bytes, max_px, limits);
            if let Some(decoded) = decode_input_web(input, svg_fonts, &weak, &alive).await {
                if rendered_stale {
                    if let Ok(new_dec) = decoded
                        && let Some(strong) = weak.upgrade()
                    {
                        Image::new(strong).replace_decoded(Arc::new(new_dec), &waker);
                    }
                } else if let Some(strong) = weak.upgrade() {
                    Image::new(strong).finish(decoded);
                    waker();
                }
            }
        }
        Err(err) => {
            if !rendered_stale && let Some(strong) = weak.upgrade() {
                Image::new(strong).finish(Err(err));
                waker();
            }
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "web-browser")))]
fn run_sync_no_browser<F>(
    weak: Weak<State>,
    key: ImageId,
    max_px: Option<u32>,
    limits: ImageLimits,
    svg_fonts: SvgFontSnapshot,
    persistent: Option<PersistentCache>,
    waker: rune_core::Waker,
    fetcher: F,
) where
    F: FnOnce(ConditionalRequest) -> Result<FetchResponse, ImageError> + Send + 'static,
{
    let Some(strong) = weak.upgrade() else { return };
    let max_bytes = usize::try_from(limits.max_encoded_bytes()).unwrap_or(usize::MAX);
    if let Some(entry) = persistent.as_ref().and_then(|p| p.get(key))
        && entry.bytes.len() <= max_bytes
        && entry.meta.is_fresh_at(now_unix_secs())
    {
        let input = build_fetched_input(entry.bytes, max_px, limits);
        if let Some(decoded) = input.decode(&svg_fonts, &|| true) {
            Image::new(strong).finish(decoded);
            waker();
        }
        return;
    }
    match call_cond_fetcher(
        fetcher,
        ConditionalRequest {
            max_bytes,
            etag: None,
            last_modified: None,
        },
    ) {
        Ok(FetchResponse::Fresh {
            bytes,
            etag,
            last_modified,
            cache_control,
            content_type,
        }) => {
            if let Err(err) = validate_bytes(&bytes, max_bytes) {
                Image::new(strong).finish(Err(err));
                waker();
                return;
            }
            if let Some(p) = &persistent
                && let Some(meta) = store_meta(
                    p,
                    etag.as_deref(),
                    last_modified.as_deref(),
                    cache_control.as_deref(),
                    content_type.as_deref(),
                )
            {
                p.put(key, &bytes, meta).ok();
            }
            let input = build_fetched_input(bytes, max_px, limits);
            if let Some(decoded) = input.decode(&svg_fonts, &|| true) {
                Image::new(strong).finish(decoded);
                waker();
            }
        }
        Ok(FetchResponse::NotModified { .. }) => {
            Image::new(strong).finish(Err(ImageError(
                "unexpected 304 Not Modified without cached entry".into(),
            )));
            waker();
        }
        Err(err) => {
            Image::new(strong).finish(Err(err));
            waker();
        }
    }
}
