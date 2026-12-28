//! Deterministic unit tests for opt-in HTTP `Range` / `If-Range` resumable payload downloads.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rune_sha::Sha256;

use crate::config::UpdaterConfig;
use crate::engine::UpdateEngine;
use crate::feed::{CheckCtx, Feed, FeedCandidate, FeedOutcome};
use crate::model::{
    BuildChannel, Checksum, DeliveryMode, InstallKind, LinuxPkgKind, Payload, PayloadFormat,
    StagePhase, TargetArch, TargetOs, TargetPlatform, UpdateError, UpdateErrorKind, UpdateOffer,
};
use crate::store::MemoryUpdateStore;
use crate::transport::{HttpRequest, HttpResponse, Transport, TransportError};
use crate::trust::{SignatureMode, TrustPolicy};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-upd-resume-{tag}-{}-{id}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

struct ScriptedBody {
    data: Vec<u8>,
    pos: usize,
    fail_after: Option<io::ErrorKind>,
}

impl Read for ScriptedBody {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos < self.data.len() {
            let n = (self.data.len() - self.pos).min(buf.len());
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            return Ok(n);
        }
        if let Some(kind) = self.fail_after.take() {
            return Err(io::Error::new(kind, "simulated disconnect"));
        }
        Ok(0)
    }
}

struct ScriptedReply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    fail_after: Option<io::ErrorKind>,
}

impl ScriptedReply {
    fn new(status: u16, headers: &[(&str, &str)], body: &[u8]) -> Self {
        Self {
            status,
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            body: body.to_vec(),
            fail_after: None,
        }
    }

    fn failing_with(mut self, kind: io::ErrorKind) -> Self {
        self.fail_after = Some(kind);
        self
    }
}

#[derive(Default)]
struct ScriptedTransport {
    replies: Mutex<VecDeque<ScriptedReply>>,
    requests: Mutex<Vec<HttpRequest>>,
}

impl ScriptedTransport {
    fn with_replies(replies: Vec<ScriptedReply>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into()),
            requests: Mutex::new(Vec::new()),
        })
    }

    #[cfg(all(feature = "tar-zst", feature = "packaging"))]
    fn push(&self, reply: ScriptedReply) {
        self.replies.lock().unwrap().push_back(reply);
    }

    fn requests(&self) -> Vec<HttpRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl Transport for ScriptedTransport {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        self.requests.lock().unwrap().push(req.clone());
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected extra HTTP request");
        Ok(HttpResponse {
            status: reply.status,
            headers: reply.headers,
            body: Box::new(ScriptedBody {
                data: reply.body,
                pos: 0,
                fail_after: reply.fail_after,
            }),
        })
    }
}

struct StaticFeed {
    outcome: Mutex<FeedOutcome>,
}

impl StaticFeed {
    fn new(outcome: FeedOutcome) -> Arc<Self> {
        Arc::new(Self {
            outcome: Mutex::new(outcome),
        })
    }

    fn set(&self, outcome: FeedOutcome) {
        *self.outcome.lock().unwrap() = outcome;
    }
}

impl Feed for StaticFeed {
    fn id(&self) -> &str {
        "static-test"
    }

    fn check(&self, _ctx: &CheckCtx<'_>) -> Result<FeedOutcome, UpdateError> {
        Ok(self.outcome.lock().unwrap().clone())
    }
}

fn header<'a>(req: &'a HttpRequest, name: &str) -> Option<&'a str> {
    req.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn sample_bytes(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| ((i.wrapping_mul(31) ^ (i >> 7)) as u8).wrapping_add(seed))
        .collect()
}

fn make_payload(url: &str, data: &[u8], format: PayloadFormat) -> Payload {
    Payload {
        format,
        url: url.to_owned(),
        size: data.len() as u64,
        checksum: Checksum::Sha256(Sha256::digest(data)),
        signature: None,
        deltas: Vec::new(),
    }
}

