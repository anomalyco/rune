//! Off-UI-thread Lottie execution pipeline: native bounded worker pool (`rune_core::task::spawn`)
//! and `wasm32` `spawn_local` async runner with `Weak<State>` cancellation and unlocked `Waker`
//! notification.

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::collections::VecDeque;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};

use rune_core::Waker;
use rune_vector::{DotLottieLimits, LottieAnimation, LottieError, LottieImageAsset};

use crate::{Image, ImageCache, ImageLimits};

use super::cache::CacheInner;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use super::handle::NotifyGuard;
use super::handle::{LoadedLottie, Lottie, State};

type AssetResolver = Box<dyn FnMut(&LottieImageAsset) -> Option<Arc<[u8]>> + Send>;
type UrlFetcher = Box<dyn FnOnce(&str, usize) -> Result<Arc<[u8]>, LottieError> + Send>;
type ByteLoader = Box<dyn FnOnce() -> Result<Arc<[u8]>, LottieError> + Send>;

pub(crate) enum LoadInput {
    Bytes(Arc<[u8]>),
    BytesWithResolver(Arc<[u8]>, AssetResolver),
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    File(PathBuf),
    RemoteUrl(String),
    FetchedUrl(String, UrlFetcher),
    Loader(ByteLoader),
    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
    Gated(Box<LoadInput>, std::sync::mpsc::Receiver<()>),
}

pub(super) struct LoadSpec {
    pub(super) input: LoadInput,
    pub(super) animation_id: Option<String>,
    pub(super) limits: DotLottieLimits,
    pub(super) image_limits: ImageLimits,
    pub(super) images: Arc<ImageCache>,
}

impl LoadSpec {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    fn execute_caught(self, alive: &dyn Fn() -> bool) -> Option<Result<Arc<LoadedLottie>, LottieError>> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.execute(alive)))
            .unwrap_or_else(|panic| {
                let why = panic
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("no message");
                let msg = format!("lottie background loader panicked: {why}");
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Image,
                    rune_core::diagnostic::DiagnosticSeverity::Error,
                    rune_core::diagnostic::DiagnosticCode::ImageDecodePanic,
                    None,
                    &msg,
                );
                Some(Err(LottieError::Io(msg)))
            })
    }

    fn execute(self, alive: &dyn Fn() -> bool) -> Option<Result<Arc<LoadedLottie>, LottieError>> {
        if !alive() {
            return None;
        }
        let Self {
            input,
            animation_id,
            limits,
            image_limits,
            images,
        } = self;

        let parsed = match input {
            LoadInput::Bytes(bytes) => LottieAnimation::from_bytes_with_resolver(
                &bytes,
                &limits,
                animation_id.as_deref(),
                |_| None,
            ),
            LoadInput::BytesWithResolver(bytes, mut resolver) => {
                LottieAnimation::from_bytes_with_resolver(
                    &bytes,
                    &limits,
                    animation_id.as_deref(),
                    |asset| resolver(asset),
                )
            }
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            LoadInput::File(path) => {
                let raw = match crate::decode::read_regular_file_checked_max(
                    &path,
                    limits.max_archive_bytes as u64,
                ) {
                    Ok(bytes) => bytes,
                    Err(fail) => return Some(Err(LottieError::Io(fail.error.0))),
                };
                if !alive() {
                    return None;
                }
                LottieAnimation::from_bytes_with_resolver(
                    &raw,
                    &limits,
                    animation_id.as_deref(),
                    |_| None,
                )
            }
            LoadInput::RemoteUrl(url) => Err(LottieError::UrlRejected(format!(
                "{url}: only web fetches remote URLs automatically; on native use LottieCache::load_url_with_fetcher or load_async"
            ))),
            LoadInput::FetchedUrl(url, fetcher) => {
                let bytes = match fetcher(&url, limits.max_archive_bytes) {
                    Ok(b) => b,
                    Err(e) => return Some(Err(e)),
                };
                if !alive() {
                    return None;
                }
                if bytes.len() > limits.max_archive_bytes {
                    return Some(Err(LottieError::ArchiveSizeLimitExceeded {
                        bytes: bytes.len(),
                        max: limits.max_archive_bytes,
                    }));
                }
                LottieAnimation::from_bytes_with_resolver(
                    &bytes,
                    &limits,
                    animation_id.as_deref(),
                    |_| None,
                )
            }
            LoadInput::Loader(loader) => {
                let bytes = match loader() {
                    Ok(b) => b,
                    Err(e) => return Some(Err(e)),
                };
                if !alive() {
                    return None;
                }
                if bytes.len() > limits.max_archive_bytes {
                    return Some(Err(LottieError::ArchiveSizeLimitExceeded {
                        bytes: bytes.len(),
                        max: limits.max_archive_bytes,
                    }));
                }
                LottieAnimation::from_bytes_with_resolver(
                    &bytes,
                    &limits,
                    animation_id.as_deref(),
                    |_| None,
                )
            }
            #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
            LoadInput::Gated(inner, release) => {
                if release.recv().is_err() {
                    return Some(Err(LottieError::Cancelled));
                }
                if !alive() {
                    return None;
                }
                return LoadSpec {
                    input: *inner,
                    animation_id,
                    limits,
                    image_limits,
                    images,
                }
                .execute(alive);
            }
        };

        if !alive() {
            return None;
        }
        Some(parsed.and_then(|anim| {
            build_loaded(anim, &images, image_limits, limits.max_total_decompressed_bytes)
        }))
    }
}

