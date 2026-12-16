use std::collections::BTreeMap;
use std::sync::{Barrier, Mutex};

use rune_core::zeroize::Zeroizing;

use super::android::blob::{
    BLOB_VERSION, GCM_IV_LEN, GCM_TAG_LEN, MAX_BLOB_LEN, MAX_ENCODED_BLOB_CHARS, MIN_BLOB_LEN,
    decode_base64, decode_blob_b64, encode_base64, encode_blob_b64, pack_blob, parse_blob,
};
use super::android::{
    AAD_DOMAIN, AndroidCredOps, MAX_NAME_LEN, MAX_SECRET_LEN, build_aad, decode_base64url,
    decode_storage_key, delete_account_with, delete_with, encode_base64url, encode_storage_key,
    list_accounts_with, parse_delete_tag, parse_error_tag, read_account_with, read_with,
    service_prefix, write_account_with, write_with,
};
use super::{CredentialError, Credentials};

#[test]
fn base64url_round_trips_and_rejects_malformed_inputs() {
    for sample in [
        &b""[..],
        b"a",
        b"ab",
        b"abc",
        b"abcd",
        b"com.example.api:v1/token?x=1&y=2",
        &[0x00, 0x01, 0xfe, 0xff, 0xfb, 0xef, 0xbf],
        "emoji-\u{1f511}-utf8-\u{00e9}".as_bytes(),
    ] {
        let encoded = encode_base64url(sample);
        assert!(
            encoded
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "base64url must stay strictly ASCII URL-safe without padding: {encoded}"
        );
        assert_eq!(decode_base64url(&encoded).unwrap(), sample);
    }

    assert_eq!(encode_base64url(b"svc"), "c3Zj");
    assert_eq!(encode_base64url(b"a"), "YQ");
    assert_eq!(encode_base64url(b"ab"), "YWI");

    // Invalid length (mod 4 == 1), padding '=', standard '+/' chars, whitespace, non-canonical bits.
    for bad in [
        "A",
        "AAAAA",
        "YQ==",
        "YWI=",
        "ab+d",
        "ab/d",
        "c3 Zj",
        "c3Zj\n",
        "YR",  // trailing 4 bits non-zero for 1-byte decode
        "YWJ", // trailing 2 bits non-zero for 2-byte decode
    ] {
        assert!(
            matches!(decode_base64url(bad), Err(CredentialError::Failed(_))),
            "expected decode_base64url({bad:?}) to fail"
        );
    }
}

#[test]
fn storage_key_encoding_is_injective_reversible_and_validates_inputs() {
    let pairs = [
        ("com.example.api", ""),
        ("com.example.api", "alice"),
        ("com.example.api", "Alice"),
        ("a:b", "c"),
        ("a", "b:c"),
        ("app", "user"),
        ("app2", "user"),
        ("https://api.example.com/v1?x=1", "user@example.com"),
        ("svc-\u{1f511}", "acct-\u{2603}"),
    ];

    let mut seen = BTreeMap::new();
    for (service, account) in pairs {
        let key = encode_storage_key(service, account).unwrap();
        let prefix = service_prefix(service).unwrap();
        assert!(key.starts_with(&prefix));
        assert!(key.is_ascii());
        let (dec_service, dec_account) = decode_storage_key(&key).unwrap();
        assert_eq!((dec_service.as_str(), dec_account.as_str()), (service, account));
        assert!(
            seen.insert(key, (service, account)).is_none(),
            "storage key collision for ({service:?}, {account:?})"
        );
    }

    // Service prefix for "app" must never match keys for "app2".
    let app_prefix = service_prefix("app").unwrap();
    let app2_key = encode_storage_key("app2", "user").unwrap();
    assert!(!app2_key.starts_with(&app_prefix));

    // Reject empty service, embedded NUL, and oversized names.
    assert_eq!(encode_storage_key("", "alice"), Err(CredentialError::Empty));
    assert_eq!(service_prefix(""), Err(CredentialError::Empty));
    assert_eq!(encode_storage_key("bad\0svc", "alice"), Err(CredentialError::Invalid));
    assert_eq!(encode_storage_key("svc", "bad\0acct"), Err(CredentialError::Invalid));

    let max_name = "a".repeat(MAX_NAME_LEN);
    let over_name = "a".repeat(MAX_NAME_LEN + 1);
    assert!(encode_storage_key(&max_name, &max_name).is_ok());
    assert_eq!(encode_storage_key(&over_name, "alice"), Err(CredentialError::Invalid));
    assert_eq!(encode_storage_key("svc", &over_name), Err(CredentialError::Invalid));

    // Malformed stored keys must be rejected cleanly.
    let bad_utf8_svc = format!("v1:{}:", encode_base64url(&[0xff, 0xfe]));
    let bad_utf8_acct = format!("v1:{}:{}", encode_base64url(b"svc"), encode_base64url(&[0xff]));
    let nul_svc = format!("v1:{}:", encode_base64url(b"a\0b"));
    let nul_acct = format!("v1:{}:{}", encode_base64url(b"svc"), encode_base64url(b"x\0y"));
    let over_stored = format!("v1:{}:", encode_base64url(over_name.as_bytes()));
    for malformed in [
        "",
        "v1",
        "v1:c3Zj",
        "v1:c3Zj:YWxpY2U:extra",
        "v2:c3Zj:YWxpY2U",
        "v1::YWxpY2U", // empty service
        "v1:!!!:YWxpY2U",
        "v1:c3Zj:!!!",
        bad_utf8_svc.as_str(),
        bad_utf8_acct.as_str(),
        nul_svc.as_str(),
        nul_acct.as_str(),
        over_stored.as_str(),
    ] {
        assert!(
            matches!(decode_storage_key(malformed), Err(CredentialError::Failed(_))),
            "expected decode_storage_key({malformed:?}) to fail"
        );
    }
}

