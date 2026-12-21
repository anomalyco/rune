//! Background keyed image fetching (dedicated bounded fetch pool on native, `spawn_local` / sync
//! on `wasm32`) and browser-side encoded/URL decode dispatch.

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
use std::future::Future;
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
use std::pin::Pin;
use std::sync::{Arc, Weak};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::sync::Mutex;

use super::{Image, ImageCache, ImageId, ImageLimits, Input, Pixels, ReloadSpec, SvgFontSnapshot};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::decode::{Job, JobTarget, decode_later, wanted};
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
use crate::decode::{browser_decodes, decode_encoded_in_browser, wanted};
use crate::decode::{hash_limits, scaled_pixels};
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
use crate::from_url;
#[cfg(any(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    feature = "web-browser"
))]
use crate::State;
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
use crate::{DecodeFailure, Decoded};
use crate::ImageError;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
type FetchFn = Box<dyn FnOnce(usize) -> Result<Arc<[u8]>, ImageError> + Send + 'static>;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
type FetchFn = Box<dyn FnOnce(usize) -> Result<Arc<[u8]>, ImageError> + 'static>;

pub(super) enum FetchSlot {
    Hit(Image),
    Miss(Image),
}

/// Bounded background fetch workers for the process, kept strictly separate from `DECODING` so
/// slow network or disk fetches never starve local image decodes.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
const FETCHERS: usize = 4;

/// Every 8th fetch pop selects the oldest live job so older visible requests cannot starve under
/// continuous scrolling, while the other 7 pops serve highest-recency LIFO jobs first.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
const FETCH_AGING_INTERVAL: u64 = 8;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
enum FetchWork {
    Bytes {
        fetcher: FetchFn,
        max_px: Option<u32>,
        limits: ImageLimits,
        svg_fonts: SvgFontSnapshot,
    },
    Custom(Box<dyn FnOnce() + Send + 'static>),
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct FetchJob {
    state: Weak<State>,
    work: FetchWork,
    waker: rune_core::Waker,
    /// Immutable enqueue sequence assigned when queued; drives every-8th-pop anti-starvation so
    /// repeated cache-hit touches on `State::request_seq` cannot starve long-waiting requests.
    enqueued_seq: u64,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct FetchQueue {
    pending: Vec<FetchJob>,
    workers: usize,
    pops: u64,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl FetchQueue {
    const fn new() -> Self {
        Self { pending: Vec::new(), workers: 0, pops: 0 }
    }

    fn push(&mut self, mut job: FetchJob) -> u64 {
        if self.pending.is_empty() {
            self.pops = 0;
        }
        let seq = crate::next_request_seq();
        job.enqueued_seq = seq;
        self.pending.push(job);
        seq
    }

    /// Pops the next live fetch job: 7 of every 8 pops select highest LIFO recency
    /// (`State::request_seq`), and every 8th pop selects the minimum immutable `enqueued_seq` for
    /// anti-starvation. Cancelled jobs and temporary strong `State` refs are moved into `dead` and
    /// `retired` so the caller drops them outside the `FETCHING` lock.
    fn pop_next(
        &mut self,
        dead: &mut Vec<FetchJob>,
        retired: &mut Vec<Arc<State>>,
    ) -> Option<FetchJob> {
        let oldest_turn = (self.pops.wrapping_add(1)) % FETCH_AGING_INTERVAL == 0;
        let mut i = 0;
        let mut best_idx: Option<usize> = None;
        let mut best_key: (u64, u64) = (0, 0);
        while i < self.pending.len() {
            let enqueued = self.pending[i].enqueued_seq;
            let Some(strong) = self.pending[i].state.upgrade() else {
                dead.push(self.pending.swap_remove(i));
                continue;
            };
            let priority = strong.request_seq().max(enqueued);
            retired.push(strong);
            let key = if oldest_turn { (enqueued, enqueued) } else { (priority, enqueued) };
            let better = match best_idx {
                None => true,
                Some(_) if oldest_turn => key < best_key,
                Some(_) => key > best_key,
            };
            if better {
                best_idx = Some(i);
                best_key = key;
            }
            i += 1;
        }
        if let Some(idx) = best_idx {
            self.pops = self.pops.wrapping_add(1);
            return Some(self.pending.swap_remove(idx));
        }
        None
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
static FETCHING: Mutex<FetchQueue> = Mutex::new(FetchQueue::new());

/// Drops a caller-supplied fetcher value inside `catch_unwind` so a panicking `Drop` on a
/// cancelled or stranded closure cannot abort queue cleanup or strand live handles.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn drop_caught<T>(value: T) {
    if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(value))) {
        let why = panic
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| panic.downcast_ref::<String>().map(String::as_str));
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Image,
            rune_core::diagnostic::DiagnosticSeverity::Error,
            rune_core::diagnostic::DiagnosticCode::ImageDecodePanic,
            None,
            format!("cancelled image fetcher panicked on drop: {}", why.unwrap_or("no message")),
        );
    }
}

/// Finishes all pending jobs drained when zero fetch workers remain, outside the `FETCHING` lock,
/// so no live handle can ever hang waiting on a stopped fetch pool.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn fail_stranded_jobs(jobs: Vec<FetchJob>, skip_seq: Option<u64>, reason: &str) {
    for job in jobs {
        let FetchJob { state, work, waker, enqueued_seq } = job;
        drop_caught(work);
        if skip_seq == Some(enqueued_seq) {
            continue;
        }
        if let Some(strong) = state.upgrade() {
            Image::new(strong).finish_from_worker(Err(ImageError(reason.into())), &waker);
        }
    }
}