pub(super) fn preflight_decoded_image_bytes(
    raw: &[u8],
    image_limits: ImageLimits,
) -> Result<usize, LottieError> {
    let dims = if crate::decode::is_svg(raw) {
        crate::cache::svg_fonts::preflight_dimensions(raw, image_limits, &crate::cache::SvgFontSnapshot::empty())
    } else {
        crate::header::probe_dimensions_with_limits(raw, image_limits)
    };
    let (w, h) = dims.map_err(|_| LottieError::ImageAssetLimitExceeded {
        max: usize::try_from(image_limits.max_alloc()).unwrap_or(usize::MAX),
    })?;
    Ok(crate::mips::mip_chain_bytes(w, h))
}

fn build_loaded(
    anim: LottieAnimation,
    images: &ImageCache,
    image_limits: ImageLimits,
    max_decoded_image_bytes: usize,
) -> Result<Arc<LoadedLottie>, LottieError> {
    let drawable_ids: Vec<String> = anim.drawable_image_asset_ids().to_vec();
    let drawable_refs: Vec<&str> = drawable_ids.iter().map(String::as_str).collect();
    build_loaded_for_drawable_ids(
        anim,
        &drawable_refs,
        images,
        image_limits,
        max_decoded_image_bytes,
    )
}

/// Decodes only image assets referenced by drawable layers after pre-flighting every asset's
/// decoded RGBA8 + mip-chain byte footprint against `image_limits` and `max_decoded_image_bytes`,
/// and adds the deduplicated decoded pixel bytes to `LoadedLottie::estimated_bytes`.
pub(super) fn build_loaded_for_drawable_ids(
    anim: LottieAnimation,
    drawable_ids: &[&str],
    images: &ImageCache,
    image_limits: ImageLimits,
    max_decoded_image_bytes: usize,
) -> Result<Arc<LoadedLottie>, LottieError> {
    let mut decoded_images: Vec<(String, Image)> = Vec::new();
    let mut total_decoded_bytes: usize = 0;

    if !drawable_ids.is_empty() {
        let eff_limits = image_limits.with_first_frame_only(true);
        let mut seen_hashes: std::collections::HashSet<[u8; 32]> =
            std::collections::HashSet::new();
        let mut to_decode: Vec<(String, Arc<[u8]>)> = Vec::new();

        for asset in anim.image_assets() {
            if !drawable_ids.contains(&asset.id.as_str()) {
                continue;
            }
            let Some(raw) = &asset.bytes else {
                continue;
            };
            let asset_bytes = preflight_decoded_image_bytes(raw, eff_limits)?;
            let content_hash = *rune_core::blake3::hash(raw).as_bytes();
            if seen_hashes.insert(content_hash) {
                total_decoded_bytes = total_decoded_bytes
                    .checked_add(asset_bytes)
                    .filter(|&n| n <= max_decoded_image_bytes)
                    .ok_or(LottieError::ImageAssetLimitExceeded {
                        max: max_decoded_image_bytes,
                    })?;
            }
            to_decode.push((asset.id.clone(), Arc::clone(raw)));
        }

        for (id, raw) in to_decode {
            let img = images.load_with_limits(raw, eff_limits);
            decoded_images.push((id, img));
        }
    }

    let anim_bytes = anim.estimated_bytes();
    let estimated_bytes = anim_bytes.saturating_add(total_decoded_bytes);
    Ok(Arc::new(LoadedLottie {
        animation: Arc::new(anim),
        images: decoded_images,
        estimated_bytes,
        anim_bytes,
    }))
}

