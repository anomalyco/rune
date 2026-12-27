use super::cache::ChunkCacheConfig;
use super::prefetch::PrefetchConfig;
use super::protocol::ByteRange;
use super::state::{ReconnectPolicy, RemoteClock, TransportState};
use super::fetch::{
    FetchError, FetchMethod, FetchRequest, FetchResponse, HttpRangeConfig, RangeFetcher,
};
use super::stream::HttpRangeStream;
use super::url::UrlPolicy;
use super::RemoteError;
use crate::{ByteStream, MediaSource};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Deterministic virtual clock for instant multi-second outage simulations.
struct ManualClock {
    now_ms: AtomicU64,
    sleeps_ms: Mutex<Vec<u64>>,
}

impl ManualClock {
    fn new() -> Self {
        Self { now_ms: AtomicU64::new(0), sleeps_ms: Mutex::new(Vec::new()) }
    }

    fn advance_ms(&self, delta: u64) {
        self.now_ms.fetch_add(delta, Ordering::SeqCst);
    }

    fn total_slept_ms(&self) -> u64 {
        self.sleeps_ms.lock().unwrap().iter().sum()
    }
}

impl RemoteClock for ManualClock {
    fn now_ms(&self) -> u64 {
        self.now_ms.load(Ordering::SeqCst)
    }

    fn sleep_cancellable(&self, duration: Duration, cancelled: &AtomicBool) -> bool {
        if cancelled.load(Ordering::Acquire) {
            return false;
        }
        let ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        self.sleeps_ms.lock().unwrap().push(ms);
        self.now_ms.fetch_add(ms, Ordering::SeqCst);
        !cancelled.load(Ordering::Acquire)
    }
}

#[derive(Clone)]
struct MockBehavior {
    data: Arc<[u8]>,
    etag: Option<String>,
    content_type: String,
    head_status: Option<u16>,
    force_full_200: bool,
    cap_partial_bytes: Option<usize>,
    truncate_first_get_to: Option<usize>,
    outage_window_ms: Option<(u64, u64)>,
    redirect_from_to: Option<(String, String, u16)>,
}

struct MockRangeFetcher {
    clock: Arc<ManualClock>,
    behavior: Mutex<MockBehavior>,
    requests: Mutex<Vec<FetchRequest>>,
    truncated_once: AtomicBool,
}

impl MockRangeFetcher {
    fn new(data: Vec<u8>, clock: Arc<ManualClock>) -> Self {
        Self {
            clock,
            behavior: Mutex::new(MockBehavior {
                data: Arc::from(data),
                etag: Some("\"sha256-clip-v1\"".into()),
                content_type: "video/mp4".into(),
                head_status: None,
                force_full_200: false,
                cap_partial_bytes: None,
                truncate_first_get_to: None,
                outage_window_ms: None,
                redirect_from_to: None,
            }),
            requests: Mutex::new(Vec::new()),
            truncated_once: AtomicBool::new(false),
        }
    }

    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    fn requests(&self) -> Vec<FetchRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl RangeFetcher for MockRangeFetcher {
    fn fetch(&self, request: &FetchRequest) -> Result<FetchResponse, FetchError> {
        self.requests.lock().unwrap().push(request.clone());
        let cfg = self.behavior.lock().unwrap().clone();

        if let Some((start_ms, end_ms)) = cfg.outage_window_ms {
            let now = self.clock.now_ms();
            if now >= start_ms && now < end_ms {
                return Err(FetchError::disconnected("simulated network outage"));
            }
        }

        if let Some((from, to, status)) = &cfg.redirect_from_to
            && request.url.as_str() == from
        {
            return Ok(FetchResponse::redirect(*status, to.clone()));
        }

        match request.method {
            FetchMethod::Head => {
                if let Some(status) = cfg.head_status {
                    return Ok(FetchResponse { status, headers: Vec::new(), body: Vec::new() });
                }
                let mut resp =
                    FetchResponse::head_ok(cfg.data.len() as u64).with_content_type(cfg.content_type);
                if let Some(etag) = cfg.etag {
                    resp = resp.with_etag(etag);
                }
                Ok(resp)
            }
            FetchMethod::Get => {
                if cfg.force_full_200 {
                    let mut resp = FetchResponse::ok(cfg.data.to_vec())
                        .with_content_type(cfg.content_type);
                    if let Some(etag) = cfg.etag {
                        resp = resp.with_etag(etag);
                    }
                    return Ok(resp);
                }

                let Some(req_range) = request.range else {
                    let mut resp = FetchResponse::ok(cfg.data.to_vec())
                        .with_content_type(cfg.content_type);
                    if let Some(etag) = cfg.etag {
                        resp = resp.with_etag(etag);
                    }
                    return Ok(resp);
                };

                let total = cfg.data.len() as u64;
                if req_range.start() >= total {
                    return Ok(FetchResponse::not_satisfiable(total));
                }

                let mut end = req_range.end().min(total - 1);
                if let Some(cap) = cfg.cap_partial_bytes {
                    let capped_end = req_range.start().saturating_add(cap as u64 - 1);
                    end = end.min(capped_end);
                }
                let served_range = ByteRange::new(req_range.start(), end).unwrap();
                let mut slice =
                    cfg.data[served_range.start() as usize..=served_range.end() as usize].to_vec();

                if let Some(trunc_len) = cfg.truncate_first_get_to
                    && !self.truncated_once.swap(true, Ordering::SeqCst)
                    && slice.len() > trunc_len
                {
                    slice.truncate(trunc_len);
                }

                let mut resp = FetchResponse::partial(served_range, total, slice)
                    .with_content_type(cfg.content_type);
                if let Some(etag) = cfg.etag {
                    resp = resp.with_etag(etag);
                }
                Ok(resp)
            }
        }
    }
}

fn synthetic_media(len: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 31 + 17) & 0xff) as u8).collect()
}