/// Ensures a popped live fetch job always resolves its `Image` handle with an error if an
/// unexpected unwind happens before the job finishes or hands off to `DECODING`.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct LiveFetchGuard {
    state: Weak<State>,
    waker: rune_core::Waker,
    completed: bool,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl LiveFetchGuard {
    fn disarm(&mut self) {
        self.completed = true;
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl Drop for LiveFetchGuard {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        if let Some(strong) = self.state.upgrade() {
            Image::new(strong).finish_from_worker(
                Err(ImageError("image fetch worker aborted before completing".into())),
                &self.waker,
            );
        }
    }
}

/// Queues a custom persistent-cache/fetch task onto the dedicated [`FETCHERS`] worker pool.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn fetch_custom_later(
    state: Weak<State>,
    waker: rune_core::Waker,
    work: impl FnOnce() + Send + 'static,
) -> bool {
    fetch_later(FetchJob {
        state,
        work: FetchWork::Custom(Box::new(work)),
        waker,
        enqueued_seq: 0,
    })
}

/// Queues `job` onto the dedicated background fetch pool, starting up to [`FETCHERS`] shared-task
/// workers that exit to `0` when the queue drains.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn fetch_later(job: FetchJob) -> bool {
    let mut q = FETCHING.lock().unwrap_or_else(|e| e.into_inner());
    let seq = q.push(job);
    if q.workers >= FETCHERS {
        return true;
    }
    q.workers += 1;
    drop(q);
    let err = match rune_core::task::spawn("rune-image-fetch", fetch_jobs) {
        Ok(()) => return true,
        Err(err) => err,
    };
    let (has_worker, stranded) = {
        let mut q = FETCHING.lock().unwrap_or_else(|e| e.into_inner());
        q.workers -= 1;
        if q.workers > 0 {
            (true, Vec::new())
        } else {
            (false, std::mem::take(&mut q.pending))
        }
    };
    let severity = if has_worker {
        rune_core::diagnostic::DiagnosticSeverity::Degraded
    } else {
        rune_core::diagnostic::DiagnosticSeverity::Error
    };
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Image,
        severity,
        rune_core::diagnostic::DiagnosticCode::ImageWorkerUnavailable,
        None,
        format!("image fetch worker could not start: {err}"),
    );
    fail_stranded_jobs(stranded, Some(seq), "image fetch worker stopped");
    has_worker
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn fetch_jobs() {
    struct FetchWorkerGuard {
        active: bool,
    }
    impl Drop for FetchWorkerGuard {
        fn drop(&mut self) {
            if !self.active {
                return;
            }
            let respawn = {
                let mut q = FETCHING.lock().unwrap_or_else(|e| e.into_inner());
                if q.pending.is_empty() {
                    q.workers -= 1;
                    false
                } else {
                    true
                }
            };
            if respawn && let Err(err) = rune_core::task::spawn("rune-image-fetch", fetch_jobs) {
                let stranded = {
                    let mut q = FETCHING.lock().unwrap_or_else(|e| e.into_inner());
                    q.workers -= 1;
                    if q.workers == 0 { std::mem::take(&mut q.pending) } else { Vec::new() }
                };
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Image,
                    rune_core::diagnostic::DiagnosticSeverity::Error,
                    rune_core::diagnostic::DiagnosticCode::ImageWorkerUnavailable,
                    None,
                    format!("image fetch worker could not respawn: {err}"),
                );
                fail_stranded_jobs(stranded, None, "image fetch worker stopped");
            }
        }
    }
    let mut guard = FetchWorkerGuard { active: true };
    let mut dead = Vec::new();
    let mut retired = Vec::new();
    loop {
        let job = {
            let mut q = FETCHING.lock().unwrap_or_else(|e| e.into_inner());
            let next = q.pop_next(&mut dead, &mut retired);
            if next.is_none() {
                q.workers -= 1;
                guard.active = false;
            }
            next
        };
        let mut live_guard = job.as_ref().map(|j| LiveFetchGuard {
            state: j.state.clone(),
            waker: j.waker.clone(),
            completed: false,
        });
        for cancelled in dead.drain(..) {
            drop_caught(cancelled);
        }
        retired.clear();
        let Some(job) = job else {
            return;
        };
        if let Some(live_guard) = live_guard.as_mut() {
            run_fetch_job(job, live_guard);
        }
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn run_fetch_job(job: FetchJob, live_guard: &mut LiveFetchGuard) {
    let FetchJob { state, work, waker, .. } = job;
    let (fetcher, max_px, limits, svg_fonts) = match work {
        FetchWork::Bytes { fetcher, max_px, limits, svg_fonts } => (fetcher, max_px, limits, svg_fonts),
        FetchWork::Custom(run) => {
            if wanted(&state) {
                run();
            } else {
                drop_caught(run);
            }
            live_guard.disarm();
            return;
        }
    };
    if !wanted(&state) {
        live_guard.disarm();
        drop_caught(fetcher);
        return;
    }
    let max_bytes = usize::try_from(limits.max_encoded_bytes()).unwrap_or(usize::MAX);
    let fetched = call_fetcher_caught(fetcher, max_bytes);
    if !wanted(&state) {
        live_guard.disarm();
        return;
    }
    let Some(strong) = state.upgrade() else {
        live_guard.disarm();
        return;
    };
    let input = match validate_fetched(fetched, max_bytes, max_px, limits) {
        Ok(input) => input,
        Err(err) => {
            Image::new(strong).finish_from_worker(Err(err), &waker);
            live_guard.disarm();
            return;
        }
    };
    if limits.gpu_only()
        && let Some(reload_input) = crate::gpu_only::ReloadInput::from_input(&input)
    {
        *strong.reload.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(ReloadSpec { input: reload_input, svg_fonts: svg_fonts.clone(), waker: waker.clone() });
    }
    drop(strong);
    if decode_later(Job {
        target: JobTarget::Image(state.clone()),
        input,
        svg_fonts,
        waker: waker.clone(),
        ktx2_register: None,
    }) {
        live_guard.disarm();
    } else if let Some(strong) = state.upgrade() {
        Image::new(strong)
            .finish_from_worker(Err(ImageError("image worker stopped".into())), &waker);
        live_guard.disarm();
    } else {
        live_guard.disarm();
    }
}

#[inline(never)]
fn call_fetcher_caught(fetcher: FetchFn, max_bytes: usize) -> Result<Arc<[u8]>, ImageError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fetcher(max_bytes))).unwrap_or_else(
        |panic| {
            let why = panic
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic.downcast_ref::<String>().map(String::as_str));
            let msg = format!("image fetcher panicked: {}", why.unwrap_or("no message"));
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Image,
                rune_core::diagnostic::DiagnosticSeverity::Error,
                rune_core::diagnostic::DiagnosticCode::ImageDecodePanic,
                None,
                &msg,
            );
            Err(ImageError(msg))
        },
    )
}

