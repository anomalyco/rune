//! Android credential storage backed by `AndroidKeyStore` (non-exportable AES-256-GCM key) and
//! `MODE_PRIVATE` `SharedPreferences` via `dev.rune.RuneCredentials`.
//!
//! Service-only (`read`, `write`, `delete`) and exact-account (`read_account`, `write_account`,
//! `delete_account`) calls share the same `(service, account)` namespace using deterministic,
//! injective Base64URL storage keys (`v1:<b64url(service)>:<b64url(account)>`) and length-prefixed
//! GCM AAD so ciphertext cannot be swapped across services or accounts.

use rune_core::zeroize::Zeroizing;

use super::{Credential, CredentialError};

/// Storage-key schema version prefix.
#[doc(hidden)] pub const STORAGE_KEY_VERSION: &str = "v1";
/// Domain-separation prefix for AES-GCM Additional Authenticated Data.
#[doc(hidden)] pub const AAD_DOMAIN: &[u8] = b"rune:credentials:android:aad:v1\0";
/// Maximum UTF-8 byte length for a service or account name.
#[doc(hidden)] pub const MAX_NAME_LEN: usize = 4096;
/// Maximum secret byte length stored in one Android credential entry (64 KiB).
#[doc(hidden)] pub const MAX_SECRET_LEN: usize = 64 * 1024;

const BASE64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

#[doc(hidden)] pub fn validate_service(service: &str) -> Result<(), CredentialError> {
    if service.is_empty() {
        return Err(CredentialError::Empty);
    }
    if service.contains('\0') || service.len() > MAX_NAME_LEN {
        return Err(CredentialError::Invalid);
    }
    Ok(())
}

#[doc(hidden)] pub fn validate_account(account: &str, allow_empty: bool) -> Result<(), CredentialError> {
    if !allow_empty && account.is_empty() {
        return Err(CredentialError::Empty);
    }
    if account.contains('\0') || account.len() > MAX_NAME_LEN {
        return Err(CredentialError::Invalid);
    }
    Ok(())
}

#[doc(hidden)] pub fn validate_secret(secret: &[u8]) -> Result<(), CredentialError> {
    if secret.len() > MAX_SECRET_LEN {
        return Err(CredentialError::Invalid);
    }
    Ok(())
}

/// Encodes `bytes` using unpadded RFC 4648 §5 Base64URL (`[A-Za-z0-9-_]`).
#[doc(hidden)] pub fn encode_base64url(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut chunks = bytes.chunks_exact(3);
    for chunk in &mut chunks {
        let a = chunk[0];
        let b = chunk[1];
        let c = chunk[2];
        out.push(BASE64URL_ALPHABET[(a >> 2) as usize] as char);
        out.push(BASE64URL_ALPHABET[(((a & 0x03) << 4) | (b >> 4)) as usize] as char);
        out.push(BASE64URL_ALPHABET[(((b & 0x0f) << 2) | (c >> 6)) as usize] as char);
        out.push(BASE64URL_ALPHABET[(c & 0x3f) as usize] as char);
    }
    match chunks.remainder() {
        [] => {}
        [a] => {
            out.push(BASE64URL_ALPHABET[(a >> 2) as usize] as char);
            out.push(BASE64URL_ALPHABET[((a & 0x03) << 4) as usize] as char);
        }
        [a, b] => {
            out.push(BASE64URL_ALPHABET[(a >> 2) as usize] as char);
            out.push(BASE64URL_ALPHABET[(((a & 0x03) << 4) | (b >> 4)) as usize] as char);
            out.push(BASE64URL_ALPHABET[((b & 0x0f) << 2) as usize] as char);
        }
        _ => {}
    }
    out
}

fn b64url_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