fn make_engine(
    updates_dir: &Path,
    resume: bool,
    feed: Arc<dyn Feed>,
    transport: Arc<dyn Transport>,
) -> UpdateEngine {
    let trust = TrustPolicy {
        signature_mode: SignatureMode::Disabled,
        enforce_monotonic_sequence: false,
        ..TrustPolicy::default()
    };
    let cfg = UpdaterConfig::new("Demo", "1.0.0")
        .with_updates_dir(updates_dir)
        .with_resume_downloads(resume)
        .with_trust(trust);
    UpdateEngine::new(cfg, feed, transport, Arc::new(MemoryUpdateStore::default()))
}

fn part_entries(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if let Some(s) = name.to_str()
                && (s.ends_with(".part") || s.ends_with(".part.meta"))
            {
                out.push(entry.path());
            }
        }
    }
    out.sort();
    out
}

fn find_single_part(dir: &Path) -> PathBuf {
    let parts: Vec<PathBuf> = part_entries(dir)
        .into_iter()
        .filter(|p| p.to_str().is_some_and(|s| s.ends_with(".part")))
        .collect();
    assert_eq!(parts.len(), 1, "expected 1 .part file, got {parts:?}");
    parts.into_iter().next().unwrap()
}

#[test]
fn resumes_interrupted_download_with_strong_etag() {
    let tmp = TempDir::new("strong-etag");
    let updates = tmp.path().join("updates");
    let dest_dir = tmp.path().join("dest");
    let data = sample_bytes(200 * 1024, 1);
    let split = 180 * 1024; // 90%
    let payload = make_payload("https://example.com/app.bin", &data, PayloadFormat::RawBinary);

    // Attempt 1 drops at 90%.
    let t1 = ScriptedTransport::with_replies(vec![
        ScriptedReply::new(200, &[("ETag", "\"v1-abc\"")], &data[..split])
            .failing_with(io::ErrorKind::ConnectionReset),
    ]);
    let e1 = make_engine(&updates, true, StaticFeed::new(FeedOutcome::UpToDate), t1);
    let err = e1
        .download_verified_payload(&payload, &dest_dir, "app.bin", |_| {})
        .expect_err("interrupted download must fail");
    assert!(matches!(err.kind(), UpdateErrorKind::Io(_)));
    assert!(!dest_dir.join("app.bin").exists());
    let part = find_single_part(&updates);
    assert_eq!(fs::metadata(&part).unwrap().len(), split as u64);

    // Attempt 2 uses a brand-new engine (simulating app restart) and resumes from 90%.
    let cr = format!("bytes {split}-{}/{}", data.len() - 1, data.len());
    let cl = (data.len() - split).to_string();
    let t2 = ScriptedTransport::with_replies(vec![ScriptedReply::new(
        206,
        &[
            ("Content-Range", &cr),
            ("Content-Length", &cl),
            ("ETag", "\"v1-abc\""),
        ],
        &data[split..],
    )]);
    let e2 = make_engine(
        &updates,
        true,
        StaticFeed::new(FeedOutcome::UpToDate),
        t2.clone(),
    );
    let mut phases = Vec::new();
    let out = e2
        .download_verified_payload(&payload, &dest_dir, "app.bin", |p| phases.push(p))
        .expect("resumed download succeeds");
    assert_eq!(fs::read(&out).unwrap(), data);
    assert!(part_entries(&updates).is_empty(), "partials must be cleaned");

    let reqs = t2.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(header(&reqs[0], "Range"), Some(format!("bytes={split}-").as_str()));
    assert_eq!(header(&reqs[0], "If-Range"), Some("\"v1-abc\""));
    assert!(phases.contains(&StagePhase::Downloading {
        downloaded: split as u64,
        total: Some(data.len() as u64),
    }));
    assert_eq!(phases.last(), Some(&StagePhase::Verifying));
}