fn finish_state(
    weak: &Weak<State>,
    cache_weak: &Weak<Mutex<CacheInner>>,
    waker: &Waker,
    outcome: Result<Arc<LoadedLottie>, LottieError>,
) {
    let Some(state) = weak.upgrade() else {
        return;
    };
    let retain = outcome.as_ref().ok().map(|l| (l.estimated_bytes, l.anim_bytes));
    if state.result.set(outcome).is_err() {
        return;
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let _notify = NotifyGuard::enter(&state.notified);
    if let (Some((bytes, gauge_bytes)), Some(cache)) = (retain, cache_weak.upgrade()) {
        let id = state.id;
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain_in_lru_with_gauge(id, Arc::clone(&state), bytes, gauge_bytes);
    }
    // Release the worker's strong Arc<State> outside the cache lock and before invoking the waker
    // or signalling `notified` on drop, so callers waking from wait() see strong_count == 1 after
    // dropping their handle (e.g. in LottieCache::rest).
    drop(state);
    waker();
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct Job {
    state: Weak<State>,
    cache: Weak<Mutex<CacheInner>>,
    spec: LoadSpec,
    waker: Waker,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
const LOTTIE_WORKERS: usize = 4;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
static LOTTIE_QUEUE: Mutex<(VecDeque<Job>, usize)> = Mutex::new((VecDeque::new(), 0));

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn enqueue_job(job: Job) -> bool {
    let mut q = LOTTIE_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    q.0.push_back(job);
    let max_workers = LOTTIE_WORKERS.min(
        std::thread::available_parallelism().map_or(1, |n| n.get()),
    );
    if q.1 >= max_workers {
        return true;
    }
    q.1 += 1;
    drop(q);
    let err = match rune_core::task::spawn("rune-lottie", drain_jobs) {
        Ok(()) => return true,
        Err(err) => err,
    };
    let has_worker = {
        let mut q = LOTTIE_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        q.1 = q.1.saturating_sub(1);
        if q.1 > 0 {
            true
        } else {
            q.0.pop_back();
            false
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
        format!("lottie background worker could not start: {err}"),
    );
    has_worker
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn drain_jobs() {
    struct Guard {
        active: bool,
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            if !self.active {
                return;
            }
            let respawn = {
                let mut q = LOTTIE_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                if q.0.is_empty() {
                    q.1 = q.1.saturating_sub(1);
                    false
                } else {
                    true
                }
            };
            if respawn
                && let Err(err) = rune_core::task::spawn("rune-lottie", drain_jobs)
            {
                {
                    let mut q = LOTTIE_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                    q.1 = q.1.saturating_sub(1);
                }
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Image,
                    rune_core::diagnostic::DiagnosticSeverity::Error,
                    rune_core::diagnostic::DiagnosticCode::ImageWorkerUnavailable,
                    None,
                    format!("lottie background worker could not respawn: {err}"),
                );
            }
        }
    }

    let mut guard = Guard { active: true };
    loop {
        let job = {
            let mut q = LOTTIE_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            let Some(job) = q.0.pop_front() else {
                q.1 = q.1.saturating_sub(1);
                guard.active = false;
                return;
            };
            job
        };
        let weak = job.state;
        let alive = || weak.strong_count() > 0;
        if let Some(outcome) = job.spec.execute_caught(&alive) {
            finish_state(&weak, &job.cache, &job.waker, outcome);
        }
    }
}


/// Dispatches `spec` onto the background worker pool (native) or a `spawn_local` task (web),
/// holding only weak references to `state` and `cache` so dropped handles cancel cleanly.
pub(super) fn spawn_load(
    handle: &Lottie,
    weak: Weak<State>,
    cache_weak: Weak<Mutex<CacheInner>>,
    spec: LoadSpec,
    waker: Waker,
) {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let job = Job {
            state: weak,
            cache: cache_weak,
            spec,
            waker,
        };
        if !enqueue_job(job) {
            handle
                .state()
                .set_immediate_error(LottieError::Io("lottie background worker stopped".into()));
        }
    }

    #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
    {
        let _unused = handle;
        rune_core::web_promise::spawn_local(async move {
            let alive = || weak.strong_count() > 0;
            if !alive() {
                return;
            }
            let outcome = match spec.input {
                LoadInput::RemoteUrl(url) => {
                    let weak_start = weak.clone();
                    let weak_done = weak.clone();
                    let fetched = crate::from_url::fetch_raw_bytes(
                        &url,
                        spec.limits.max_archive_bytes as u64,
                        move |cid| {
                            if let Some(st) = weak_start.upgrade() {
                                st.fetch_cancel
                                    .store(cid, std::sync::atomic::Ordering::Release);
                            }
                        },
                        move || {
                            if let Some(st) = weak_done.upgrade() {
                                st.fetch_cancel
                                    .store(0, std::sync::atomic::Ordering::Release);
                            }
                        },
                    )
                    .await;
                    if !alive() {
                        return;
                    }
                    match fetched {
                        Ok(bytes) => {
                            let res = LottieAnimation::from_bytes_with_resolver(
                                &bytes,
                                &spec.limits,
                                spec.animation_id.as_deref(),
                                |_| None,
                            );
                            res.and_then(|anim| {
                                build_loaded(
                                    anim,
                                    &spec.images,
                                    spec.image_limits,
                                    spec.limits.max_total_decompressed_bytes,
                                )
                            })
                        }
                        Err(e) if e.0.contains("redirects are disallowed") => {
                            Err(LottieError::UrlRejected(e.0))
                        }
                        Err(e) => Err(LottieError::Io(e.0)),
                    }
                }
                other => {
                    let next_spec = LoadSpec { input: other, ..spec };
                    match next_spec.execute(&alive) {
                        Some(res) => res,
                        None => return,
                    }
                }
            };
            finish_state(&weak, &cache_weak, &waker, outcome);
        });
    }

    #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), not(feature = "web-browser")))]
    {
        let _unused = handle;
        let alive = || weak.strong_count() > 0;
        if !alive() {
            return;
        }
        let outcome = match spec.input {
            LoadInput::RemoteUrl(url) => Err(LottieError::Io(format!(
                "{url}: browser URL fetching requires rune-image's `web-browser` feature"
            ))),
            other => {
                let next_spec = LoadSpec { input: other, ..spec };
                match next_spec.execute(&alive) {
                    Some(res) => res,
                    None => return,
                }
            }
        };
        finish_state(&weak, &cache_weak, &waker, outcome);
    }
}