/// Strictly decodes unpadded RFC 4648 §5 Base64URL, rejecting padding, whitespace, invalid
/// characters, and non-canonical trailing bits.
#[doc(hidden)] pub fn decode_base64url(encoded: &str) -> Result<Vec<u8>, CredentialError> {
    let bytes = encoded.as_bytes();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if bytes.len() % 4 == 1 {
        return Err(CredentialError::Failed(
            "malformed credential storage key encoding".into(),
        ));
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3 + 2);
    let mut chunks = bytes.chunks_exact(4);
    for chunk in &mut chunks {
        let (Some(v0), Some(v1), Some(v2), Some(v3)) = (
            b64url_value(chunk[0]),
            b64url_value(chunk[1]),
            b64url_value(chunk[2]),
            b64url_value(chunk[3]),
        ) else {
            return Err(CredentialError::Failed(
                "malformed credential storage key encoding".into(),
            ));
        };
        out.push((v0 << 2) | (v1 >> 4));
        out.push((v1 << 4) | (v2 >> 2));
        out.push((v2 << 6) | v3);
    }
    match chunks.remainder() {
        [] => {}
        [c0, c1] => {
            let (Some(v0), Some(v1)) = (b64url_value(*c0), b64url_value(*c1)) else {
                return Err(CredentialError::Failed(
                    "malformed credential storage key encoding".into(),
                ));
            };
            if (v1 & 0x0f) != 0 {
                return Err(CredentialError::Failed(
                    "non-canonical credential storage key encoding".into(),
                ));
            }
            out.push((v0 << 2) | (v1 >> 4));
        }
        [c0, c1, c2] => {
            let (Some(v0), Some(v1), Some(v2)) =
                (b64url_value(*c0), b64url_value(*c1), b64url_value(*c2))
            else {
                return Err(CredentialError::Failed(
                    "malformed credential storage key encoding".into(),
                ));
            };
            if (v2 & 0x03) != 0 {
                return Err(CredentialError::Failed(
                    "non-canonical credential storage key encoding".into(),
                ));
            }
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
        }
        _ => {
            return Err(CredentialError::Failed(
                "malformed credential storage key encoding".into(),
            ));
        }
    }
    Ok(out)
}

/// Returns the unambiguous `SharedPreferences` key prefix (`v1:<b64url(service)>:`) matching all
/// and only entries stored for `service`.
#[doc(hidden)] pub fn service_prefix(service: &str) -> Result<String, CredentialError> {
    validate_service(service)?;
    let encoded = encode_base64url(service.as_bytes());
    let mut out = String::with_capacity(STORAGE_KEY_VERSION.len() + 2 + encoded.len());
    out.push_str(STORAGE_KEY_VERSION);
    out.push(':');
    out.push_str(&encoded);
    out.push(':');
    Ok(out)
}

/// Encodes `(service, account)` into a deterministic, injective, ASCII-only `SharedPreferences`
/// key (`v1:<b64url(service)>:<b64url(account)>`).
#[doc(hidden)] pub fn encode_storage_key(service: &str, account: &str) -> Result<String, CredentialError> {
    validate_service(service)?;
    validate_account(account, true)?;
    let svc_b64 = encode_base64url(service.as_bytes());
    let acct_b64 = encode_base64url(account.as_bytes());
    let mut out =
        String::with_capacity(STORAGE_KEY_VERSION.len() + 2 + svc_b64.len() + acct_b64.len());
    out.push_str(STORAGE_KEY_VERSION);
    out.push(':');
    out.push_str(&svc_b64);
    out.push(':');
    out.push_str(&acct_b64);
    Ok(out)
}

/// Decodes a canonical `SharedPreferences` storage key back into `(service, account)`.
#[doc(hidden)] pub fn decode_storage_key(key: &str) -> Result<(String, String), CredentialError> {
    let mut parts = key.split(':');
    let (Some(version), Some(svc_b64), Some(acct_b64), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(CredentialError::Failed(
            "malformed credential storage key".into(),
        ));
    };
    if version != STORAGE_KEY_VERSION {
        return Err(CredentialError::Failed(
            "unsupported credential storage key version".into(),
        ));
    }
    let svc_bytes = decode_base64url(svc_b64)?;
    let acct_bytes = decode_base64url(acct_b64)?;
    let service = String::from_utf8(svc_bytes).map_err(|_| {
        CredentialError::Failed("credential storage key contains invalid UTF-8 service".into())
    })?;
    let account = String::from_utf8(acct_bytes).map_err(|_| {
        CredentialError::Failed("credential storage key contains invalid UTF-8 account".into())
    })?;
    if validate_service(&service).is_err() || validate_account(&account, true).is_err() {
        return Err(CredentialError::Failed(
            "credential storage key failed name validation".into(),
        ));
    }
    Ok((service, account))
}