#[test]
fn weak_etag_is_ignored_and_last_modified_is_used_for_if_range() {
    let tmp = TempDir::new("weak-etag");
    let data = sample_bytes(1024, 2);
    let split = 400;
    let payload = make_payload("https://example.com/a.bin", &data, PayloadFormat::RawBinary);
    let lm = "Wed, 21 Oct 2026 07:28:00 GMT";
    let cr = format!("bytes {split}-{}/{}", data.len() - 1, data.len());

    // Weak ETag + Last-Modified -> uses Last-Modified.
    let updates1 = tmp.path().join("u1");
    let t1 = ScriptedTransport::with_replies(vec![
        ScriptedReply::new(
            200,
            &[("ETag", "W/\"weak\""), ("Last-Modified", lm)],
            &data[..split],
        ),
        ScriptedReply::new(206, &[("Content-Range", &cr)], &data[split..]),
    ]);
    let e1 = make_engine(&updates1, true, StaticFeed::new(FeedOutcome::UpToDate), t1.clone());
    assert!(e1.download_verified_payload(&payload, &updates1, "a.bin", |_| {}).is_err());
    let out = e1
        .download_verified_payload(&payload, &updates1, "a.bin", |_| {})
        .unwrap();
    assert_eq!(fs::read(out).unwrap(), data);
    assert_eq!(header(&t1.requests()[1], "If-Range"), Some(lm));

    // Weak ETag alone -> omits If-Range, still sends Range.
    let updates2 = tmp.path().join("u2");
    let t2 = ScriptedTransport::with_replies(vec![
        ScriptedReply::new(200, &[("ETag", "W/\"weak\"")], &data[..split]),
        ScriptedReply::new(206, &[("Content-Range", &cr)], &data[split..]),
    ]);
    let e2 = make_engine(&updates2, true, StaticFeed::new(FeedOutcome::UpToDate), t2.clone());
    assert!(e2.download_verified_payload(&payload, &updates2, "a.bin", |_| {}).is_err());
    let out = e2
        .download_verified_payload(&payload, &updates2, "a.bin", |_| {})
        .unwrap();
    assert_eq!(fs::read(out).unwrap(), data);
    assert_eq!(header(&t2.requests()[1], "Range"), Some("bytes=400-"));
    assert_eq!(header(&t2.requests()[1], "If-Range"), None);
}

#[test]
fn restarts_cleanly_on_200_416_and_mismatched_content_range() {
    let tmp = TempDir::new("restarts");
    let data = sample_bytes(1000, 3);
    let split = 500;
    let payload = make_payload("https://example.com/r.bin", &data, PayloadFormat::RawBinary);

    // 200 OK (server without range support or failed If-Range) consumes the body directly.
    let u200 = tmp.path().join("u200");
    let t200 = ScriptedTransport::with_replies(vec![
        ScriptedReply::new(200, &[("ETag", "\"old\"")], &data[..split]),
        ScriptedReply::new(200, &[("ETag", "\"new\"")], &data),
    ]);
    let e200 = make_engine(&u200, true, StaticFeed::new(FeedOutcome::UpToDate), t200.clone());
    assert!(e200.download_verified_payload(&payload, &u200, "r.bin", |_| {}).is_err());
    let out = e200
        .download_verified_payload(&payload, &u200, "r.bin", |_| {})
        .unwrap();
    assert_eq!(fs::read(out).unwrap(), data);
    assert_eq!(t200.requests().len(), 2);
    assert!(part_entries(&u200).is_empty());

    // 416 and every invalid 206 discard `.part` and retry once without `Range`.
    let bad_replies: Vec<(&str, u16, Vec<(&str, &str)>)> = vec![
        ("416", 416, vec![]),
        ("missing-cr", 206, vec![]),
        ("wrong-offset", 206, vec![("Content-Range", "bytes 0-999/1000")]),
        ("wrong-total", 206, vec![("Content-Range", "bytes 500-999/1001")]),
        ("unknown-total", 206, vec![("Content-Range", "bytes 500-999/*")]),
        ("sub-range", 206, vec![("Content-Range", "bytes 500-700/1000")]),
        ("bad-cl", 206, vec![("Content-Range", "bytes 500-999/1000"), ("Content-Length", "499")]),
        ("etag-changed", 206, vec![("Content-Range", "bytes 500-999/1000"), ("ETag", "\"v2\"")]),
    ];
    for (label, status, headers) in bad_replies {
        let dir = tmp.path().join(label);
        let t = ScriptedTransport::with_replies(vec![
            ScriptedReply::new(200, &[("ETag", "\"v1\"")], &data[..split]),
            ScriptedReply::new(status, &headers, &data[split..]),
            ScriptedReply::new(200, &[("ETag", "\"v2\"")], &data),
        ]);
        let e = make_engine(&dir, true, StaticFeed::new(FeedOutcome::UpToDate), t.clone());
        assert!(e.download_verified_payload(&payload, &dir, "r.bin", |_| {}).is_err());
        let out = e
            .download_verified_payload(&payload, &dir, "r.bin", |_| {})
            .unwrap_or_else(|err| panic!("{label} should recover: {err}"));
        assert_eq!(fs::read(out).unwrap(), data, "{label}");
        let reqs = t.requests();
        assert_eq!(reqs.len(), 3, "{label}");
        assert_eq!(header(&reqs[1], "Range"), Some("bytes=500-"), "{label}");
        assert_eq!(header(&reqs[2], "Range"), None, "{label}");
        assert!(part_entries(&dir).is_empty(), "{label}");
    }
}