fn small_config() -> HttpRangeConfig {
    HttpRangeConfig {
        url_policy: UrlPolicy::strict(),
        cache: ChunkCacheConfig {
            chunk_size: 256,
            max_memory_bytes: 2048,
            max_chunks: 16,
            disk_cache_dir: None,
            max_disk_bytes: 0,
            stale_while_offline: true,
        },
        reconnect: ReconnectPolicy::default(),
        prefetch: PrefetchConfig {
            lookahead_chunks: 2,
            max_coalesce_chunks: 4,
            max_coalesce_gap_bytes: 128,
        },
        request_timeout: Duration::from_secs(5),
        max_single_fetch_bytes: 4096,
        max_full_response_bytes: 4096,
        require_range_support: false,
        probe_on_open: true,
    }
}

#[test]
fn range_scrubbing_hits_chunk_cache_with_zero_local_file_copy() {
    let data = synthetic_media(4096);
    let clock = Arc::new(ManualClock::new());
    let fetcher = Arc::new(MockRangeFetcher::new(data.clone(), Arc::clone(&clock)));

    let stream = HttpRangeStream::builder("https://cdn.example.com/movie.mp4", fetcher.clone())
        .config(small_config())
        .clock(clock)
        .open()
        .unwrap();

    assert_eq!(stream.len(), 4096);
    assert_eq!(stream.mime(), "video/mp4");
    assert_eq!(stream.ext(), "mp4");
    assert!(stream.transport_state().is_connected());

    // Initial HEAD probe was 1 request.
    assert_eq!(fetcher.request_count(), 1);

    // Random scrub reads (simulating MP4 moov at end, then thumbnail offsets across timeline).
    let mut buf = [0u8; 128];
    let n = stream.read_at(3900, &mut buf).unwrap();
    assert_eq!(n, 128);
    assert_eq!(&buf[..], &data[3900..4028]);
    assert_eq!(fetcher.request_count(), 2);

    // Re-reading overlapping offset inside the already-cached chunk must make ZERO network requests.
    let mut buf2 = [0u8; 64];
    let n2 = stream.read_at(3920, &mut buf2).unwrap();
    assert_eq!(n2, 64);
    assert_eq!(&buf2[..], &data[3920..3984]);
    assert_eq!(fetcher.request_count(), 2);
    assert!(stream.cache_stats().memory_hits >= 1);
    assert_eq!(stream.cache_stats().disk_bytes, 0);

    // MediaSource::Stream wrapping reads identical bytes.
    let source = stream.media_source();
    let MediaSource::Stream(ms) = source else {
        panic!("expected MediaSource::Stream");
    };
    let mut thumb_slice = [0u8; 300];
    let n3 = ms.read_at(500, &mut thumb_slice).unwrap();
    assert_eq!(n3, 300);
    assert_eq!(&thumb_slice[..], &data[500..800]);
}