/// Builds domain-separated, length-prefixed AES-GCM Additional Authenticated Data binding the
/// ciphertext to the exact `(service, account)` pair.
#[doc(hidden)] pub fn build_aad(service: &str, account: &str) -> Result<Vec<u8>, CredentialError> {
    validate_service(service)?;
    validate_account(account, true)?;
    let svc_len = u32::try_from(service.len()).map_err(|_| CredentialError::Invalid)?;
    let acct_len = u32::try_from(account.len()).map_err(|_| CredentialError::Invalid)?;
    let mut aad = Vec::with_capacity(AAD_DOMAIN.len() + 8 + service.len() + account.len());
    aad.extend_from_slice(AAD_DOMAIN);
    aad.extend_from_slice(&svc_len.to_be_bytes());
    aad.extend_from_slice(service.as_bytes());
    aad.extend_from_slice(&acct_len.to_be_bytes());
    aad.extend_from_slice(account.as_bytes());
    Ok(aad)
}

/// Maps a tagged error string returned by `dev.rune.RuneCredentials` into [`CredentialError`].
#[doc(hidden)] pub fn parse_error_tag(tag: &str) -> CredentialError {
    if tag.strip_prefix("unsupported:").is_some() {
        return CredentialError::Unsupported;
    }
    if tag.strip_prefix("denied:").is_some() {
        return CredentialError::Denied;
    }
    if tag.strip_prefix("invalid:").is_some() {
        return CredentialError::Invalid;
    }
    if let Some(msg) = tag.strip_prefix("failed:") {
        return if msg.is_empty() {
            CredentialError::Failed("Android credential store failed".into())
        } else {
            CredentialError::Failed(msg.to_owned())
        };
    }
    if tag.is_empty() {
        return CredentialError::Failed("Android credential store failed".into());
    }
    CredentialError::Failed(format!("unexpected Android credential status: {tag}"))
}

/// Maps a tagged delete response (`"ok:1"`, `"ok:0"`, or error tag) from `dev.rune.RuneCredentials`.
#[doc(hidden)] pub fn parse_delete_tag(tag: &str) -> Result<bool, CredentialError> {
    match tag {
        "ok:1" => Ok(true),
        "ok:0" => Ok(false),
        other => Err(parse_error_tag(other)),
    }
}

/// Minimal seam over `dev.rune.RuneCredentials` so pure-Rust unit tests can exercise key encoding,
/// AAD binding, multi-account isolation, error propagation, and concurrency on every platform.
#[doc(hidden)] pub trait AndroidCredOps {
    fn get(
        &self,
        storage_key: &str,
        aad: &[u8],
    ) -> Result<Option<Zeroizing<Vec<u8>>>, CredentialError>;
    fn set(
        &self,
        storage_key: &str,
        aad: &[u8],
        secret: &[u8],
        replace_prefix: Option<&str>,
    ) -> Result<(), CredentialError>;
    fn delete(&self, storage_key: &str) -> Result<bool, CredentialError>;
    fn delete_prefix(&self, service_prefix: &str) -> Result<bool, CredentialError>;
    fn list(&self, service_prefix: &str) -> Result<Vec<String>, CredentialError>;
}

#[doc(hidden)] pub fn list_accounts_with<O: AndroidCredOps>(
    ops: &O,
    service: &str,
) -> Result<Vec<(String, String)>, CredentialError> {
    validate_service(service)?;
    let prefix = service_prefix(service)?;
    let keys = ops.list(&prefix)?;
    let mut entries = Vec::with_capacity(keys.len());
    for key in keys {
        let (decoded_service, account) = decode_storage_key(&key)?;
        if decoded_service != service {
            return Err(CredentialError::Failed(
                "stored credential key does not match requested service".into(),
            ));
        }
        entries.push((account, key));
    }
    rune_core::sort::small_sort_unstable_by(&mut entries, |a, b| a.0 < b.0);
    Ok(entries)
}

#[doc(hidden)] pub fn write_with<O: AndroidCredOps>(
    ops: &O,
    service: &str,
    account: &str,
    secret: &[u8],
) -> Result<(), CredentialError> {
    validate_service(service)?;
    validate_account(account, true)?;
    validate_secret(secret)?;
    let key = encode_storage_key(service, account)?;
    let aad = build_aad(service, account)?;
    let prefix = service_prefix(service)?;
    ops.set(&key, &aad, secret, Some(&prefix))
}

#[doc(hidden)] pub fn read_with<O: AndroidCredOps>(
    ops: &O,
    service: &str,
) -> Result<Option<Credential>, CredentialError> {
    let entries = list_accounts_with(ops, service)?;
    for (account, key) in entries {
        let aad = build_aad(service, &account)?;
        if let Some(secret) = ops.get(&key, &aad)? {
            return Ok(Some(Credential::from_zeroizing(account, secret)));
        }
    }
    Ok(None)
}