#[test]
fn corrupted_partial_is_discarded_and_retried_once() {
    let tmp = TempDir::new("corrupt");
    let data = sample_bytes(2048, 4);
    let split = 1024;
    let payload = make_payload("https://example.com/c.bin", &data, PayloadFormat::RawBinary);
    let cr = format!("bytes {split}-{}/{}", data.len() - 1, data.len());

    // Corrupt prefix on disk -> 206 fails SHA-256 -> discarded -> fresh 200 succeeds.
    let u1 = tmp.path().join("u1");
    let t1 = ScriptedTransport::with_replies(vec![
        ScriptedReply::new(200, &[], &data[..split]),
        ScriptedReply::new(206, &[("Content-Range", &cr)], &data[split..]),
        ScriptedReply::new(200, &[], &data),
    ]);
    let e1 = make_engine(&u1, true, StaticFeed::new(FeedOutcome::UpToDate), t1.clone());
    assert!(e1.download_verified_payload(&payload, &u1, "c.bin", |_| {}).is_err());
    let part = find_single_part(&u1);
    let mut corrupt = fs::read(&part).unwrap();
    corrupt[0] ^= 0xff;
    fs::write(&part, &corrupt).unwrap();
    let out = e1
        .download_verified_payload(&payload, &u1, "c.bin", |_| {})
        .expect("fresh retry after corrupt partial succeeds");
    assert_eq!(fs::read(out).unwrap(), data);
    assert_eq!(t1.requests().len(), 3);
    assert_eq!(header(&t1.requests()[2], "Range"), None);
    assert!(part_entries(&u1).is_empty());

    // Corrupt prefix AND corrupt fresh 200 -> fails verification, discards `.part`, no loop.
    let u2 = tmp.path().join("u2");
    let mut bad_full = data.clone();
    bad_full[100] ^= 0x01;
    let t2 = ScriptedTransport::with_replies(vec![
        ScriptedReply::new(200, &[("ETag", "\"e\"")], &data[..split]),
        ScriptedReply::new(206, &[("Content-Range", &cr)], &data[split..]),
        ScriptedReply::new(200, &[("ETag", "\"e\"")], &bad_full),
    ]);
    let e2 = make_engine(&u2, true, StaticFeed::new(FeedOutcome::UpToDate), t2.clone());
    assert!(e2.download_verified_payload(&payload, &u2, "c.bin", |_| {}).is_err());
    let part2 = find_single_part(&u2);
    fs::write(&part2, &corrupt).unwrap();
    let err = e2
        .download_verified_payload(&payload, &u2, "c.bin", |_| {})
        .expect_err("corrupt fresh retry must fail");
    assert!(matches!(err.kind(), UpdateErrorKind::Verification(_)));
    assert!(!u2.join("c.bin").exists());
    assert!(part_entries(&u2).is_empty());
    assert_eq!(t2.requests().len(), 3);

    // Over-length response (trailing byte) is rejected and `.part` is deleted.
    let u3 = tmp.path().join("u3");
    let mut over = data.clone();
    over.push(0xaa);
    let t3 = ScriptedTransport::with_replies(vec![ScriptedReply::new(200, &[], &over)]);
    let e3 = make_engine(&u3, true, StaticFeed::new(FeedOutcome::UpToDate), t3);
    let err = e3
        .download_verified_payload(&payload, &u3, "c.bin", |_| {})
        .expect_err("over-length body must fail");
    assert!(matches!(err.kind(), UpdateErrorKind::Verification(_)));
    assert!(part_entries(&u3).is_empty());
}