#[test]
fn partial_read_retries_truncated_and_server_capped_206_responses() {
    let data = synthetic_media(2048);
    let clock = Arc::new(ManualClock::new());
    let fetcher = Arc::new(MockRangeFetcher::new(data.clone(), Arc::clone(&clock)));
    {
        let mut b = fetcher.behavior.lock().unwrap();
        // Server caps every 206 to 96 bytes AND truncates the very first 206 at 40 bytes.
        b.cap_partial_bytes = Some(96);
        b.truncate_first_get_to = Some(40);
    }

    let stream = HttpRangeStream::builder("https://cdn.example.com/clip.mp4", fetcher.clone())
        .config(small_config())
        .clock(clock.clone())
        .open()
        .unwrap();

    let mut out = vec![0u8; 256];
    let read = stream.read_at(0, &mut out).unwrap();
    assert_eq!(read, 256);
    assert_eq!(&out[..], &data[0..256]);
    assert!(stream.transport_state().is_connected());

    // Verify sub-range continuation started cleanly at byte 40 after truncation.
    let gets: Vec<ByteRange> = fetcher
        .requests()
        .into_iter()
        .filter(|r| r.method == FetchMethod::Get)
        .filter_map(|r| r.range)
        .collect();
    assert_eq!(gets[0], ByteRange::new(0, 255).unwrap());
    assert_eq!(gets[1], ByteRange::new(40, 255).unwrap());
}

#[test]
fn simulated_30s_network_drop_transitions_reconnecting_offline_and_recovers() {
    let data = synthetic_media(2048);
    let clock = Arc::new(ManualClock::new());
    let fetcher = Arc::new(MockRangeFetcher::new(data.clone(), Arc::clone(&clock)));

    let wake_count = Arc::new(AtomicUsize::new(0));
    let wake_counter = Arc::clone(&wake_count);

    let stream = HttpRangeStream::builder("https://cdn.example.com/stream.mp4", fetcher.clone())
        .config(small_config())
        .clock(clock.clone())
        .waker(Arc::new(move || {
            wake_counter.fetch_add(1, Ordering::SeqCst);
        }))
        .open()
        .unwrap();

    // Warm chunk 0 while connected.
    let mut head_buf = [0u8; 256];
    assert_eq!(stream.read_at(0, &mut head_buf).unwrap(), 256);
    assert_eq!(&head_buf[..], &data[0..256]);

    // Simulate a full 30-second network outage from t=1_000ms to t=31_000ms.
    clock.advance_ms(1_000);
    fetcher.behavior.lock().unwrap().outage_window_ms = Some((1_000, 31_000));

    // Read an uncached chunk across the 30-second outage; default max_retry_window is 35s,
    // so exponential backoff transitions through Reconnecting -> Offline and recovers cleanly!
    let mut tail_buf = [0u8; 256];
    let n = stream.read_at(1024, &mut tail_buf).unwrap();
    assert_eq!(n, 256);
    assert_eq!(&tail_buf[..], &data[1024..1280]);

    let snap = stream.transport_snapshot();
    assert!(snap.state.is_connected());
    assert_eq!(snap.total_reconnects, 1);
    assert_eq!(snap.consecutive_failures, 0);
    assert!(clock.total_slept_ms() >= 30_000);
    assert!(wake_count.load(Ordering::SeqCst) >= 3);
}