#[doc(hidden)] pub fn delete_with<O: AndroidCredOps>(
    ops: &O,
    service: &str,
) -> Result<bool, CredentialError> {
    validate_service(service)?;
    let prefix = service_prefix(service)?;
    ops.delete_prefix(&prefix)
}

#[doc(hidden)] pub fn write_account_with<O: AndroidCredOps>(
    ops: &O,
    service: &str,
    account: &str,
    secret: &[u8],
) -> Result<(), CredentialError> {
    validate_service(service)?;
    validate_account(account, false)?;
    validate_secret(secret)?;
    let key = encode_storage_key(service, account)?;
    let aad = build_aad(service, account)?;
    ops.set(&key, &aad, secret, None)
}

#[doc(hidden)] pub fn read_account_with<O: AndroidCredOps>(
    ops: &O,
    service: &str,
    account: &str,
) -> Result<Option<Credential>, CredentialError> {
    validate_service(service)?;
    validate_account(account, false)?;
    let key = encode_storage_key(service, account)?;
    let aad = build_aad(service, account)?;
    match ops.get(&key, &aad)? {
        Some(secret) => Ok(Some(Credential::from_zeroizing(account.to_owned(), secret))),
        None => Ok(None),
    }
}

#[doc(hidden)] pub fn delete_account_with<O: AndroidCredOps>(
    ops: &O,
    service: &str,
    account: &str,
) -> Result<bool, CredentialError> {
    validate_service(service)?;
    validate_account(account, false)?;
    let key = encode_storage_key(service, account)?;
    ops.delete(&key)
}