pub(super) fn build_fetched_input(bytes: Arc<[u8]>, max_px: Option<u32>, limits: ImageLimits) -> Input {
    match (max_px, limits.is_default()) {
        (None, true) => Input::Encoded(bytes),
        (None, false) => Input::EncodedLimited(bytes, Box::new(limits)),
        (Some(px), true) => Input::EncodedScaled(bytes, px),
        (Some(px), false) => Input::EncodedScaledLimited(bytes, px, Box::new(limits)),
    }
}

fn validate_fetched(
    fetched: Result<Arc<[u8]>, ImageError>,
    max_bytes: usize,
    max_px: Option<u32>,
    limits: ImageLimits,
) -> Result<Input, ImageError> {
    let bytes = fetched?;
    if bytes.len() > max_bytes {
        return Err(ImageError(format!(
            "fetched image payload ({} bytes) exceeds max_encoded_bytes limit ({max_bytes} bytes)",
            bytes.len(),
        )));
    }
    Ok(build_fetched_input(bytes, max_px, limits))
}

pub(super) fn keyed_id(key: ImageId, limits: ImageLimits, svg_fonts: &SvgFontSnapshot) -> ImageId {
    let mut hash = rune_core::blake3::Hasher::new();
    if limits.is_default() {
        hash.update(b"rune-keyed\0");
    } else {
        hash.update(b"rune-keyed-limited\0");
        hash_limits(&mut hash, limits);
    }
    hash.update(&key);
    svg_fonts.mix_hash(&mut hash);
    *hash.finalize().as_bytes()
}