#[test]
fn offline_allows_cached_stale_reads_and_recovers_on_probe_reconnect() {
    let data = synthetic_media(2048);
    let clock = Arc::new(ManualClock::new());
    let fetcher = Arc::new(MockRangeFetcher::new(data.clone(), Arc::clone(&clock)));

    let mut cfg = small_config();
    cfg.reconnect.offline_threshold = Duration::from_millis(200);
    cfg.reconnect.max_retry_window = Duration::from_secs(2);

    let stream = HttpRangeStream::builder("https://cdn.example.com/clip.mp4", fetcher.clone())
        .config(cfg)
        .clock(clock.clone())
        .open()
        .unwrap();

    // Cache chunk 0 while online.
    let mut c0 = [0u8; 256];
    assert_eq!(stream.read_at(0, &mut c0).unwrap(), 256);

    // Drop network for 30s.
    fetcher.behavior.lock().unwrap().outage_window_ms = Some((0, 30_000));

    // Uncached chunk read exhausts 2s retry window and enters Offline cleanly without wedging.
    let mut c4 = [0u8; 256];
    let err = stream.read_at(1024, &mut c4).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    assert!(matches!(
        stream.transport_state(),
        TransportState::Offline { cached_reads_available: true, .. }
    ));

    // Cached chunk 0 MUST remain readable while Offline!
    let mut c0_offline = [0u8; 128];
    assert_eq!(stream.read_at(64, &mut c0_offline).unwrap(), 128);
    assert_eq!(&c0_offline[..], &data[64..192]);

    // Network recovers at t=30_000ms.
    clock.advance_ms(30_000);
    let recovered_state = stream.probe_reconnect().unwrap();
    assert!(recovered_state.is_connected());
    assert_eq!(stream.transport_snapshot().total_reconnects, 1);

    // Uncached chunk 4 now succeeds cleanly.
    assert_eq!(stream.read_at(1024, &mut c4).unwrap(), 256);
    assert_eq!(&c4[..], &data[1024..1280]);
}

#[test]
fn cancellation_aborts_read_immediately() {
    let data = synthetic_media(1024);
    let clock = Arc::new(ManualClock::new());
    let fetcher = Arc::new(MockRangeFetcher::new(data, Arc::clone(&clock)));

    let stream = HttpRangeStream::builder("https://cdn.example.com/clip.mp4", fetcher)
        .config(small_config())
        .clock(clock)
        .open()
        .unwrap();

    stream.cancel();
    let mut buf = [0u8; 64];
    let err = stream.read_at(0, &mut buf).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);

    stream.reset_cancel();
    assert_eq!(stream.read_at(0, &mut buf).unwrap(), 64);
}