#[test]
fn complete_existing_part_verifies_offline_or_restarts_if_invalid() {
    let tmp = TempDir::new("complete");
    let data = sample_bytes(512, 5);
    let payload = make_payload("https://example.com/f.bin", &data, PayloadFormat::RawBinary);

    // Seed exact `.part` path via an interrupted download, then write full valid bytes.
    let u1 = tmp.path().join("u1");
    let t1 = ScriptedTransport::with_replies(vec![ScriptedReply::new(200, &[], &data[..100])]);
    let e1 = make_engine(&u1, true, StaticFeed::new(FeedOutcome::UpToDate), t1.clone());
    assert!(e1.download_verified_payload(&payload, &u1, "f.bin", |_| {}).is_err());
    let part = find_single_part(&u1);
    fs::write(&part, &data).unwrap();
    // No second reply queued: must succeed with zero additional HTTP requests.
    let out = e1
        .download_verified_payload(&payload, &u1, "f.bin", |_| {})
        .unwrap();
    assert_eq!(fs::read(out).unwrap(), data);
    assert_eq!(t1.requests().len(), 1);
    assert!(part_entries(&u1).is_empty());

    // Oversized `.part` is discarded and re-downloaded from byte 0.
    let u2 = tmp.path().join("u2");
    let t2 = ScriptedTransport::with_replies(vec![
        ScriptedReply::new(200, &[], &data[..100]),
        ScriptedReply::new(200, &[], &data),
    ]);
    let e2 = make_engine(&u2, true, StaticFeed::new(FeedOutcome::UpToDate), t2.clone());
    assert!(e2.download_verified_payload(&payload, &u2, "f.bin", |_| {}).is_err());
    let part2 = find_single_part(&u2);
    fs::write(&part2, vec![0u8; data.len() + 10]).unwrap();
    let out2 = e2
        .download_verified_payload(&payload, &u2, "f.bin", |_| {})
        .unwrap();
    assert_eq!(fs::read(out2).unwrap(), data);
    assert_eq!(header(&t2.requests()[1], "Range"), None);
}