pub(super) fn keyed_scaled_id(key: ImageId, max_px: u32, limits: ImageLimits, svg_fonts: &SvgFontSnapshot) -> ImageId {
    let mut hash = rune_core::blake3::Hasher::new();
    if limits.is_default() {
        hash.update(b"rune-keyed-scaled\0");
        hash.update(&max_px.to_le_bytes());
    } else {
        hash.update(b"rune-keyed-scaled-limited\0");
        hash.update(&max_px.to_le_bytes());
        hash_limits(&mut hash, limits);
    }
    hash.update(&key);
    svg_fonts.mix_hash(&mut hash);
    *hash.finalize().as_bytes()
}

impl ImageCache {
    /// Returns a cached [`Image`] for `key` in O(1), or runs `fetcher(max_bytes)` on a dedicated
    /// background fetch worker pool (separate from the local decode pool) and hands the returned
    /// bytes to the decoder.
    ///
    /// Unscaled cache keys match [`ImageCache::load_keyed`] /
    /// [`ImageCache::load_keyed_with_limits`], so an entry pre-warmed from disk hits in O(1)
    /// without invoking `fetcher`. Applies [`ImageCache::default_limits`]. Callers are responsible
    /// for scoping `key` (for example by hashing account/session identity with the asset URL or
    /// content digest) when assets are user-scoped.
    pub fn fetch_keyed<F>(&self, key: ImageId, fetcher: F) -> Image
    where
        F: FnOnce(usize) -> Result<Arc<[u8]>, ImageError> + Send + 'static,
    {
        self.fetch_keyed_with_limits(key, self.default_limits, fetcher)
    }

