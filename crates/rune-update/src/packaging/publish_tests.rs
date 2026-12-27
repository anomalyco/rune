use super::*;
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use crate::packaging::manifest::{ManifestBuildInput, TargetArtifactInput, build_and_sign_manifest, sha256_checksum};
use crate::transport::{HttpResponse, TransportError};

static SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct FakeStore {
    objects: BTreeMap<String, Vec<u8>>,
    order: Vec<String>,
    fail_on: Option<String>,
}

#[derive(Clone, Default)]
struct FakeHost(Arc<Mutex<FakeStore>>);

impl Transport for FakeHost {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        let key = req.url.strip_prefix("https://cdn.example.com/").unwrap_or(&req.url);
        let store = self.0.lock().unwrap();
        let Some(data) = store.objects.get(key) else {
            return Ok(HttpResponse { status: 404, headers: Vec::new(), body: Box::new(Cursor::new(Vec::new())) });
        };
        let sha = sha256_checksum(data).to_hex();
        let ranged = req.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("range"));
        if ranged && !data.is_empty() {
            return Ok(HttpResponse {
                status: 206,
                headers: vec![
                    ("Content-Range".to_owned(), format!("bytes 0-0/{}", data.len())),
                    ("x-checksum-sha256".to_owned(), sha),
                ],
                body: Box::new(Cursor::new(vec![data[0]])),
            });
        }
        Ok(HttpResponse {
            status: 200,
            headers: vec![
                ("Content-Length".to_owned(), data.len().to_string()),
                ("x-checksum-sha256".to_owned(), sha),
            ],
            body: Box::new(Cursor::new(data.clone())),
        })
    }
}

impl Uploader for FakeHost {
    fn upload(&mut self, item: &UploadItem<'_>) -> Result<(), UpdateError> {
        let bytes = std::fs::read(item.local_path).unwrap();
        let mut store = self.0.lock().unwrap();
        if store.fail_on.as_deref() == Some(item.remote_key) {
            return Err(UpdateError::io("simulated upload failure"));
        }
        store.order.push(item.remote_key.to_owned());
        store.objects.insert(item.remote_key.to_owned(), bytes);
        Ok(())
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, AtomicOrdering::Relaxed);
    let d = std::env::temp_dir().join(format!("rune-upd-pub-{tag}-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn write_release(dir: &Path, version: &str, seq: u64, file_name: &str, payload: &[u8]) -> PathBuf {
    std::fs::write(dir.join(file_name), payload).unwrap();
    let json = build_and_sign_manifest(
        &ManifestBuildInput {
            app: "demo".to_owned(),
            artifact: "desktop".to_owned(),
            channel: "stable".to_owned(),
            sequence: seq,
            version: version.to_owned(),
            rollout_percent: 100,
            required: false,
            notes: None,
            targets: vec![TargetArtifactInput {
                target_key: "darwin-arm64".to_owned(),
                url: file_name.to_owned(),
                size: payload.len() as u64,
                checksum: sha256_checksum(payload),
                patches: Vec::new(),
            }],
        },
        None,
    )
    .unwrap();
    let m = dir.join(format!("latest-{seq}.json"));
    std::fs::write(&m, json).unwrap();
    m
}

#[test]
fn uploads_artifacts_before_manifest_resumes_and_rejects_downgrade_or_clobber() {
    let dir = temp_dir("flow");
    let m1 = write_release(&dir, "1.0.0", 1, "app-1.0.0.tar.zst", b"payload-v1");
    let host = FakeHost::default();
    let mut up = host.clone();

    // Interrupt on manifest upload: artifact is uploaded, manifest stays absent.
    host.0.lock().unwrap().fail_on = Some("latest.json".to_owned());
    let req1 = PublishRequest {
        manifest_path: m1.clone(),
        manifest_url: "https://cdn.example.com/latest.json".to_owned(),
        manifest_key: "latest.json".to_owned(),
        artifacts_dir: Some(dir.clone()),
        files: Vec::new(),
        verify: VerifyMode::Size,
        dry_run: false,
    };
    assert!(publish_release(&req1, &host, &mut up).is_err());
    assert!(!host.0.lock().unwrap().objects.contains_key("latest.json"));

    // Re-run finishes cleanly, skipping the already-uploaded artifact and switching manifest last.
    host.0.lock().unwrap().fail_on = None;
    let rep = publish_release(&req1, &host, &mut up).unwrap();
    assert_eq!(rep.skipped_existing, vec!["app-1.0.0.tar.zst"]);
    assert!(rep.manifest_uploaded);
    assert_eq!(host.0.lock().unwrap().order, vec!["app-1.0.0.tar.zst", "latest.json"]);

    // Re-run of identical manifest is idempotent.
    let again = publish_release(&req1, &host, &mut up).unwrap();
    assert!(again.already_published);

    // Older version is refused even with higher sequence.
    let m_old = write_release(&dir, "0.9.0", 2, "app-0.9.0.tar.zst", b"old");
    let mut req_old = req1.clone();
    req_old.manifest_path = m_old;
    assert!(publish_release(&req_old, &host, &mut up).is_err());

    // Replacing an existing versioned artifact with different contents is refused.
    let m_clobber = write_release(&dir, "1.0.1", 2, "app-1.0.0.tar.zst", b"TAMPERED!!");
    let mut req_clobber = req1.clone();
    req_clobber.manifest_path = m_clobber;
    req_clobber.verify = VerifyMode::Sha256;
    assert!(publish_release(&req_clobber, &host, &mut up).is_err());

    drop(std::fs::remove_dir_all(&dir));
}