#[test]
fn aad_construction_is_canonical_and_injective() {
    let aad = build_aad("svc", "me").unwrap();
    let mut expected = Vec::new();
    expected.extend_from_slice(AAD_DOMAIN);
    expected.extend_from_slice(&3u32.to_be_bytes());
    expected.extend_from_slice(b"svc");
    expected.extend_from_slice(&2u32.to_be_bytes());
    expected.extend_from_slice(b"me");
    assert_eq!(aad, expected);

    // Distinct boundary splits and casings produce distinct AAD bytes.
    assert_ne!(build_aad("ab", "c").unwrap(), build_aad("a", "bc").unwrap());
    assert_ne!(build_aad("svc", "Alice").unwrap(), build_aad("svc", "alice").unwrap());
    assert_ne!(build_aad("svc", "").unwrap(), build_aad("svc", "a").unwrap());
    assert_ne!(build_aad("a:b", "c").unwrap(), build_aad("a", "b:c").unwrap());

    assert_eq!(build_aad("", "alice"), Err(CredentialError::Empty));
    assert_eq!(build_aad("s\0", "alice"), Err(CredentialError::Invalid));
    assert_eq!(build_aad("svc", "a\0"), Err(CredentialError::Invalid));
    let over = "x".repeat(MAX_NAME_LEN + 1);
    assert_eq!(build_aad(&over, "a"), Err(CredentialError::Invalid));
    assert_eq!(build_aad("svc", &over), Err(CredentialError::Invalid));
}