    /// Like [`ImageCache::fetch_keyed`], enforcing explicit per-load [`ImageLimits`] (including
    /// [`ImageLimits::with_max_encoded_bytes`] and [`ImageLimits::with_gpu_only`]).
    ///
    /// `fetcher` receives `limits.max_encoded_bytes()` as its `max_bytes` cap, and the cache
    /// re-checks `bytes.len() <= max_bytes` before decoding.
    pub fn fetch_keyed_with_limits<F>(&self, key: ImageId, limits: ImageLimits, fetcher: F) -> Image
    where
        F: FnOnce(usize) -> Result<Arc<[u8]>, ImageError> + Send + 'static,
    {
        let svg_fonts = SvgFontSnapshot::capture();
        let id = keyed_id(key, limits, &svg_fonts);
        self.fetch_request(id, None, limits, svg_fonts, fetcher)
    }

    /// Like [`ImageCache::fetch_keyed`], downsampling the fetched image to fit `size_pt` points
    /// square at `scale` device pixels per point (like [`ImageCache::load_scaled`]).
    ///
    /// Domain-separated from unscaled [`ImageCache::fetch_keyed`] / [`ImageCache::load_keyed`]
    /// entries and applies [`ImageCache::default_limits`].
    pub fn fetch_keyed_scaled<F>(&self, key: ImageId, size_pt: f32, scale: f32, fetcher: F) -> Image
    where
        F: FnOnce(usize) -> Result<Arc<[u8]>, ImageError> + Send + 'static,
    {
        self.fetch_keyed_scaled_with_limits(key, size_pt, scale, self.default_limits, fetcher)
    }

    /// Like [`ImageCache::fetch_keyed_scaled`], enforcing explicit per-load [`ImageLimits`]
    /// (including [`ImageLimits::with_max_encoded_bytes`] and [`ImageLimits::with_gpu_only`]).
    pub fn fetch_keyed_scaled_with_limits<F>(
        &self,
        key: ImageId,
        size_pt: f32,
        scale: f32,
        limits: ImageLimits,
        fetcher: F,
    ) -> Image
    where
        F: FnOnce(usize) -> Result<Arc<[u8]>, ImageError> + Send + 'static,
    {
        let max_px = scaled_pixels(size_pt, scale);
        let svg_fonts = SvgFontSnapshot::capture();
        let id = keyed_scaled_id(key, max_px, limits, &svg_fonts);
        self.fetch_request(id, Some(max_px), limits, svg_fonts, fetcher)
    }

    #[inline(never)]
    pub(super) fn lookup_or_insert_pending(&self, id: ImageId) -> FetchSlot {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = entries.get(&id).and_then(Weak::upgrade) {
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            state.touch_request_seq();
            return FetchSlot::Hit(Image::new(state));
        }
        let image = Image::new(self.new_state(id, Pixels::from_url(None, None), None));
        entries.insert(id, Arc::downgrade(image.state()));
        FetchSlot::Miss(image)
    }

    fn fetch_request<F>(
        &self,
        id: ImageId,
        max_px: Option<u32>,
        limits: ImageLimits,
        svg_fonts: SvgFontSnapshot,
        fetcher: F,
    ) -> Image
    where
        F: FnOnce(usize) -> Result<Arc<[u8]>, ImageError> + Send + 'static,
    {
        let image = match self.lookup_or_insert_pending(id) {
            FetchSlot::Hit(image) => return image,
            FetchSlot::Miss(image) => image,
        };
        self.fetch_request_inner(image, max_px, limits, svg_fonts, Box::new(fetcher))
    }