#[test]
fn keys_by_url_and_checksum_and_prunes_stale_partials_on_check_feed() {
    let tmp = TempDir::new("prune");
    let updates = tmp.path().join("updates");
    let data_a = sample_bytes(512, 10);
    let data_b = sample_bytes(512, 20);
    let data_c = sample_bytes(512, 30);
    let pa = make_payload("https://example.com/a.bin", &data_a, PayloadFormat::RawBinary);
    let pa_other_url =
        make_payload("https://example.com/a-mirror.bin", &data_a, PayloadFormat::RawBinary);
    let pb = make_payload("https://example.com/b.bin", &data_b, PayloadFormat::TarZst);
    let pc = make_payload("https://example.com/c.zip", &data_c, PayloadFormat::Zip);

    let feed = StaticFeed::new(FeedOutcome::UpToDate);
    let t = ScriptedTransport::with_replies(vec![
        ScriptedReply::new(200, &[("ETag", "\"a\"")], &data_a[..100]),
        ScriptedReply::new(200, &[("ETag", "\"am\"")], &data_a[..100]),
        ScriptedReply::new(200, &[("ETag", "\"b\"")], &data_b[..100]),
        ScriptedReply::new(200, &[("ETag", "\"c\"")], &data_c[..100]),
    ]);
    let engine = make_engine(&updates, true, feed.clone(), t.clone());
    for p in [&pa, &pa_other_url, &pb, &pc] {
        assert!(engine.download_verified_payload(p, &updates, "out.bin", |_| {}).is_err());
    }
    // Same hash at a different URL must not reuse `pa`'s partial (no Range sent).
    assert_eq!(header(&t.requests()[1], "Range"), None);
    assert_eq!(part_entries(&updates).len(), 8); // 4 `.part` + 4 `.part.meta`

    let unrelated = updates.join("keep-me.txt");
    fs::write(&unrelated, b"keep").unwrap();

    let platform = TargetPlatform {
        os: TargetOs::Linux,
        arch: TargetArch::X86_64,
        install: InstallKind::Linux(LinuxPkgKind::Unpacked),
    };
    let cand_b = FeedCandidate {
        offer: UpdateOffer {
            version: "2.0.0".to_owned(),
            channel: BuildChannel::Stable,
            sequence: Some(2),
            notes: None,
            delivery: DeliveryMode::InAppRestart,
            payload: Some(pb),
        },
        app: "demo".to_owned(),
        artifact: "desktop".to_owned(),
        channel: "stable".to_owned(),
        target_key: "linux-x64".to_owned(),
        fallback: Some(pc),
        fallback_target_key: Some("linux-x64-zip".to_owned()),
        alternate_sha256s: Vec::new(),
        required: false,
        rollout_percent: 100,
    };
    feed.set(FeedOutcome::Available(Box::new(cand_b)));
    engine.check_feed(platform, &[]).unwrap();
    // Only `pb` and `pc` remain (2 `.part` + 2 `.part.meta`).
    assert_eq!(part_entries(&updates).len(), 4);
    assert!(unrelated.exists());

    // Once up to date, all partials are removed while unrelated files stay.
    feed.set(FeedOutcome::UpToDate);
    engine.check_feed(platform, &[]).unwrap();
    assert!(part_entries(&updates).is_empty());
    assert!(unrelated.exists());
}

#[test]
fn disabled_by_default_keeps_no_part_file() {
    let tmp = TempDir::new("disabled");
    let updates = tmp.path().join("updates");
    let dest = tmp.path().join("dest");
    let data = sample_bytes(512, 7);
    let payload = make_payload("https://example.com/d.bin", &data, PayloadFormat::RawBinary);
    assert!(!UpdaterConfig::new("Demo", "1.0.0").resume_downloads);

    let t = ScriptedTransport::with_replies(vec![
        ScriptedReply::new(200, &[("ETag", "\"d\"")], &data[..200]),
        ScriptedReply::new(200, &[("ETag", "\"d\"")], &data),
    ]);
    let engine = make_engine(&updates, false, StaticFeed::new(FeedOutcome::UpToDate), t.clone());
    assert!(engine.download_verified_payload(&payload, &dest, "d.bin", |_| {}).is_err());
    assert!(part_entries(&updates).is_empty());
    assert!(part_entries(&dest).is_empty());
    assert!(!dest.join("d.bin").exists());

    let out = engine
        .download_verified_payload(&payload, &dest, "d.bin", |_| {})
        .unwrap();
    assert_eq!(fs::read(out).unwrap(), data);
    assert_eq!(header(&t.requests()[1], "Range"), None);
}