#[test]
fn versioned_blob_framing_validates_bounds_versions_and_base64() {
    let iv = [0x11u8; GCM_IV_LEN];

    // Minimum valid blob: 0-byte plaintext -> 16-byte GCM tag only (29 bytes total).
    let empty_ct = [0xAAu8; GCM_TAG_LEN];
    let min_blob = pack_blob(&iv, &empty_ct).unwrap();
    assert_eq!(min_blob.len(), MIN_BLOB_LEN);
    let parsed_min = parse_blob(&min_blob).unwrap();
    assert_eq!(parsed_min.version, BLOB_VERSION);
    assert_eq!(parsed_min.iv, &iv);
    assert_eq!(parsed_min.ciphertext_and_tag, &empty_ct);

    let min_b64 = encode_blob_b64(&iv, &empty_ct).unwrap();
    assert_eq!(decode_blob_b64(&min_b64).unwrap(), min_blob);

    // Maximum valid blob: MAX_SECRET_LEN ciphertext + 16-byte GCM tag.
    let max_ct = vec![0x5Au8; MAX_SECRET_LEN + GCM_TAG_LEN];
    let max_blob = pack_blob(&iv, &max_ct).unwrap();
    assert_eq!(max_blob.len(), MAX_BLOB_LEN);
    let parsed_max = parse_blob(&max_blob).unwrap();
    assert_eq!(parsed_max.ciphertext_and_tag.len(), MAX_SECRET_LEN + GCM_TAG_LEN);
    let max_b64 = encode_blob_b64(&iv, &max_ct).unwrap();
    assert_eq!(max_b64.len(), MAX_ENCODED_BLOB_CHARS);
    assert_eq!(decode_blob_b64(&max_b64).unwrap(), max_blob);

    // pack_blob rejects missing tag and oversized ciphertext.
    assert_eq!(pack_blob(&iv, &[]), Err(CredentialError::Invalid));
    assert_eq!(pack_blob(&iv, &[0u8; GCM_TAG_LEN - 1]), Err(CredentialError::Invalid));
    assert_eq!(
        pack_blob(&iv, &vec![0u8; MAX_SECRET_LEN + GCM_TAG_LEN + 1]),
        Err(CredentialError::Invalid)
    );

    // parse_blob rejects empty, truncated, oversized, and unknown-version blobs.
    assert!(matches!(parse_blob(&[]), Err(CredentialError::Failed(_))));
    assert!(matches!(parse_blob(&[BLOB_VERSION]), Err(CredentialError::Failed(_))));
    assert!(matches!(
        parse_blob(&[BLOB_VERSION; MIN_BLOB_LEN - 1]),
        Err(CredentialError::Failed(_))
    ));
    let mut oversized = vec![BLOB_VERSION; MAX_BLOB_LEN + 1];
    oversized[0] = BLOB_VERSION;
    assert!(matches!(parse_blob(&oversized), Err(CredentialError::Failed(_))));

    for bad_ver in [0u8, 2u8, 255u8] {
        let mut wrong_ver = min_blob.clone();
        wrong_ver[0] = bad_ver;
        assert!(matches!(parse_blob(&wrong_ver), Err(CredentialError::Failed(_))));
    }

    // Strict Base64 validation rejects empty, whitespace, bad padding, non-canonical bits, oversized.
    assert!(matches!(decode_blob_b64(""), Err(CredentialError::Failed(_))));
    assert!(matches!(decode_base64(""), Err(CredentialError::Failed(_))));
    assert!(matches!(decode_base64("abc"), Err(CredentialError::Failed(_))));
    assert!(matches!(decode_base64("YQ=a"), Err(CredentialError::Failed(_))));
    assert!(matches!(decode_base64("=AAA"), Err(CredentialError::Failed(_))));
    assert!(matches!(decode_base64("YR=="), Err(CredentialError::Failed(_))));
    assert!(matches!(decode_base64("YWJ="), Err(CredentialError::Failed(_))));
    assert!(matches!(decode_base64("YQ==\n"), Err(CredentialError::Failed(_))));
    assert!(matches!(decode_base64("YQ==AAAA"), Err(CredentialError::Failed(_))));

    let with_newline = format!("{min_b64}\n");
    assert!(matches!(decode_blob_b64(&with_newline), Err(CredentialError::Failed(_))));
    let over_b64 = "A".repeat(MAX_ENCODED_BLOB_CHARS + 4);
    assert!(matches!(decode_blob_b64(&over_b64), Err(CredentialError::Failed(_))));
    let short_b64 = encode_base64(&[BLOB_VERSION; MIN_BLOB_LEN - 1]);
    assert!(matches!(decode_blob_b64(&short_b64), Err(CredentialError::Failed(_))));
}