    #[inline(never)]
    fn fetch_request_inner(
        &self,
        image: Image,
        max_px: Option<u32>,
        limits: ImageLimits,
        svg_fonts: SvgFontSnapshot,
        fetcher: FetchFn,
    ) -> Image {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            if !fetch_later(FetchJob {
                state: Arc::downgrade(image.state()),
                work: FetchWork::Bytes {
                    fetcher,
                    max_px,
                    limits,
                    svg_fonts,
                },
                waker: self.waker.clone(),
                enqueued_seq: 0,
            }) {
                image.finish(Err(ImageError("image fetch worker stopped".into())));
            }
        }
        #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
        {
            let weak = Arc::downgrade(image.state());
            let wake = self.waker.clone();
            rune_core::web_promise::spawn_local(async move {
                let alive = || wanted(&weak);
                if !alive() {
                    return;
                }
                let max_bytes = usize::try_from(limits.max_encoded_bytes()).unwrap_or(usize::MAX);
                let fetched = call_fetcher_caught(fetcher, max_bytes);
                if !alive() {
                    return;
                }
                let input = match validate_fetched(fetched, max_bytes, max_px, limits) {
                    Ok(input) => input,
                    Err(err) => {
                        if let Some(state) = weak.upgrade() {
                            Image::new(state).finish(Err(err));
                            wake();
                        }
                        return;
                    }
                };
                if limits.gpu_only()
                    && let Some(reload_input) = crate::gpu_only::ReloadInput::from_input(&input)
                    && let Some(state) = weak.upgrade()
                {
                    *state.reload.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(ReloadSpec { input: reload_input, svg_fonts: svg_fonts.clone(), waker: wake.clone() });
                }
                let Some(decoded) = decode_input_web(input, svg_fonts, &weak, &alive).await else {
                    return;
                };
                let Some(state) = weak.upgrade() else {
                    return;
                };
                Image::new(state).finish(decoded);
                wake();
            });
        }
        #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), not(feature = "web-browser")))]
        {
            let max_bytes = usize::try_from(limits.max_encoded_bytes()).unwrap_or(usize::MAX);
            let fetched = call_fetcher_caught(fetcher, max_bytes);
            match validate_fetched(fetched, max_bytes, max_px, limits) {
                Ok(input) => {
                    if limits.gpu_only()
                        && let Some(reload_input) = crate::gpu_only::ReloadInput::from_input(&input)
                    {
                        *image.state().reload.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(ReloadSpec { input: reload_input, svg_fonts: svg_fonts.clone(), waker: self.waker.clone() });
                    }
                    if let Some(decoded) = input.decode(&svg_fonts, &|| true) {
                        image.finish(decoded);
                        (self.waker)();
                    }
                }
                Err(err) => {
                    image.finish(Err(err));
                    (self.waker)();
                }
            }
        }
        image
    }
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
enum WebDecodePlan {
    Url { url: String, opts: from_url::FetchOptions },
    Encoded {
        bytes: Arc<[u8]>,
        limits: ImageLimits,
        max_px: Option<u32>,
        allow_anim: bool,
        intrinsic_override: Option<[f32; 2]>,
    },
    #[cfg(not(feature = "svg"))]
    Svg { bytes: Arc<[u8]>, px: u32, limits: ImageLimits },
    Sync(Input),
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
fn plan_web_decode(input: Input) -> WebDecodePlan {
    let allow_anim = crate::animated::web::allow_browser_animation;
    let url_plan = |url, svg_px, max_raster_px, limits, allow_animation| WebDecodePlan::Url {
        url,
        opts: from_url::FetchOptions { svg_px, max_raster_px, limits, allow_animation },
    };
    let encoded_plan = |bytes, limits, max_px, allow_animation, intrinsic_override| {
        WebDecodePlan::Encoded { bytes, limits, max_px, allow_anim: allow_animation, intrinsic_override }
    };
    match input {
        Input::Url(url, px) => url_plan(url, px, None, ImageLimits::new(), true),
        Input::UrlLimited(limited) => {
            let (url, px, limits) = *limited;
            url_plan(url, px, None, limits, allow_anim(None, limits))
        }
        Input::UrlScaled(scaled) => {
            let (url, max_px, limits) = *scaled;
            url_plan(url, max_px, Some(max_px), limits, allow_anim(Some(max_px), limits))
        }
        Input::UrlResized(resized) => {
            let (url, target, limits) = *resized;
            let max_px = target.max_px();
            url_plan(url, max_px, Some(max_px), limits, allow_anim(Some(max_px), limits))
        }
        Input::Encoded(bytes) if browser_decodes(&bytes) => {
            encoded_plan(bytes, ImageLimits::new(), None, true, None)
        }
        Input::EncodedLimited(bytes, limits) if browser_decodes(&bytes) => {
            let limits = *limits;
            encoded_plan(bytes, limits, None, allow_anim(None, limits), None)
        }
        Input::EncodedScaled(bytes, max_px) if browser_decodes(&bytes) => {
            encoded_plan(bytes, ImageLimits::new(), Some(max_px), false, None)
        }
        Input::EncodedScaledLimited(bytes, max_px, limits) if browser_decodes(&bytes) => {
            let limits = *limits;
            encoded_plan(bytes, limits, Some(max_px), allow_anim(Some(max_px), limits), None)
        }
        Input::EncodedResized(resized) if browser_decodes(&resized.0) => {
            let (bytes, target, limits) = *resized;
            let orig = crate::probe::web_upright_dimensions(&bytes);
            let max_px = orig.map_or_else(|| target.max_px(), |[w, h]| {
                let (tw, th) = target.dimensions(w, h);
                tw.max(th)
            });
            let intrinsic_override = orig.map(|[w, h]| [w as f32, h as f32]);
            encoded_plan(bytes, limits, Some(max_px), allow_anim(Some(max_px), limits), intrinsic_override)
        }
        #[cfg(not(feature = "svg"))]
        Input::Svg(bytes, px) => WebDecodePlan::Svg { bytes, px, limits: ImageLimits::new() },
        #[cfg(not(feature = "svg"))]
        Input::SvgLimited(svg) => {
            let (bytes, px, limits) = *svg;
            WebDecodePlan::Svg { bytes, px, limits }
        }
        input => WebDecodePlan::Sync(input),
    }
}

/// Type-erases the browser decode future behind `Pin<Box<dyn Future>>` so every outer `.await` site
/// polls one shared state machine and keeps only an 8-byte fat pointer live on `wasm32`.
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
#[inline(never)]
pub(crate) fn decode_input_web<'a>(
    input: Input,
    svg_fonts: SvgFontSnapshot,
    weak: &'a Weak<State>,
    alive: &'a dyn Fn() -> bool,
) -> Pin<Box<dyn Future<Output = Option<Result<Decoded, DecodeFailure>>> + 'a>> {
    Box::pin(decode_input_web_inner(input, svg_fonts, weak, alive))
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
#[inline(never)]
async fn decode_input_web_inner(
    input: Input,
    svg_fonts: SvgFontSnapshot,
    weak: &Weak<State>,
    alive: &dyn Fn() -> bool,
) -> Option<Result<Decoded, DecodeFailure>> {
    let decoded = match plan_web_decode(input) {
        WebDecodePlan::Url { url, opts } => {
            from_url::fetch_and_land_in_slices_with_limits(&url, opts, &svg_fonts, weak, alive)
                .await
        }
        WebDecodePlan::Encoded { bytes, limits, max_px, allow_anim, intrinsic_override } => {
            decode_encoded_in_browser(&bytes, limits, max_px, allow_anim, alive)
                .await
                .map(|mut res| {
                    if let (Ok(decoded), Some(intrinsic)) = (&mut res, intrinsic_override)
                        && decoded.intrinsic.is_none()
                    {
                        decoded.intrinsic = Some(intrinsic);
                    }
                    res
                })
        }
        #[cfg(not(feature = "svg"))]
        WebDecodePlan::Svg { bytes, px, limits } => {
            from_url::decode_svg_in_browser("svg", &bytes, px, limits, alive).await
        }
        WebDecodePlan::Sync(input) => return input.decode(&svg_fonts, alive),
    };
    decoded.map(|res| res.map_err(DecodeFailure::from))
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
#[path = "fetch_tests.rs"]
mod tests;