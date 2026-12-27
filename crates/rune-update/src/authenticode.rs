//! Windows Authenticode verification (`WinVerifyTrust` + fast startup `CryptQueryObject`).
//!
//! - [`signer`] runs full Authenticode verification via `WinVerifyTrust` (`WTD_REVOKE_NONE`),
//!   starting with `WTD_CACHE_ONLY_URL_RETRIEVAL` and retrying once without it when a cold
//!   machine has not yet cached the intermediate or root certificate.
//! - [`embedded_signer`] reads the embedded PKCS#7 signer via `CryptQueryObject` (~300 µs, no
//!   full-file PE hash on the fast path), verifies the PKCS#7 signature, requires the Code Signing
//!   EKU, and checks that its certificate is currently time-valid and chains to a Windows-trusted
//!   root (falling back to offline `WinVerifyTrust` when an expired certificate needs timestamp
//!   verification). Use [`verify_file`] / [`signer`] when full-file PE digest integrity is required.
//! - [`verify_file`] enforces [`WindowsPublisherPolicy`] (multi-CN allowlist or disabled).

use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;

use rune_win32::Win32::Foundation::HANDLE;
use rune_win32::Win32::Security::Cryptography::{
    CERT_CHAIN_CACHE_ONLY_URL_RETRIEVAL, CERT_CHAIN_CONTEXT, CERT_CHAIN_PARA, CERT_CONTEXT,
    CERT_INFO, CERT_NAME_SIMPLE_DISPLAY_TYPE, CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED,
    CERT_QUERY_FORMAT_FLAG_BINARY, CERT_QUERY_OBJECT_FILE, CERT_TRUST_CTL_IS_NOT_TIME_VALID,
    CERT_TRUST_IS_NOT_TIME_NESTED, CERT_TRUST_IS_NOT_TIME_VALID, CERT_TRUST_IS_OFFLINE_REVOCATION,
    CERT_TRUST_REVOCATION_STATUS_UNKNOWN, CERT_USAGE_MATCH, CMSG_CTRL_VERIFY_SIGNATURE,
    CMSG_SIGNER_CERT_INFO_PARAM, CTL_USAGE, CertCloseStore, CertFreeCertificateChain,
    CertFreeCertificateContext, CertGetCertificateChain, CertGetNameStringW,
    CertGetSubjectCertificateFromStore, CryptMsgClose, CryptMsgControl, CryptMsgGetParam,
    CryptQueryObject, HCERTSTORE, USAGE_MATCH_TYPE_AND,
};
use rune_win32::Win32::Security::WinTrust::{
    WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_FILE_INFO,
    WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE, WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE,
    WTD_STATEACTION_VERIFY, WTD_UI_NONE, WTHelperGetProvSignerFromChain,
    WTHelperProvDataFromStateData, WinVerifyTrust,
};

use crate::model::UpdateError;
use crate::trust::WindowsPublisherPolicy;

/// `TRUST_E_NOSIGNATURE`: the file carries no Authenticode signature.
const TRUST_E_NOSIGNATURE: i32 = 0x800B_0100_u32 as i32;
/// `CERT_E_UNTRUSTEDROOT`: root certificate is not yet in the local trust cache.
const CERT_E_UNTRUSTEDROOT: i32 = 0x800B_0109_u32 as i32;
/// `CERT_E_CHAINING`: intermediate/root chain could not be built from local cache alone.
const CERT_E_CHAINING: i32 = 0x800B_010A_u32 as i32;
/// `CERT_E_REVOCATION_FAILURE`: trust check failed against cache-only certificate data.
const CERT_E_REVOCATION_FAILURE: i32 = 0x800B_010E_u32 as i32;

fn is_cache_only_chain_error(status: i32) -> bool {
    matches!(
        status,
        CERT_E_UNTRUSTEDROOT | CERT_E_CHAINING | CERT_E_REVOCATION_FAILURE
    )
}

/// Returns `true` when `actual` satisfies `policy`.
pub fn policy_matches(actual: &str, policy: &WindowsPublisherPolicy) -> bool {
    match policy {
        WindowsPublisherPolicy::Disabled => true,
        WindowsPublisherPolicy::AnyOf(allowed) => allowed.iter().any(|cn| cn == actual),
    }
}