#[cfg(all(feature = "tar-zst", feature = "packaging"))]
#[test]
fn tar_zst_archive_resumes_across_ephemeral_stage_dirs() {
    let tmp = TempDir::new("tar-zst");
    let src = tmp.path().join("src");
    fs::create_dir_all(&src).unwrap();
    let expected = sample_bytes(32 * 1024, 9);
    fs::write(src.join("hello.bin"), &expected).unwrap();

    let mut archive = Vec::new();
    let opts = crate::tar_zst::PackOptions {
        zstd_level: 1,
        ..crate::tar_zst::PackOptions::default()
    };
    crate::tar_zst::pack_dir_to_writer(&src, &mut archive, &opts).unwrap();
    let split = archive.len() * 3 / 5;
    assert!(split > 0 && split < archive.len());

    let payload = make_payload(
        "https://example.com/app.tar.zst",
        &archive,
        PayloadFormat::TarZst,
    );
    let updates = tmp.path().join("updates");
    let cr = format!("bytes {split}-{}/{}", archive.len() - 1, archive.len());
    let t = ScriptedTransport::with_replies(vec![
        ScriptedReply::new(200, &[("ETag", "\"tz1\"")], &archive[..split])
            .failing_with(io::ErrorKind::ConnectionAborted),
    ]);
    let engine = make_engine(&updates, true, StaticFeed::new(FeedOutcome::UpToDate), t.clone());

    let stage1 = tmp.path().join("stage-1").join("unpacked");
    let err = engine.stream_or_unpack_archive(
        &payload,
        &stage1,
        crate::tar_zst::Policy::default(),
        |_, _| unreachable!(),
        &|_, _, _| {},
    );
    assert!(err.is_err());
    // Simulate platform backend wiping the failed ephemeral stage directory.
    fs::remove_dir_all(tmp.path().join("stage-1")).unwrap();
    assert_eq!(fs::metadata(find_single_part(&updates)).unwrap().len(), split as u64);

    t.push(ScriptedReply::new(
        206,
        &[("Content-Range", &cr), ("ETag", "\"tz1\"")],
        &archive[split..],
    ));
    let stage2 = tmp.path().join("stage-2").join("unpacked");
    engine
        .stream_or_unpack_archive(
            &payload,
            &stage2,
            crate::tar_zst::Policy::default(),
            |_, _| unreachable!(),
            &|_, _, _| {},
        )
        .expect("resumed tar.zst unpack succeeds");
    assert_eq!(fs::read(stage2.join("hello.bin")).unwrap(), expected);
    assert!(part_entries(&updates).is_empty());
    assert_eq!(
        header(&t.requests()[1], "Range"),
        Some(format!("bytes={split}-").as_str())
    );
    assert_eq!(header(&t.requests()[1], "If-Range"), Some("\"tz1\""));
}

#[cfg(unix)]
#[test]
fn symlink_at_part_path_is_never_followed() {
    let tmp = TempDir::new("symlink");
    let updates = tmp.path().join("updates");
    let victim = tmp.path().join("victim.txt");
    fs::write(&victim, b"untouched").unwrap();
    let data = sample_bytes(512, 11);
    let payload = make_payload("https://example.com/s.bin", &data, PayloadFormat::RawBinary);

    let t = ScriptedTransport::with_replies(vec![
        ScriptedReply::new(200, &[], &data[..100]),
        ScriptedReply::new(200, &[], &data),
    ]);
    let engine = make_engine(&updates, true, StaticFeed::new(FeedOutcome::UpToDate), t.clone());
    assert!(engine.download_verified_payload(&payload, &updates, "s.bin", |_| {}).is_err());
    let part = find_single_part(&updates);
    fs::remove_file(&part).unwrap();
    std::os::unix::fs::symlink(&victim, &part).unwrap();

    let out = engine
        .download_verified_payload(&payload, &updates, "s.bin", |_| {})
        .unwrap();
    assert_eq!(fs::read(out).unwrap(), data);
    assert_eq!(fs::read(&victim).unwrap(), b"untouched");
    assert_eq!(header(&t.requests()[1], "Range"), None);
}