#[test]
fn jni_status_tag_parsers_map_errors_and_delete_outcomes() {
    assert_eq!(parse_error_tag("denied:locked"), CredentialError::Denied);
    assert_eq!(parse_error_tag("denied:"), CredentialError::Denied);
    assert_eq!(parse_error_tag("invalid:too large"), CredentialError::Invalid);
    assert_eq!(
        parse_error_tag("failed:AEADBadTagException"),
        CredentialError::Failed("AEADBadTagException".into())
    );
    assert!(matches!(parse_error_tag("failed:"), CredentialError::Failed(_)));
    assert!(matches!(parse_error_tag(""), CredentialError::Failed(_)));
    assert!(matches!(parse_error_tag("mystery"), CredentialError::Failed(_)));

    assert_eq!(parse_delete_tag("ok:1"), Ok(true));
    assert_eq!(parse_delete_tag("ok:0"), Ok(false));
    assert_eq!(parse_delete_tag("denied:auth"), Err(CredentialError::Denied));
    assert_eq!(parse_delete_tag("invalid:empty"), Err(CredentialError::Invalid));
    assert_eq!(
        parse_delete_tag("failed:commit failed"),
        Err(CredentialError::Failed("commit failed".into()))
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KeyState {
    Absent,
    Active(u64),
    Invalidated,
    Locked,
}

struct FakeState {
    prefs: BTreeMap<String, String>,
    key_state: KeyState,
    next_iv_nonce: u64,
    fail_commit: bool,
    failed_commits: usize,
    rollback_commits: usize,
    keystore_touches: usize,
    decrypt_calls: usize,
}

impl Default for FakeState {
    fn default() -> Self {
        Self {
            prefs: BTreeMap::new(),
            key_state: KeyState::Absent,
            next_iv_nonce: 1,
            fail_commit: false,
            failed_commits: 0,
            rollback_commits: 0,
            keystore_touches: 0,
            decrypt_calls: 0,
        }
    }
}

impl FakeState {
    /// Models Android's `SharedPreferencesImpl.EditorImpl.commit()`: mutates the in-memory map
    /// before attempting the disk write, so a failed `commit()` leaves the in-memory map mutated
    /// unless the caller explicitly rolls back.
    fn commit_prefs(&mut self, ops: &[(String, Option<String>)]) -> bool {
        for (key, value) in ops {
            match value {
                Some(v) => {
                    self.prefs.insert(key.clone(), v.clone());
                }
                None => {
                    self.prefs.remove(key);
                }
            }
        }
        if self.fail_commit {
            self.failed_commits += 1;
            return false;
        }
        true
    }

    fn rollback_prefs(&mut self, previous: &[(String, Option<String>)]) {
        self.rollback_commits += 1;
        let _ = self.commit_prefs(previous);
    }
}

/// Pure-Rust simulation of `RuneCredentials` (`AndroidKeyStore` AES-256-GCM + `MODE_PRIVATE`
/// `SharedPreferences`) enforcing fresh 96-bit IVs, AAD binding, versioned Base64 framing,
/// authenticated tag verification, key invalidation, and atomic `commit()` failure semantics.
struct FakeAndroidKeystore {
    state: Mutex<FakeState>,
}

impl FakeAndroidKeystore {
    fn new() -> Self {
        Self {
            state: Mutex::new(FakeState::default()),
        }
    }

    fn keystream_byte(epoch: u64, iv: &[u8; GCM_IV_LEN], idx: usize) -> u8 {
        let mut h = rune_core::blake3::Hasher::new();
        h.update(b"fake-keystore-stream");
        h.update(&epoch.to_le_bytes());
        h.update(iv);
        h.update(&(idx as u64).to_le_bytes());
        h.finalize().as_bytes()[0]
    }

    fn compute_tag(epoch: u64, iv: &[u8; GCM_IV_LEN], aad: &[u8], ct: &[u8]) -> [u8; GCM_TAG_LEN] {
        let mut h = rune_core::blake3::Hasher::new();
        h.update(b"fake-keystore-gcm-tag");
        h.update(&epoch.to_le_bytes());
        h.update(iv);
        h.update(&(aad.len() as u64).to_be_bytes());
        h.update(aad);
        h.update(&(ct.len() as u64).to_be_bytes());
        h.update(ct);
        let digest = h.finalize();
        let mut tag = [0u8; GCM_TAG_LEN];
        tag.copy_from_slice(&digest.as_bytes()[..GCM_TAG_LEN]);
        tag
    }

    fn encrypt_blob(
        st: &mut FakeState,
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<String, CredentialError> {
        st.keystore_touches += 1;
        let epoch = match st.key_state {
            KeyState::Absent => {
                st.key_state = KeyState::Active(1);
                1
            }
            KeyState::Active(e) => e,
            KeyState::Invalidated => {
                return Err(CredentialError::Failed(
                    "Android Keystore key permanently invalidated".into(),
                ));
            }
            KeyState::Locked => return Err(CredentialError::Denied),
        };
        let mut iv = [0u8; GCM_IV_LEN];
        iv[4..].copy_from_slice(&st.next_iv_nonce.to_be_bytes());
        st.next_iv_nonce += 1;

        let mut ct_and_tag = Vec::with_capacity(plaintext.len() + GCM_TAG_LEN);
        for (idx, &byte) in plaintext.iter().enumerate() {
            ct_and_tag.push(byte ^ Self::keystream_byte(epoch, &iv, idx));
        }
        let tag = Self::compute_tag(epoch, &iv, aad, &ct_and_tag);
        ct_and_tag.extend_from_slice(&tag);
        encode_blob_b64(&iv, &ct_and_tag)
    }

    fn decrypt_blob(
        st: &mut FakeState,
        encoded: &str,
        aad: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, CredentialError> {
        let raw = decode_blob_b64(encoded)?;
        let parts = parse_blob(&raw)?;
        st.keystore_touches += 1;
        st.decrypt_calls += 1;
        let epoch = match st.key_state {
            KeyState::Absent => {
                return Err(CredentialError::Failed(
                    "Android Keystore key is missing for stored credential".into(),
                ));
            }
            KeyState::Active(e) => e,
            KeyState::Invalidated => {
                return Err(CredentialError::Failed(
                    "Android Keystore key permanently invalidated".into(),
                ));
            }
            KeyState::Locked => return Err(CredentialError::Denied),
        };
        let ct_len = parts.ciphertext_and_tag.len() - GCM_TAG_LEN;
        let (ct, tag) = parts.ciphertext_and_tag.split_at(ct_len);
        let expected_tag = Self::compute_tag(epoch, parts.iv, aad, ct);
        if tag != expected_tag {
            return Err(CredentialError::Failed(
                "credential authentication failed (tampered, corrupted, or key changed)".into(),
            ));
        }
        let mut plaintext = Zeroizing::new(Vec::with_capacity(ct_len));
        for (idx, &byte) in ct.iter().enumerate() {
            plaintext.push(byte ^ Self::keystream_byte(epoch, parts.iv, idx));
        }
        Ok(plaintext)
    }
}

impl AndroidCredOps for FakeAndroidKeystore {
    fn get(
        &self,
        storage_key: &str,
        aad: &[u8],
    ) -> Result<Option<Zeroizing<Vec<u8>>>, CredentialError> {
        let mut st = self.state.lock().unwrap();
        let Some(encoded) = st.prefs.get(storage_key).cloned() else {
            return Ok(None);
        };
        Self::decrypt_blob(&mut st, &encoded, aad).map(Some)
    }

    fn set(
        &self,
        storage_key: &str,
        aad: &[u8],
        secret: &[u8],
        replace_prefix: Option<&str>,
    ) -> Result<(), CredentialError> {
        let mut st = self.state.lock().unwrap();
        let encoded = Self::encrypt_blob(&mut st, aad, secret)?;
        let mut previous = vec![(storage_key.to_owned(), st.prefs.get(storage_key).cloned())];
        let mut ops = Vec::new();
        if let Some(prefix) = replace_prefix {
            let stale: Vec<(String, String)> = st
                .prefs
                .iter()
                .filter(|(k, _)| k.starts_with(prefix) && k.as_str() != storage_key)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            for (key, value) in stale {
                previous.push((key.clone(), Some(value)));
                ops.push((key, None));
            }
        }
        ops.push((storage_key.to_owned(), Some(encoded)));
        if !st.commit_prefs(&ops) {
            st.rollback_prefs(&previous);
            return Err(CredentialError::Failed(
                "failed to commit Android credential entry".into(),
            ));
        }
        Ok(())
    }

    fn delete(&self, storage_key: &str) -> Result<bool, CredentialError> {
        let mut st = self.state.lock().unwrap();
        let Some(previous_value) = st.prefs.get(storage_key).cloned() else {
            return Ok(false);
        };
        let ops = [(storage_key.to_owned(), None)];
        if !st.commit_prefs(&ops) {
            let previous = [(storage_key.to_owned(), Some(previous_value))];
            st.rollback_prefs(&previous);
            return Err(CredentialError::Failed(
                "failed to commit Android credential delete".into(),
            ));
        }
        Ok(true)
    }

    fn delete_prefix(&self, service_prefix: &str) -> Result<bool, CredentialError> {
        let mut st = self.state.lock().unwrap();
        let matching: Vec<(String, String)> = st
            .prefs
            .iter()
            .filter(|(k, _)| k.starts_with(service_prefix))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if matching.is_empty() {
            return Ok(false);
        }
        let ops: Vec<(String, Option<String>)> =
            matching.iter().map(|(k, _)| (k.clone(), None)).collect();
        if !st.commit_prefs(&ops) {
            let previous: Vec<(String, Option<String>)> =
                matching.into_iter().map(|(k, v)| (k, Some(v))).collect();
            st.rollback_prefs(&previous);
            return Err(CredentialError::Failed(
                "failed to commit Android credential delete".into(),
            ));
        }
        Ok(true)
    }

    fn list(&self, service_prefix: &str) -> Result<Vec<String>, CredentialError> {
        let st = self.state.lock().unwrap();
        Ok(st
            .prefs
            .keys()
            .filter(|k| k.starts_with(service_prefix))
            .cloned()
            .collect())
    }
}

#[test]
fn android_store_matches_memory_store_across_service_and_account_operations() {
    let android = FakeAndroidKeystore::new();
    let mem = Credentials::memory();

    // Missing reads and deletes match exactly without touching Keystore.
    assert_eq!(read_with(&android, "com.example.api"), mem.read("com.example.api"));
    assert_eq!(
        read_account_with(&android, "com.example.api", "alice"),
        mem.read_account("com.example.api", "alice")
    );
    assert_eq!(delete_with(&android, "com.example.api"), mem.delete("com.example.api"));
    assert_eq!(
        delete_account_with(&android, "com.example.api", "alice"),
        mem.delete_account("com.example.api", "alice")
    );
    assert_eq!(android.state.lock().unwrap().keystore_touches, 0);

    // Service-only write with empty account and empty secret.
    write_with(&android, "com.example.empty", "", b"").unwrap();
    mem.write("com.example.empty", "", b"").unwrap();
    assert_eq!(read_with(&android, "com.example.empty"), mem.read("com.example.empty"));

    // Multi-account writes stay isolated (including case sensitivity and sibling services).
    for (svc, acct, sec) in [
        ("com.example.api", "zoe", &b"zoe-tok"[..]),
        ("com.example.api", "alice", &b"alice-tok"[..]),
        ("com.example.api", "Alice", &b"upper-tok"[..]),
        ("com.example.other", "alice", &b"other-tok"[..]),
    ] {
        write_account_with(&android, svc, acct, sec).unwrap();
        mem.write_account(svc, acct, sec).unwrap();
    }

    // `read(service)` picks the lexicographically first decoded account, matching BTreeMap order.
    assert_eq!(read_with(&android, "com.example.api"), mem.read("com.example.api"));
    assert_eq!(
        list_accounts_with(&android, "com.example.api")
            .unwrap()
            .into_iter()
            .map(|(a, _)| a)
            .collect::<Vec<_>>(),
        vec!["Alice", "alice", "zoe"]
    );

    // Overwriting one exact account leaves siblings untouched.
    write_account_with(&android, "com.example.api", "alice", b"alice-v2").unwrap();
    mem.write_account("com.example.api", "alice", b"alice-v2").unwrap();
    for acct in ["Alice", "alice", "zoe"] {
        assert_eq!(
            read_account_with(&android, "com.example.api", acct),
            mem.read_account("com.example.api", acct)
        );
    }

    // Deleting one account leaves siblings intact and is idempotent.
    let decrypts_before_delete = android.state.lock().unwrap().decrypt_calls;
    assert_eq!(
        delete_account_with(&android, "com.example.api", "alice"),
        mem.delete_account("com.example.api", "alice")
    );
    assert_eq!(
        delete_account_with(&android, "com.example.api", "alice"),
        mem.delete_account("com.example.api", "alice")
    );
    assert_eq!(android.state.lock().unwrap().decrypt_calls, decrypts_before_delete);
    assert_eq!(
        read_account_with(&android, "com.example.api", "Alice"),
        mem.read_account("com.example.api", "Alice")
    );
    assert_eq!(
        read_account_with(&android, "com.example.api", "zoe"),
        mem.read_account("com.example.api", "zoe")
    );

    // Service-only `write` atomically replaces all remaining accounts for that service only.
    write_with(&android, "com.example.api", "solo", b"only-secret").unwrap();
    mem.write("com.example.api", "solo", b"only-secret").unwrap();
    assert_eq!(read_with(&android, "com.example.api"), mem.read("com.example.api"));
    assert_eq!(read_account_with(&android, "com.example.api", "Alice"), Ok(None));
    assert_eq!(read_account_with(&android, "com.example.api", "zoe"), Ok(None));
    assert_eq!(
        read_account_with(&android, "com.example.other", "alice"),
        mem.read_account("com.example.other", "alice")
    );

    // Service-only `delete` removes the service without touching other services or decrypting.
    let decrypts_before_svc_delete = android.state.lock().unwrap().decrypt_calls;
    assert_eq!(delete_with(&android, "com.example.api"), mem.delete("com.example.api"));
    assert_eq!(delete_with(&android, "com.example.api"), mem.delete("com.example.api"));
    assert_eq!(android.state.lock().unwrap().decrypt_calls, decrypts_before_svc_delete);
    assert_eq!(
        read_account_with(&android, "com.example.other", "alice"),
        mem.read_account("com.example.other", "alice")
    );

    // Debug output redacts the secret.
    let found = read_account_with(&android, "com.example.other", "alice").unwrap().unwrap();
    let dbg = format!("{found:?}");
    assert!(dbg.contains("<redacted>"));
    assert!(!dbg.contains("other-tok"));
}

#[test]
fn fresh_iv_per_write_and_aad_prevents_cross_account_ciphertext_swap() {
    let android = FakeAndroidKeystore::new();
    let key_a = encode_storage_key("com.example.api", "alice").unwrap();
    let key_b = encode_storage_key("com.example.api", "bob").unwrap();

    write_account_with(&android, "com.example.api", "alice", b"identical-secret").unwrap();
    let blob_first = android.state.lock().unwrap().prefs.get(&key_a).unwrap().clone();

    write_account_with(&android, "com.example.api", "alice", b"identical-secret").unwrap();
    let blob_second = android.state.lock().unwrap().prefs.get(&key_a).unwrap().clone();

    // Every write must use a fresh 96-bit IV, producing distinct encoded blobs.
    assert_ne!(blob_first, blob_second);
    let raw_first = decode_blob_b64(&blob_first).unwrap();
    let raw_second = decode_blob_b64(&blob_second).unwrap();
    assert_ne!(parse_blob(&raw_first).unwrap().iv, parse_blob(&raw_second).unwrap().iv);

    // Copy Alice's ciphertext under Bob's storage key: AAD mismatch must fail authentication.
    android.state.lock().unwrap().prefs.insert(key_b, blob_second);
    let swapped = read_account_with(&android, "com.example.api", "bob");
    assert!(
        matches!(swapped, Err(CredentialError::Failed(ref msg)) if msg.contains("authentication failed")),
        "expected cross-account ciphertext swap to fail AEAD authentication, got {swapped:?}"
    );
}

#[test]
fn tampered_blobs_invalidated_keys_and_failed_writes_fail_cleanly() {
    let android = FakeAndroidKeystore::new();
    let key = encode_storage_key("com.example.api", "alice").unwrap();
    write_account_with(&android, "com.example.api", "alice", b"original-secret").unwrap();

    // Oversized secret is rejected before touching storage; existing credential stays intact.
    let huge = vec![b'x'; MAX_SECRET_LEN + 1];
    assert_eq!(
        write_account_with(&android, "com.example.api", "alice", &huge),
        Err(CredentialError::Invalid)
    );
    assert_eq!(
        read_account_with(&android, "com.example.api", "alice").unwrap().unwrap().secret(),
        b"original-secret"
    );

    // Failed commit leaves existing credential intact.
    android.state.lock().unwrap().fail_commit = true;
    assert!(matches!(
        write_account_with(&android, "com.example.api", "alice", b"new-secret"),
        Err(CredentialError::Failed(_))
    ));
    android.state.lock().unwrap().fail_commit = false;
    assert_eq!(
        read_account_with(&android, "com.example.api", "alice").unwrap().unwrap().secret(),
        b"original-secret"
    );

    // Locked Keystore reports `CredentialError::Denied`.
    android.state.lock().unwrap().key_state = KeyState::Locked;
    assert_eq!(
        read_account_with(&android, "com.example.api", "alice"),
        Err(CredentialError::Denied)
    );
    assert_eq!(
        write_account_with(&android, "com.example.api", "alice", b"blocked"),
        Err(CredentialError::Denied)
    );

    // Permanently invalidated key reports structured `Failed` on read/write, never `Ok(None)`.
    android.state.lock().unwrap().key_state = KeyState::Invalidated;
    assert!(matches!(
        read_account_with(&android, "com.example.api", "alice"),
        Err(CredentialError::Failed(ref msg)) if msg.contains("invalidated")
    ));
    assert!(matches!(
        write_account_with(&android, "com.example.api", "alice", b"blocked"),
        Err(CredentialError::Failed(ref msg)) if msg.contains("invalidated")
    ));

    // Restored blob with missing Keystore key reports structured `Failed`, not `Ok(None)`.
    android.state.lock().unwrap().key_state = KeyState::Absent;
    assert!(matches!(
        read_account_with(&android, "com.example.api", "alice"),
        Err(CredentialError::Failed(ref msg)) if msg.contains("missing")
    ));

    // Delete still succeeds even when Keystore key is absent or invalidated.
    assert_eq!(delete_account_with(&android, "com.example.api", "alice"), Ok(true));
    assert_eq!(read_account_with(&android, "com.example.api", "alice"), Ok(None));

    // Tampered ciphertext byte fails AEAD authentication cleanly.
    write_account_with(&android, "com.example.api", "alice", b"tamper-test").unwrap();
    let stored = android.state.lock().unwrap().prefs.get(&key).unwrap().clone();
    let mut raw = decode_blob_b64(&stored).unwrap();
    let last = raw.len() - 1;
    raw[last] ^= 0x01;
    android.state.lock().unwrap().prefs.insert(key.clone(), encode_base64(&raw));
    assert!(matches!(
        read_account_with(&android, "com.example.api", "alice"),
        Err(CredentialError::Failed(ref msg)) if msg.contains("authentication failed")
    ));

    // Malformed stored key under a service prefix surfaces as a structured error.
    let bad_key = format!("{}!!!", service_prefix("com.example.bad").unwrap());
    android.state.lock().unwrap().prefs.insert(bad_key, stored);
    assert!(matches!(
        read_with(&android, "com.example.bad"),
        Err(CredentialError::Failed(_))
    ));
}

#[test]
fn android_concurrent_deletes_report_true_exactly_once() {
    const THREADS: usize = 8;
    let android = FakeAndroidKeystore::new();
    write_account_with(&android, "com.example.race", "alice", b"a").unwrap();
    write_account_with(&android, "com.example.race", "bob", b"b").unwrap();
    let barrier = Barrier::new(THREADS);

    let (removed, absent) = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                let store = &android;
                let b = &barrier;
                scope.spawn(move || {
                    b.wait();
                    delete_with(store, "com.example.race")
                })
            })
            .collect();
        let (mut r, mut a) = (0, 0);
        for handle in handles {
            match handle.join() {
                Ok(Ok(true)) => r += 1,
                Ok(Ok(false)) => a += 1,
                other => panic!("unexpected concurrent delete result: {other:?}"),
            }
        }
        (r, a)
    });

    assert_eq!((removed, absent), (1, THREADS - 1));
    assert_eq!(read_with(&android, "com.example.race"), Ok(None));
}