/// Verifies `path` with full `WinVerifyTrust` and checks the trusted signer's CN against `policy`.
pub fn verify_file(path: &Path, policy: &WindowsPublisherPolicy) -> Result<(), UpdateError> {
    let allowed = match policy {
        WindowsPublisherPolicy::Disabled => return Ok(()),
        WindowsPublisherPolicy::AnyOf(allowed) => allowed,
    };
    if allowed.is_empty() {
        return Err(UpdateError::verification(
            "WindowsPublisherPolicy::AnyOf has no trusted publisher CNs configured",
        ));
    }
    let actual = signer(path)?;
    if allowed.iter().any(|cn| cn == &actual) {
        Ok(())
    } else {
        Err(UpdateError::verification(format!(
            "{} is signed by '{actual}'; expected one of {}",
            path.display(),
            allowed.join(" or ")
        )))
    }
}

/// Fast (~300 µs) startup check verifying `path`'s embedded PKCS#7 signature, Code Signing EKU,
/// trusted root chain, and validity period (falling back to offline `WinVerifyTrust` for timestamp
/// checks on expired certificates) against `policy` without hashing the full PE image on the fast
/// path. Call [`verify_file`] when full-file PE digest verification is required.
pub fn verify_embedded_signer(
    path: &Path,
    policy: &WindowsPublisherPolicy,
) -> Result<Option<String>, UpdateError> {
    let allowed = match policy {
        WindowsPublisherPolicy::Disabled => return Ok(None),
        WindowsPublisherPolicy::AnyOf(allowed) => allowed,
    };
    if allowed.is_empty() {
        return Err(UpdateError::verification(
            "WindowsPublisherPolicy::AnyOf has no trusted publisher CNs configured",
        ));
    }
    match embedded_signer(path) {
        Some(actual) if allowed.iter().any(|cn| cn == &actual) => Ok(Some(actual)),
        Some(actual) => Err(UpdateError::verification(format!(
            "{} is signed by '{actual}'; expected one of {}",
            path.display(),
            allowed.join(" or ")
        ))),
        None => Err(UpdateError::verification(format!(
            "{} has no trusted embedded signature",
            path.display()
        ))),
    }
}

/// Returns the trusted signer CN of `path` via `WinVerifyTrust`, or a verification error explaining
/// why Windows rejected the file's signature.
pub fn signer(path: &Path) -> Result<String, UpdateError> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let (mut status, mut name) = verify_trust(&wide, WTD_CACHE_ONLY_URL_RETRIEVAL);
    // Cold machines may not yet have intermediate/root certs (e.g. Microsoft Identity Verification
    // Root for Azure Artifact Signing) cached locally; retry once without cache-only while keeping
    // `WTD_REVOKE_NONE` so offline revocation checks never stall.
    if is_cache_only_chain_error(status) {
        (status, name) = verify_trust(&wide, 0);
    }
    match status {
        0 => name.ok_or_else(|| {
            UpdateError::verification(format!("could not read signer name for {}", path.display()))
        }),
        TRUST_E_NOSIGNATURE => Err(UpdateError::verification(format!(
            "{} is not Authenticode signed",
            path.display()
        ))),
        code => Err(UpdateError::verification(format!(
            "Windows rejected signature on {} (0x{:08X})",
            path.display(),
            code as u32
        ))),
    }
}

/// Reads the subject CN of the embedded PKCS#7 signature in `path` after verifying the PKCS#7
/// signature, Code Signing EKU, trusted root chain, and validity period (falling back to offline
/// `WinVerifyTrust` when an expired certificate requires timestamp verification), without hashing
/// the full PE image on the fast path.
pub fn embedded_signer(path: &Path) -> Option<String> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    query_embedded_signer(&wide)
}

#[allow(unsafe_code)]
fn verify_trust(wide: &[u16], prov_flags: u32) -> (i32, Option<String>) {
    let mut file = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: wide.as_ptr(),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: prov_flags,
        ..Default::default()
    };
    data.Anonymous.pFile = &raw mut file;
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: `data`, `file`, and the NUL-terminated `wide` path outlive the call; `WTD_UI_NONE`
    // suppresses UI and passes a null HWND.
    let status = unsafe {
        WinVerifyTrust(
            core::ptr::null_mut(),
            &raw mut action,
            (&raw mut data).cast(),
        )
    };
    let name = (status == 0)
        .then(|| signer_name(data.hWVTStateData))
        .flatten();
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    // SAFETY: closes the verify state opened above using the same initialized structures.
    unsafe {
        WinVerifyTrust(
            core::ptr::null_mut(),
            &raw mut action,
            (&raw mut data).cast(),
        )
    };
    (status, name)
}