/// Reference encoder/validator for `RuneCredentials`'s `Base64(version || iv || ciphertext+tag)`
/// storage blob format, exercised by pure-Rust unit tests on every host platform.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub mod blob {
    use super::{CredentialError, MAX_SECRET_LEN};

    #[doc(hidden)] pub const BLOB_VERSION: u8 = 1;
    #[doc(hidden)] pub const GCM_IV_LEN: usize = 12;
    #[doc(hidden)] pub const GCM_TAG_LEN: usize = 16;
    #[doc(hidden)] pub const MIN_BLOB_LEN: usize = 1 + GCM_IV_LEN + GCM_TAG_LEN;
    #[doc(hidden)] pub const MAX_BLOB_LEN: usize = MIN_BLOB_LEN + MAX_SECRET_LEN;
    #[doc(hidden)] pub const MAX_ENCODED_BLOB_CHARS: usize = MAX_BLOB_LEN.div_ceil(3) * 4;

    const BASE64_ALPHABET: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    #[derive(Debug, PartialEq, Eq)]
    #[doc(hidden)] pub struct BlobParts<'a> {
        #[doc(hidden)] pub version: u8,
        #[doc(hidden)] pub iv: &'a [u8; GCM_IV_LEN],
        #[doc(hidden)] pub ciphertext_and_tag: &'a [u8],
    }

    #[doc(hidden)] pub fn pack_blob(
        iv: &[u8; GCM_IV_LEN],
        ciphertext_and_tag: &[u8],
    ) -> Result<Vec<u8>, CredentialError> {
        if ciphertext_and_tag.len() < GCM_TAG_LEN
            || ciphertext_and_tag.len() > MAX_SECRET_LEN + GCM_TAG_LEN
        {
            return Err(CredentialError::Invalid);
        }
        let mut out = Vec::with_capacity(1 + GCM_IV_LEN + ciphertext_and_tag.len());
        out.push(BLOB_VERSION);
        out.extend_from_slice(iv);
        out.extend_from_slice(ciphertext_and_tag);
        Ok(out)
    }

    #[doc(hidden)] pub fn parse_blob(raw: &[u8]) -> Result<BlobParts<'_>, CredentialError> {
        if raw.is_empty() {
            return Err(CredentialError::Failed(
                "stored credential blob is empty".into(),
            ));
        }
        if raw.len() < MIN_BLOB_LEN {
            return Err(CredentialError::Failed(
                "stored credential blob is truncated".into(),
            ));
        }
        if raw.len() > MAX_BLOB_LEN {
            return Err(CredentialError::Failed(
                "stored credential blob exceeds size limit".into(),
            ));
        }
        if raw[0] != BLOB_VERSION {
            return Err(CredentialError::Failed(
                "unsupported credential blob version".into(),
            ));
        }
        let iv: &[u8; GCM_IV_LEN] = <&[u8; GCM_IV_LEN]>::try_from(&raw[1..1 + GCM_IV_LEN])
            .map_err(|_| {
                CredentialError::Failed("stored credential blob has invalid IV slice".into())
            })?;
        Ok(BlobParts {
            version: raw[0],
            iv,
            ciphertext_and_tag: &raw[1 + GCM_IV_LEN..],
        })
    }

    #[doc(hidden)] pub fn encode_base64(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
        let mut chunks = bytes.chunks_exact(3);
        for chunk in &mut chunks {
            let a = chunk[0];
            let b = chunk[1];
            let c = chunk[2];
            out.push(BASE64_ALPHABET[(a >> 2) as usize] as char);
            out.push(BASE64_ALPHABET[(((a & 0x03) << 4) | (b >> 4)) as usize] as char);
            out.push(BASE64_ALPHABET[(((b & 0x0f) << 2) | (c >> 6)) as usize] as char);
            out.push(BASE64_ALPHABET[(c & 0x3f) as usize] as char);
        }
        match chunks.remainder() {
            [] => {}
            [a] => {
                out.push(BASE64_ALPHABET[(a >> 2) as usize] as char);
                out.push(BASE64_ALPHABET[((a & 0x03) << 4) as usize] as char);
                out.push('=');
                out.push('=');
            }
            [a, b] => {
                out.push(BASE64_ALPHABET[(a >> 2) as usize] as char);
                out.push(BASE64_ALPHABET[(((a & 0x03) << 4) | (b >> 4)) as usize] as char);
                out.push(BASE64_ALPHABET[((b & 0x0f) << 2) as usize] as char);
                out.push('=');
            }
            _ => {}
        }
        out
    }

    fn b64_value(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }

    #[doc(hidden)] pub fn decode_base64(encoded: &str) -> Result<Vec<u8>, CredentialError> {
        let bytes = encoded.as_bytes();
        if bytes.is_empty() {
            return Err(CredentialError::Failed(
                "stored credential blob is empty".into(),
            ));
        }
        if bytes.len() % 4 != 0 {
            return Err(CredentialError::Failed(
                "stored credential blob is malformed".into(),
            ));
        }
        let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
        let total_chunks = bytes.len() / 4;
        for (idx, chunk) in bytes.chunks_exact(4).enumerate() {
            let is_last = idx + 1 == total_chunks;
            let (Some(v0), Some(v1)) = (b64_value(chunk[0]), b64_value(chunk[1])) else {
                return Err(CredentialError::Failed(
                    "stored credential blob is malformed".into(),
                ));
            };
            if chunk[2] == b'=' {
                if !is_last || chunk[3] != b'=' || (v1 & 0x0f) != 0 {
                    return Err(CredentialError::Failed(
                        "stored credential blob is malformed".into(),
                    ));
                }
                out.push((v0 << 2) | (v1 >> 4));
            } else if chunk[3] == b'=' {
                let Some(v2) = b64_value(chunk[2]) else {
                    return Err(CredentialError::Failed(
                        "stored credential blob is malformed".into(),
                    ));
                };
                if !is_last || (v2 & 0x03) != 0 {
                    return Err(CredentialError::Failed(
                        "stored credential blob is malformed".into(),
                    ));
                }
                out.push((v0 << 2) | (v1 >> 4));
                out.push((v1 << 4) | (v2 >> 2));
            } else {
                let (Some(v2), Some(v3)) = (b64_value(chunk[2]), b64_value(chunk[3])) else {
                    return Err(CredentialError::Failed(
                        "stored credential blob is malformed".into(),
                    ));
                };
                out.push((v0 << 2) | (v1 >> 4));
                out.push((v1 << 4) | (v2 >> 2));
                out.push((v2 << 6) | v3);
            }
        }
        Ok(out)
    }

    #[doc(hidden)] pub fn encode_blob_b64(
        iv: &[u8; GCM_IV_LEN],
        ciphertext_and_tag: &[u8],
    ) -> Result<String, CredentialError> {
        let raw = pack_blob(iv, ciphertext_and_tag)?;
        Ok(encode_base64(&raw))
    }

    #[doc(hidden)] pub fn decode_blob_b64(encoded: &str) -> Result<Vec<u8>, CredentialError> {
        if encoded.is_empty() {
            return Err(CredentialError::Failed(
                "stored credential blob is empty".into(),
            ));
        }
        if encoded.len() > MAX_ENCODED_BLOB_CHARS {
            return Err(CredentialError::Failed(
                "stored credential blob exceeds size limit".into(),
            ));
        }
        let raw = decode_base64(encoded)?;
        parse_blob(&raw)?;
        Ok(raw)
    }
}