#[test]
fn failed_commit_rolls_back_in_memory_prefs_for_set_and_delete() {
    let android = FakeAndroidKeystore::new();
    write_account_with(&android, "com.example.api", "alice", b"alice-v1").unwrap();
    write_account_with(&android, "com.example.api", "bob", b"bob-v1").unwrap();

    let key_alice = encode_storage_key("com.example.api", "alice").unwrap();
    let key_bob = encode_storage_key("com.example.api", "bob").unwrap();
    let blob_alice_before = android.state.lock().unwrap().prefs.get(&key_alice).unwrap().clone();
    let blob_bob_before = android.state.lock().unwrap().prefs.get(&key_bob).unwrap().clone();

    android.state.lock().unwrap().fail_commit = true;

    // Overwriting an existing credential rolls back the mutated in-memory map on commit failure.
    assert!(matches!(
        write_account_with(&android, "com.example.api", "alice", b"alice-v2"),
        Err(CredentialError::Failed(_))
    ));
    assert_eq!(
        android.state.lock().unwrap().prefs.get(&key_alice).map(String::as_str),
        Some(blob_alice_before.as_str())
    );
    assert_eq!(
        read_account_with(&android, "com.example.api", "alice").unwrap().unwrap().secret(),
        b"alice-v1"
    );

    // Inserting a new credential removes the uncommitted key on commit failure.
    assert!(matches!(
        write_account_with(&android, "com.example.api", "charlie", b"charlie-v1"),
        Err(CredentialError::Failed(_))
    ));
    assert_eq!(read_account_with(&android, "com.example.api", "charlie"), Ok(None));

    // Service-wide replace (`write_with`) restores removed siblings and drops the new entry.
    assert!(matches!(
        write_with(&android, "com.example.api", "solo", b"solo-v1"),
        Err(CredentialError::Failed(_))
    ));
    assert_eq!(read_account_with(&android, "com.example.api", "solo"), Ok(None));
    assert_eq!(
        android.state.lock().unwrap().prefs.get(&key_alice).map(String::as_str),
        Some(blob_alice_before.as_str())
    );
    assert_eq!(
        android.state.lock().unwrap().prefs.get(&key_bob).map(String::as_str),
        Some(blob_bob_before.as_str())
    );

    // Deleting a single credential restores it in memory when commit fails.
    assert!(matches!(
        delete_account_with(&android, "com.example.api", "alice"),
        Err(CredentialError::Failed(_))
    ));
    assert_eq!(
        read_account_with(&android, "com.example.api", "alice").unwrap().unwrap().secret(),
        b"alice-v1"
    );

    // Deleting all credentials under a service restores every entry when commit fails.
    assert!(matches!(
        delete_with(&android, "com.example.api"),
        Err(CredentialError::Failed(_))
    ));
    assert_eq!(
        read_account_with(&android, "com.example.api", "alice").unwrap().unwrap().secret(),
        b"alice-v1"
    );
    assert_eq!(
        read_account_with(&android, "com.example.api", "bob").unwrap().unwrap().secret(),
        b"bob-v1"
    );

    {
        let mut st = android.state.lock().unwrap();
        assert_eq!(st.rollback_commits, 5);
        // Each failed operation triggers one failed forward commit and one rollback commit.
        assert_eq!(st.failed_commits, 10);
        st.fail_commit = false;
    }

    // After storage recovers, original credentials remain readable and intact.
    assert_eq!(
        read_account_with(&android, "com.example.api", "alice").unwrap().unwrap().secret(),
        b"alice-v1"
    );
    assert_eq!(
        read_account_with(&android, "com.example.api", "bob").unwrap().unwrap().secret(),
        b"bob-v1"
    );
}