#[allow(unsafe_code)]
fn query_embedded_signer(wide: &[u16]) -> Option<String> {
    let (mut encoding, mut store, mut msg): (u32, HCERTSTORE, *mut core::ffi::c_void) =
        (0, core::ptr::null_mut(), core::ptr::null_mut());
    // SAFETY: `wide` is a NUL-terminated UTF-16 path outliving the call; output pointers are ours.
    let found = unsafe {
        CryptQueryObject(
            CERT_QUERY_OBJECT_FILE,
            wide.as_ptr().cast(),
            CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED,
            CERT_QUERY_FORMAT_FLAG_BINARY,
            0,
            &raw mut encoding,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            &raw mut store,
            &raw mut msg,
            core::ptr::null_mut(),
        )
    };
    if found == 0 {
        return None;
    }
    // SAFETY: `store` and `msg` were successfully opened by `CryptQueryObject` and are closed below.
    let outcome = unsafe { trusted_signer(store, msg, encoding) };
    // SAFETY: releases the message and certificate store opened by `CryptQueryObject`.
    unsafe {
        CryptMsgClose(msg);
        CertCloseStore(store, 0);
    }
    match outcome {
        EmbeddedTrust::Trusted(name) => Some(name),
        EmbeddedTrust::NeedsTimestampCheck => {
            // An expired certificate is only accepted when backed by a verified Authenticode or
            // RFC 3161 countersignature timestamp (for example, short-lived signing certs).
            let (status, name) = verify_trust(wide, WTD_CACHE_ONLY_URL_RETRIEVAL);
            if status == 0 { name } else { None }
        }
        EmbeddedTrust::Rejected => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChainDecision {
    Trusted,
    NeedsTimestampCheck,
    Rejected,
}

fn classify_chain_status(error_status: u32) -> ChainDecision {
    const IGNORED_REVOCATION: u32 =
        CERT_TRUST_REVOCATION_STATUS_UNKNOWN | CERT_TRUST_IS_OFFLINE_REVOCATION;
    const TIME_ERRORS: u32 = CERT_TRUST_IS_NOT_TIME_VALID
        | CERT_TRUST_IS_NOT_TIME_NESTED
        | CERT_TRUST_CTL_IS_NOT_TIME_VALID;
    let relevant = error_status & !IGNORED_REVOCATION;
    if relevant == 0 {
        ChainDecision::Trusted
    } else if (relevant & !TIME_ERRORS) == 0 {
        ChainDecision::NeedsTimestampCheck
    } else {
        ChainDecision::Rejected
    }
}

enum EmbeddedTrust {
    Trusted(String),
    NeedsTimestampCheck,
    Rejected,
}

/// `szOID_PKIX_KP_CODE_SIGNING` (`1.3.6.1.5.5.7.3.3`), NUL-terminated for `CTL_USAGE`.
const CODE_SIGNING_EKU_OID: [u8; 18] = *b"1.3.6.1.5.5.7.3.3\0";

#[allow(unsafe_code)]
unsafe fn trusted_signer(
    store: HCERTSTORE,
    msg: *mut core::ffi::c_void,
    encoding: u32,
) -> EmbeddedTrust {
    let mut size = 0u32;
    // SAFETY: `msg` is an open `HCRYPTMSG` handle; querying required buffer size with null output.
    if unsafe {
        CryptMsgGetParam(
            msg,
            CMSG_SIGNER_CERT_INFO_PARAM,
            0,
            core::ptr::null_mut(),
            &raw mut size,
        )
    } == 0
        || size == 0
    {
        return EmbeddedTrust::Rejected;
    }
    // 8-byte aligned words satisfy `CERT_INFO` alignment.
    let mut info = vec![0u64; (size as usize).div_ceil(8)];
    // SAFETY: `info` owns at least `size` writable bytes and `msg` is open.
    if unsafe {
        CryptMsgGetParam(
            msg,
            CMSG_SIGNER_CERT_INFO_PARAM,
            0,
            info.as_mut_ptr().cast(),
            &raw mut size,
        )
    } == 0
    {
        return EmbeddedTrust::Rejected;
    }
    // SAFETY: `store` is open and `info` contains a valid `CERT_INFO` returned by `CryptMsgGetParam`.
    let cert = unsafe {
        CertGetSubjectCertificateFromStore(store, encoding, info.as_ptr().cast::<CERT_INFO>())
    };
    if cert.is_null() {
        return EmbeddedTrust::Rejected;
    }
    // SAFETY: `cert` is non-null and returned by `CertGetSubjectCertificateFromStore`.
    let cert_info = unsafe { (*cert).pCertInfo };
    // SAFETY: `msg` is an open `HCRYPTMSG` and `cert_info` is a live `CERT_INFO` owned by `cert`
    // (freed below); `CMSG_CTRL_VERIFY_SIGNATURE` verifies the PKCS#7 signature with its key.
    let sig_valid = !cert_info.is_null()
        && unsafe {
            CryptMsgControl(
                msg,
                0,
                CMSG_CTRL_VERIFY_SIGNATURE,
                cert_info.cast_const().cast(),
            )
        } != 0;
    if !sig_valid {
        // SAFETY: `cert` was returned by `CertGetSubjectCertificateFromStore` and is freed once.
        unsafe { CertFreeCertificateContext(cert) };
        return EmbeddedTrust::Rejected;
    }
    let mut code_signing_oid = CODE_SIGNING_EKU_OID;
    let mut usage_oids = [code_signing_oid.as_mut_ptr()];
    let para = CERT_CHAIN_PARA {
        cbSize: size_of::<CERT_CHAIN_PARA>() as u32,
        RequestedUsage: CERT_USAGE_MATCH {
            dwType: USAGE_MATCH_TYPE_AND,
            Usage: CTL_USAGE {
                cUsageIdentifier: usage_oids.len() as u32,
                rgpszUsageIdentifier: usage_oids.as_mut_ptr(),
            },
        },
        ..Default::default()
    };
    let mut chain: *mut CERT_CHAIN_CONTEXT = core::ptr::null_mut();
    // SAFETY: `cert` and `store` are live; `para`, `usage_oids`, and NUL-terminated
    // `code_signing_oid` outlive the call; `chain` is freed below if non-null.
    let built = unsafe {
        CertGetCertificateChain(
            core::ptr::null_mut(),
            cert,
            core::ptr::null(),
            store,
            &raw const para,
            CERT_CHAIN_CACHE_ONLY_URL_RETRIEVAL,
            core::ptr::null(),
            &raw mut chain,
        )
    } != 0;
    let decision = if built && !chain.is_null() {
        // SAFETY: `chain` is non-null only when `CertGetCertificateChain` populated a valid context.
        classify_chain_status(unsafe { (*chain).TrustStatus.dwErrorStatus })
    } else {
        ChainDecision::Rejected
    };
    if !chain.is_null() {
        // SAFETY: `chain` was allocated by `CertGetCertificateChain` and is freed once here.
        unsafe { CertFreeCertificateChain(chain) };
    }
    let outcome = match decision {
        ChainDecision::Trusted => {
            // SAFETY: `cert` is a live certificate context owned by this function and freed below.
            match unsafe { cert_name(cert) } {
                Some(name) => EmbeddedTrust::Trusted(name),
                None => EmbeddedTrust::Rejected,
            }
        }
        ChainDecision::NeedsTimestampCheck => EmbeddedTrust::NeedsTimestampCheck,
        ChainDecision::Rejected => EmbeddedTrust::Rejected,
    };
    // SAFETY: `cert` was returned by `CertGetSubjectCertificateFromStore` and is freed once.
    unsafe { CertFreeCertificateContext(cert) };
    outcome
}

#[allow(unsafe_code)]
unsafe fn cert_name(cert: *const CERT_CONTEXT) -> Option<String> {
    let mut buf = [0u16; 512];
    // SAFETY: `cert` is a valid certificate context; `buf` is writable for `buf.len()` UTF-16 units.
    let n = unsafe {
        CertGetNameStringW(
            cert,
            CERT_NAME_SIMPLE_DISPLAY_TYPE,
            0,
            core::ptr::null(),
            buf.as_mut_ptr(),
            buf.len() as u32,
        )
    } as usize;
    (n > 1).then(|| String::from_utf16_lossy(&buf[..n - 1]))
}

#[allow(unsafe_code)]
fn signer_name(state: HANDLE) -> Option<String> {
    // SAFETY: `state` is the open `WinVerifyTrust` state handle; returned pointers borrow from
    // `state` and are read before `WTD_STATEACTION_CLOSE`.
    unsafe {
        let prov = WTHelperProvDataFromStateData(state);
        if prov.is_null() {
            return None;
        }
        let sgnr = WTHelperGetProvSignerFromChain(prov, 0, 0, 0);
        if sgnr.is_null() || (*sgnr).csCertChain == 0 || (*sgnr).pasCertChain.is_null() {
            return None;
        }
        let cert = (*(*sgnr).pasCertChain).pCert;
        if cert.is_null() {
            return None;
        }
        cert_name(cert)
    }
}

#[cfg(test)]
#[path = "authenticode_tests.rs"]
mod tests;