#[cfg(target_os = "android")]
#[doc(hidden)] pub mod native {
    use std::sync::OnceLock;

    use rune_core::zeroize::Zeroizing;

    use crate::credentials::{Credential, CredentialError};

    use super::{
        AndroidCredOps, delete_account_with, delete_with, read_account_with, read_with,
        write_account_with, write_with,
    };

    /// Host-provided JNI bridge operations for Android Keystore credential storage.
    #[derive(Clone, Copy)]
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub struct AndroidCredHooks {
        #[doc(hidden)] pub get: fn(&str, &[u8]) -> Result<Option<Zeroizing<Vec<u8>>>, CredentialError>,
        #[doc(hidden)] pub set: fn(&str, &[u8], &[u8], Option<&str>) -> Result<(), CredentialError>,
        #[doc(hidden)] pub delete: fn(&str) -> Result<bool, CredentialError>,
        #[doc(hidden)] pub delete_prefix: fn(&str) -> Result<bool, CredentialError>,
        #[doc(hidden)] pub list: fn(&str) -> Result<Vec<String>, CredentialError>,
    }

    static HOOKS: OnceLock<AndroidCredHooks> = OnceLock::new();

    /// Registers the Android JNI credential bridge callbacks. The first registration wins.
    #[doc(hidden)] pub fn register_hooks(hooks: AndroidCredHooks) {
        HOOKS.get_or_init(|| hooks);
    }

    fn hooks() -> Result<&'static AndroidCredHooks, CredentialError> {
        if let Some(hooks) = HOOKS.get() {
            return Ok(hooks);
        }
        rune_host::platform::target_hooks::ensure_registered();
        HOOKS.get().ok_or_else(|| {
            CredentialError::Failed("Android credential store is not registered".into())
        })
    }

    struct RealAndroidKeystore;

    impl AndroidCredOps for RealAndroidKeystore {
        fn get(
            &self,
            storage_key: &str,
            aad: &[u8],
        ) -> Result<Option<Zeroizing<Vec<u8>>>, CredentialError> {
            (hooks()?.get)(storage_key, aad)
        }

        fn set(
            &self,
            storage_key: &str,
            aad: &[u8],
            secret: &[u8],
            replace_prefix: Option<&str>,
        ) -> Result<(), CredentialError> {
            (hooks()?.set)(storage_key, aad, secret, replace_prefix)
        }

        fn delete(&self, storage_key: &str) -> Result<bool, CredentialError> {
            (hooks()?.delete)(storage_key)
        }

        fn delete_prefix(&self, service_prefix: &str) -> Result<bool, CredentialError> {
            (hooks()?.delete_prefix)(service_prefix)
        }

        fn list(&self, service_prefix: &str) -> Result<Vec<String>, CredentialError> {
            (hooks()?.list)(service_prefix)
        }
    }

    #[doc(hidden)] pub fn write(
        service: &str,
        account: &str,
        secret: &[u8],
    ) -> Result<(), CredentialError> {
        write_with(&RealAndroidKeystore, service, account, secret)
    }

    #[doc(hidden)] pub fn read(service: &str) -> Result<Option<Credential>, CredentialError> {
        read_with(&RealAndroidKeystore, service)
    }

    #[doc(hidden)] pub fn delete(service: &str) -> Result<bool, CredentialError> {
        delete_with(&RealAndroidKeystore, service)
    }

    #[doc(hidden)] pub fn write_account(
        service: &str,
        account: &str,
        secret: &[u8],
    ) -> Result<(), CredentialError> {
        write_account_with(&RealAndroidKeystore, service, account, secret)
    }

    #[doc(hidden)] pub fn read_account(
        service: &str,
        account: &str,
    ) -> Result<Option<Credential>, CredentialError> {
        read_account_with(&RealAndroidKeystore, service, account)
    }

    #[doc(hidden)] pub fn delete_account(
        service: &str,
        account: &str,
    ) -> Result<bool, CredentialError> {
        delete_account_with(&RealAndroidKeystore, service, account)
    }
}

#[cfg(target_os = "android")]
#[doc(hidden)] pub use native::{AndroidCredHooks, register_hooks};
#[cfg(target_os = "android")]
#[doc(hidden)] pub use native::{delete, delete_account, read, read_account, write, write_account};