#[test]
fn full_200_fallback_respects_size_ceiling_and_populates_cache() {
    let data = synthetic_media(1024);
    let clock = Arc::new(ManualClock::new());
    let fetcher = Arc::new(MockRangeFetcher::new(data.clone(), Arc::clone(&clock)));
    fetcher.behavior.lock().unwrap().force_full_200 = true;

    let stream = HttpRangeStream::builder("https://cdn.example.com/small.mp4", fetcher.clone())
        .config(small_config())
        .clock(clock.clone())
        .open()
        .unwrap();

    let mut buf = [0u8; 200];
    assert_eq!(stream.read_at(100, &mut buf).unwrap(), 200);
    assert_eq!(&buf[..], &data[100..300]);
    let count_after_first = fetcher.request_count();

    // Entire 1024B body was cached by 200 OK; reading another offset hits cache.
    let mut buf2 = [0u8; 100];
    assert_eq!(stream.read_at(800, &mut buf2).unwrap(), 100);
    assert_eq!(&buf2[..], &data[800..900]);
    assert_eq!(fetcher.request_count(), count_after_first);

    // Oversized 200 OK exceeding max_full_response_bytes is rejected.
    let mut tight = small_config();
    tight.max_full_response_bytes = 512;
    let stream_tight =
        HttpRangeStream::builder("https://cdn.example.com/small.mp4", fetcher.clone())
            .config(tight)
            .clock(clock)
            .open()
            .unwrap();
    let err = stream_tight.read_at(0, &mut buf).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn etag_mutation_mid_stream_invalidates_cache_and_fails_cleanly() {
    let data = synthetic_media(1024);
    let clock = Arc::new(ManualClock::new());
    let fetcher = Arc::new(MockRangeFetcher::new(data, Arc::clone(&clock)));

    let stream = HttpRangeStream::builder("https://cdn.example.com/clip.mp4", fetcher.clone())
        .config(small_config())
        .clock(clock)
        .open()
        .unwrap();

    let mut buf = [0u8; 128];
    assert_eq!(stream.read_at(0, &mut buf).unwrap(), 128);
    assert!(stream.cache_stats().memory_chunks >= 1);

    // Remote file mutates (new ETag).
    fetcher.behavior.lock().unwrap().etag = Some("\"sha256-clip-v2\"".into());
    let err = stream.read_at(512, &mut buf).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(stream.transport_state().is_error());
    assert_eq!(stream.cache_stats().memory_chunks, 0);
    assert_eq!(stream.cache_stats().invalidations, 1);
}

#[test]
fn cross_origin_redirect_strips_authorization_and_blocks_ssrf_redirect() {
    let data = synthetic_media(1024);
    let clock = Arc::new(ManualClock::new());
    let fetcher = Arc::new(MockRangeFetcher::new(data.clone(), Arc::clone(&clock)));
    fetcher.behavior.lock().unwrap().redirect_from_to = Some((
        "https://api.example.com/media/1".into(),
        "https://cdn.other-domain.com/blobs/1.mp4".into(),
        302,
    ));

    let stream = HttpRangeStream::builder("https://api.example.com/media/1", fetcher.clone())
        .header("Authorization", "Bearer top-secret")
        .header("X-Client", "rune-test")
        .config(small_config())
        .clock(clock.clone())
        .open()
        .unwrap();

    let mut buf = [0u8; 64];
    assert_eq!(stream.read_at(0, &mut buf).unwrap(), 64);
    assert_eq!(&buf[..], &data[0..64]);

    let cdn_req = fetcher
        .requests()
        .into_iter()
        .find(|r| r.url.host() == "cdn.other-domain.com")
        .unwrap();
    assert!(!cdn_req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization")));
    assert!(cdn_req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("x-client")));

    // SSRF redirect to metadata IP must be blocked.
    let fetcher_ssrf = Arc::new(MockRangeFetcher::new(data, Arc::clone(&clock)));
    fetcher_ssrf.behavior.lock().unwrap().redirect_from_to = Some((
        "https://api.example.com/media/2".into(),
        "http://169.254.169.254/latest/meta-data/".into(),
        302,
    ));
    let res = HttpRangeStream::builder("https://api.example.com/media/2", fetcher_ssrf)
        .config(small_config())
        .clock(clock)
        .open();
    assert!(matches!(res, Err(RemoteError::BlockedHost(_))));
}

#[test]
fn head_405_falls_back_to_bytes_0_0_probe() {
    let data = synthetic_media(1500);
    let clock = Arc::new(ManualClock::new());
    let fetcher = Arc::new(MockRangeFetcher::new(data.clone(), Arc::clone(&clock)));
    fetcher.behavior.lock().unwrap().head_status = Some(405);

    let stream = HttpRangeStream::builder("https://cdn.example.com/clip.mov", fetcher)
        .config(small_config())
        .clock(clock)
        .open()
        .unwrap();

    assert_eq!(stream.len(), 1500);
    let mut tail = [0u8; 100];
    assert_eq!(stream.read_at(1400, &mut tail).unwrap(), 100);
    assert_eq!(&tail[..], &data[1400..1500]);
}

#[test]
fn fetch_request_sets_max_body_bytes_cap_for_head_and_range_gets() {
    let data = synthetic_media(1024);
    let clock = Arc::new(ManualClock::new());
    let fetcher = Arc::new(MockRangeFetcher::new(data, Arc::clone(&clock)));

    let mut cfg = small_config();
    cfg.require_range_support = true;
    cfg.max_full_response_bytes = 8192;

    let stream = HttpRangeStream::builder("https://cdn.example.com/clip.mp4", fetcher.clone())
        .config(cfg)
        .clock(clock.clone())
        .open()
        .unwrap();

    let mut buf = [0u8; 64];
    assert_eq!(stream.read_at(0, &mut buf).unwrap(), 64);

    let reqs = fetcher.requests();
    assert_eq!(reqs[0].method, FetchMethod::Head);
    assert_eq!(reqs[0].max_body_bytes, 0);
    assert_eq!(reqs[1].method, FetchMethod::Get);
    assert_eq!(reqs[1].max_body_bytes, 256);

    // When 200 OK fallback is allowed, max_body_bytes permits up to max_full_response_bytes.
    let mut fallback_cfg = small_config();
    fallback_cfg.require_range_support = false;
    fallback_cfg.max_full_response_bytes = 8192;
    let fetcher2 = Arc::new(MockRangeFetcher::new(synthetic_media(1024), Arc::clone(&clock)));
    let stream2 = HttpRangeStream::builder("https://cdn.example.com/clip.mp4", fetcher2.clone())
        .config(fallback_cfg)
        .clock(clock)
        .open()
        .unwrap();
    assert_eq!(stream2.read_at(0, &mut buf).unwrap(), 64);
    let reqs2 = fetcher2.requests();
    assert_eq!(reqs2[0].max_body_bytes, 0);
    assert_eq!(reqs2[1].max_body_bytes, 8192);
}

struct MultiHopRedirectFetcher {
    data: Arc<[u8]>,
    hops: Vec<(String, String, u16)>,
    etag: Option<String>,
    requests: Mutex<Vec<FetchRequest>>,
}

impl MultiHopRedirectFetcher {
    fn new(data: Vec<u8>, hops: Vec<(&str, &str, u16)>, etag: Option<&str>) -> Self {
        Self {
            data: Arc::from(data),
            hops: hops.into_iter().map(|(a, b, s)| (a.into(), b.into(), s)).collect(),
            etag: etag.map(str::to_owned),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<FetchRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl RangeFetcher for MultiHopRedirectFetcher {
    fn fetch(&self, request: &FetchRequest) -> Result<FetchResponse, FetchError> {
        self.requests.lock().unwrap().push(request.clone());
        if let Some((_, to, status)) =
            self.hops.iter().find(|(from, _, _)| from == request.url.as_str())
        {
            return Ok(FetchResponse::redirect(*status, to.clone()));
        }
        match request.method {
            FetchMethod::Head => {
                let mut resp =
                    FetchResponse::head_ok(self.data.len() as u64).with_content_type("video/mp4");
                if let Some(tag) = &self.etag {
                    resp = resp.with_etag(tag.clone());
                }
                Ok(resp)
            }
            FetchMethod::Get => {
                let range = request.range.unwrap();
                let end = range.end().min(self.data.len() as u64 - 1);
                let served = ByteRange::new(range.start(), end).unwrap();
                let body = self.data[served.start() as usize..=served.end() as usize].to_vec();
                let mut resp = FetchResponse::partial(served, self.data.len() as u64, body)
                    .with_content_type("video/mp4");
                if let Some(tag) = &self.etag {
                    resp = resp.with_etag(tag.clone());
                }
                Ok(resp)
            }
        }
    }
}

#[test]
fn builder_etag_and_response_etag_reject_crlf_and_oversized_values() {
    let data = synthetic_media(1024);
    let clock = Arc::new(ManualClock::new());
    let fetcher = Arc::new(MockRangeFetcher::new(data.clone(), Arc::clone(&clock)));

    for bad_etag in [
        "\"v1\"\r\nX-Injected: pwn".to_owned(),
        "\"v1\"\r\n".to_owned(),
        "\"v1\"\0".to_owned(),
        "\"v1\"\x7f".to_owned(),
        format!("\"{}\"", "a".repeat(1025)),
    ] {
        let res = HttpRangeStream::builder("https://cdn.example.com/clip.mp4", fetcher.clone())
            .etag(bad_etag.clone())
            .config(small_config())
            .clock(clock.clone())
            .open();
        assert!(
            matches!(res, Err(RemoteError::InvalidHeader(_))),
            "expected builder.etag({bad_etag:?}) to fail with InvalidHeader"
        );
    }

    // A hostile origin returning a CRLF-injected ETag must never reflect it into If-Range.
    let hostile = Arc::new(MockRangeFetcher::new(data, Arc::clone(&clock)));
    hostile.behavior.lock().unwrap().etag = Some("\"v1\"\r\nX-Injected: pwn".into());
    let stream = HttpRangeStream::builder("https://cdn.example.com/clip.mp4", hostile.clone())
        .config(small_config())
        .clock(clock)
        .open()
        .unwrap();
    assert_eq!(stream.validators().etag, None);

    let mut buf = [0u8; 64];
    assert_eq!(stream.read_at(0, &mut buf).unwrap(), 64);
    for req in hostile.requests() {
        assert_eq!(req.if_range, None);
        assert!(!req.to_http_headers().iter().any(|(k, _)| k.eq_ignore_ascii_case("if-range")));
    }
}

#[test]
fn redirect_chain_preserves_if_range_and_pins_only_contiguous_permanent_hops() {
    let data = synthetic_media(2048);
    let clock = Arc::new(ManualClock::new());

    // 1) Cross-origin 301 -> cross-origin 302 -> 206:
    //    - Authorization is stripped on cross-origin hops while sanitized If-Range is preserved
    //      (matching Chrome / Fetch spec so RFC 9110 §13.1.5 stays active on signed CDN 302s).
    //    - Permanent pinning stops at cdn-router (the last contiguous 301), never pinning
    //      ephemeral-node (behind the 302).
    let fetcher = Arc::new(MultiHopRedirectFetcher::new(
        data.clone(),
        vec![
            (
                "https://origin.example/media.mp4",
                "https://cdn-router.example/media.mp4",
                301,
            ),
            (
                "https://cdn-router.example/media.mp4",
                "https://ephemeral-node.example/signed-token-1",
                302,
            ),
        ],
        Some("\"pinned\""),
    ));

    let mut cfg = small_config();
    cfg.probe_on_open = false;

    let stream = HttpRangeStream::builder("https://origin.example/media.mp4", fetcher.clone())
        .total_len(data.len() as u64)
        .etag("\"pinned\"")
        .header("Authorization", "Bearer top-secret")
        .config(cfg.clone())
        .clock(clock.clone())
        .open()
        .unwrap();

    let mut first = [0u8; 64];
    assert_eq!(stream.read_at(0, &mut first).unwrap(), 64);
    assert_eq!(&first[..], &data[0..64]);

    let first_reqs = fetcher.requests();
    assert_eq!(first_reqs.len(), 3);
    assert_eq!(first_reqs[0].url.as_str(), "https://origin.example/media.mp4");
    assert_eq!(first_reqs[0].if_range.as_deref(), Some("\"pinned\""));
    assert_eq!(first_reqs[1].url.as_str(), "https://cdn-router.example/media.mp4");
    assert_eq!(first_reqs[1].if_range.as_deref(), Some("\"pinned\""));
    assert!(!first_reqs[1].headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization")));
    assert_eq!(first_reqs[2].url.as_str(), "https://ephemeral-node.example/signed-token-1");
    assert_eq!(first_reqs[2].if_range.as_deref(), Some("\"pinned\""));
    assert!(!first_reqs[2].headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization")));

    // Second uncached read must start at cdn-router (pinned by 301), NOT origin and NOT
    // ephemeral-node (which was behind 302).
    let mut second = [0u8; 64];
    assert_eq!(stream.read_at(1024, &mut second).unwrap(), 64);
    assert_eq!(&second[..], &data[1024..1088]);

    let all_reqs = fetcher.requests();
    assert_eq!(all_reqs.len(), 5);
    assert_eq!(all_reqs[3].url.as_str(), "https://cdn-router.example/media.mp4");
    assert_eq!(all_reqs[4].url.as_str(), "https://ephemeral-node.example/signed-token-1");
    assert_eq!(all_reqs[4].if_range.as_deref(), Some("\"pinned\""));

    // 2) Same-origin 301 -> cross-origin 302:
    //    Authorization must remain on the pinned same-origin 301 target while still being stripped
    //    on the cross-origin 302 target, and If-Range stays intact across both hops.
    let same_origin_fetcher = Arc::new(MultiHopRedirectFetcher::new(
        data.clone(),
        vec![
            (
                "https://origin.example/v1/media.mp4",
                "https://origin.example/v2/media.mp4",
                301,
            ),
            (
                "https://origin.example/v2/media.mp4",
                "https://ephemeral-node.example/signed-token-2",
                302,
            ),
        ],
        Some("\"pinned\""),
    ));

    let stream2 =
        HttpRangeStream::builder("https://origin.example/v1/media.mp4", same_origin_fetcher.clone())
            .total_len(data.len() as u64)
            .etag("\"pinned\"")
            .header("Authorization", "Bearer origin-token")
            .config(cfg.clone())
            .clock(clock.clone())
            .open()
            .unwrap();

    assert_eq!(stream2.read_at(0, &mut first).unwrap(), 64);
    assert_eq!(stream2.read_at(1024, &mut second).unwrap(), 64);

    let reqs2 = same_origin_fetcher.requests();
    assert_eq!(reqs2.len(), 5);
    // Hop 1 (same-origin 301) kept Authorization & If-Range; Hop 2 (cross-origin 302) stripped
    // Authorization while keeping If-Range.
    assert!(reqs2[1].headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization")));
    assert_eq!(reqs2[1].if_range.as_deref(), Some("\"pinned\""));
    assert!(!reqs2[2].headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization")));
    assert_eq!(reqs2[2].if_range.as_deref(), Some("\"pinned\""));
    // Second read starts at same-origin v2 with Authorization preserved, then strips on 302.
    assert_eq!(reqs2[3].url.as_str(), "https://origin.example/v2/media.mp4");
    assert!(reqs2[3].headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization")));
    assert_eq!(reqs2[4].url.as_str(), "https://ephemeral-node.example/signed-token-2");
    assert!(!reqs2[4].headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization")));
    assert_eq!(reqs2[4].if_range.as_deref(), Some("\"pinned\""));

    // 3) 302 -> 301 must not pin anything because the leading redirect is temporary.
    let temp_first_fetcher = Arc::new(MultiHopRedirectFetcher::new(
        data.clone(),
        vec![
            (
                "https://origin.example/entry.mp4",
                "https://router.example/temp",
                302,
            ),
            (
                "https://router.example/temp",
                "https://router.example/temp/",
                301,
            ),
        ],
        Some("\"pinned\""),
    ));

    let stream3 =
        HttpRangeStream::builder("https://origin.example/entry.mp4", temp_first_fetcher.clone())
            .total_len(data.len() as u64)
            .config(cfg)
            .clock(clock)
            .open()
            .unwrap();

    assert_eq!(stream3.read_at(0, &mut first).unwrap(), 64);
    assert_eq!(stream3.read_at(1024, &mut second).unwrap(), 64);

    let reqs3 = temp_first_fetcher.requests();
    assert_eq!(reqs3.len(), 6);
    assert_eq!(reqs3[0].url.as_str(), "https://origin.example/entry.mp4");
    assert_eq!(reqs3[3].url.as_str(), "https://origin.example/entry.mp4");
}

#[test]
fn probe_reconnect_pins_contiguous_permanent_redirect_and_headers() {
    let data = synthetic_media(2048);
    let clock = Arc::new(ManualClock::new());
    let fetcher = Arc::new(MockRangeFetcher::new(data.clone(), Arc::clone(&clock)));

    let mut cfg = small_config();
    cfg.reconnect.offline_threshold = Duration::from_millis(200);
    cfg.reconnect.max_retry_window = Duration::from_secs(2);

    let stream = HttpRangeStream::builder("https://origin.example/v1/clip.mp4", fetcher.clone())
        .header("Authorization", "Bearer origin-secret")
        .header("X-Client", "rune-test")
        .config(cfg)
        .clock(clock.clone())
        .open()
        .unwrap();

    // Force an outage so the stream enters Offline.
    fetcher.behavior.lock().unwrap().outage_window_ms = Some((0, 30_000));
    let mut buf = [0u8; 64];
    let err = stream.read_at(0, &mut buf).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    assert!(stream.transport_state().is_offline());

    // Origin recovers with a permanent cross-origin 301 redirect.
    clock.advance_ms(30_000);
    fetcher.behavior.lock().unwrap().redirect_from_to = Some((
        "https://origin.example/v1/clip.mp4".into(),
        "https://cdn.example.net/v2/clip.mp4".into(),
        301,
    ));

    let before_reconnect = fetcher.request_count();
    let recovered = stream.probe_reconnect().unwrap();
    assert!(recovered.is_connected());

    // Subsequent read must start directly at the pinned 301 target with stripped credentials.
    let before_read = fetcher.request_count();
    assert_eq!(stream.read_at(512, &mut buf).unwrap(), 64);
    assert_eq!(&buf[..], &data[512..576]);

    let reqs = fetcher.requests();
    assert_eq!(reqs[before_reconnect].url.as_str(), "https://origin.example/v1/clip.mp4");
    assert_eq!(reqs[before_reconnect + 1].url.as_str(), "https://cdn.example.net/v2/clip.mp4");
    assert_eq!(reqs[before_read].url.as_str(), "https://cdn.example.net/v2/clip.mp4");
    assert!(!reqs[before_read].headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization")));
    assert!(reqs[before_read].headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("x-client")));
}
