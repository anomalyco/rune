//! Strict `SecStaticCode` (`Security.framework`) and Gatekeeper (`spctl`) verification for
//! unpacked `.app` bundles residing inside the helper's root-owned `0700` staging directory.
//!
//! Uses only public `Security.framework` and `CoreFoundation.framework` C APIs (no `AppKit`, no
//! `Foundation`, no `CoreServices`, no shell, and no `PlistBuddy`).

#![allow(unsafe_code)]

use std::ffi::{c_char, c_void};
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::ptr::{self, NonNull};
use std::time::Duration;

use rune_update::privileged::HelperError;

use crate::paths::monotonic_now_ns;

/// Abstraction over macOS code-signature and Gatekeeper verification so unit tests can exercise
/// the full `prepare -> swap -> commit/rollback` pipeline without a Developer ID certificate.
///
/// Production [`crate::run_daemon`] always uses [`LiveBundleVerifier`].
pub trait BundleVerifier: Send + Sync {
    fn verify_bundle(
        &self,
        app: &Path,
        expected_bundle_id: &str,
        allowed_teams: &[String],
        requirement: &str,
        require_gatekeeper: bool,
    ) -> Result<(), HelperError>;
}

/// Production verifier backed by `SecStaticCodeCheckValidity`, `SecCodeCopySigningInformation`,
/// and `/usr/sbin/spctl --assess --type execute`.
#[derive(Clone, Copy, Debug, Default)]
pub struct LiveBundleVerifier;

const ERR_SEC_SUCCESS: i32 = 0;
const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

// `<Security/SecStaticCode.h>` public `SecCSFlags`.
const K_SEC_CS_DEFAULT_FLAGS: u32 = 0;
const K_SEC_CS_CHECK_ALL_ARCHITECTURES: u32 = 1 << 0;
const K_SEC_CS_CHECK_NESTED_CODE: u32 = 1 << 3;
const K_SEC_CS_STRICT_VALIDATE: u32 = 1 << 4;
const K_SEC_CS_CHECK_GATEKEEPER_ARCHITECTURES: u32 = (1 << 6) | K_SEC_CS_CHECK_ALL_ARCHITECTURES;
const K_SEC_CS_RESTRICT_SYMLINKS: u32 = 1 << 7;
const K_SEC_CS_RESTRICT_TO_APP_LIKE: u32 = 1 << 8;

// `<Security/SecCode.h>` public `SecCSFlags`.
const K_SEC_CS_SIGNING_INFORMATION: u32 = 1 << 1;

const SPCTL_TIMEOUT: Duration = Duration::from_secs(60);

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
    fn CFGetTypeID(cf: *const c_void) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFURLCreateFromFileSystemRepresentation(
        allocator: *const c_void,
        buffer: *const u8,
        buf_len: isize,
        is_directory: u8,
    ) -> *const c_void;
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external_representation: u8,
    ) -> *const c_void;
    fn CFStringGetLength(the_string: *const c_void) -> isize;
    fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
    fn CFStringGetCString(
        the_string: *const c_void,
        buffer: *mut c_char,
        buffer_size: isize,
        encoding: u32,
    ) -> u8;
    fn CFDictionaryGetValue(the_dict: *const c_void, key: *const c_void) -> *const c_void;
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecCodeInfoIdentifier: *const c_void;
    static kSecCodeInfoTeamIdentifier: *const c_void;

    fn SecStaticCodeCreateWithPath(
        path: *const c_void,
        flags: u32,
        static_code: *mut *const c_void,
    ) -> i32;
    fn SecRequirementCreateWithString(
        text: *const c_void,
        flags: u32,
        requirement: *mut *const c_void,
    ) -> i32;
    fn SecStaticCodeCheckValidity(
        static_code: *const c_void,
        flags: u32,
        requirement: *const c_void,
    ) -> i32;
    fn SecCodeCopySigningInformation(
        code: *const c_void,
        flags: u32,
        information: *mut *const c_void,
    ) -> i32;
}

struct CfRef(NonNull<c_void>);

impl CfRef {
    fn from_owned(raw: *const c_void) -> Option<Self> {
        NonNull::new(raw.cast_mut()).map(Self)
    }

    fn as_ptr(&self) -> *const c_void {
        self.0.as_ptr().cast_const()
    }
}

impl Drop for CfRef {
    fn drop(&mut self) {
        // SAFETY: `self.0` holds one owned CoreFoundation retain count.
        unsafe { CFRelease(self.0.as_ptr().cast_const()) };
    }
}

fn cf_dict_get_string(dict: &CfRef, key: *const c_void) -> Option<String> {
    // SAFETY: `dict` is a live `CFDictionaryRef` and `key` is a static `Security.framework` key.
    let val = unsafe { CFDictionaryGetValue(dict.as_ptr(), key) };
    if val.is_null() {
        return None;
    }
    // SAFETY: `val` is a non-null borrowed `CFTypeRef`.
    if unsafe { CFGetTypeID(val) != CFStringGetTypeID() } {
        return None;
    }
    // SAFETY: `val` was verified to be a `CFStringRef`.
    let len = unsafe { CFStringGetLength(val) };
    if !(0..=4096).contains(&len) {
        return None;
    }
    // SAFETY: `len` is bounded and non-negative.
    let max_bytes = unsafe { CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) };
    if max_bytes < 0 {
        return None;
    }
    let cap = (max_bytes as usize).saturating_add(1);
    let mut buf = vec![0u8; cap];
    // SAFETY: `buf` is writable for `cap` bytes and `val` is a live `CFStringRef`.
    let ok = unsafe {
        CFStringGetCString(
            val,
            buf.as_mut_ptr().cast::<c_char>(),
            cap as isize,
            K_CF_STRING_ENCODING_UTF8,
        )
    };
    if ok == 0 {
        return None;
    }
    let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    std::str::from_utf8(&buf[..nul]).ok().map(str::to_owned)
}

/// Validates that `requirement` compiles cleanly via `SecRequirementCreateWithString`.
pub fn compile_sec_requirement(requirement: &str) -> Result<(), HelperError> {
    let _req = create_requirement(requirement)?;
    Ok(())
}

fn create_requirement(requirement: &str) -> Result<CfRef, HelperError> {
    let bytes = requirement.as_bytes();
    let len = isize::try_from(bytes.len())
        .map_err(|_| HelperError::verification("requirement string is too long"))?;
    // SAFETY: `bytes` is valid UTF-8 of `len` bytes.
    let cf_str = CfRef::from_owned(unsafe {
        CFStringCreateWithBytes(ptr::null(), bytes.as_ptr(), len, K_CF_STRING_ENCODING_UTF8, 0)
    })
    .ok_or_else(|| HelperError::internal("CFStringCreateWithBytes returned null"))?;
    let mut raw_req: *const c_void = ptr::null();
    // SAFETY: `cf_str` is a live `CFStringRef`; `raw_req` receives a `+1` `SecRequirementRef`.
    let status = unsafe {
        SecRequirementCreateWithString(cf_str.as_ptr(), K_SEC_CS_DEFAULT_FLAGS, &raw mut raw_req)
    };
    let req = CfRef::from_owned(raw_req);
    if status != ERR_SEC_SUCCESS {
        return Err(HelperError::verification(format!(
            "SecRequirementCreateWithString failed (OSStatus {status})"
        )));
    }
    req.ok_or_else(|| HelperError::verification("SecRequirementCreateWithString returned null"))
}

fn run_spctl_assess(app: &Path) -> Result<(), HelperError> {
    if !app.is_absolute() {
        return Err(HelperError::verification("spctl path must be absolute"));
    }
    let mut child = Command::new("/usr/sbin/spctl")
        .env_clear()
        .current_dir("/")
        .args(["--assess", "--type", "execute"])
        .arg(app)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| HelperError::verification(format!("failed to spawn /usr/sbin/spctl: {e}")))?;

    let deadline = monotonic_now_ns()
        .saturating_add(u64::try_from(SPCTL_TIMEOUT.as_nanos()).unwrap_or(u64::MAX));
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                return Err(HelperError::verification(format!(
                    "Gatekeeper (spctl) rejected staged bundle (status {status})"
                )));
            }
            Ok(None) => {
                if monotonic_now_ns() >= deadline {
                    child.kill().ok();
                    child.wait().ok();
                    return Err(HelperError::timeout("Gatekeeper (spctl) assessment timed out"));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                child.kill().ok();
                child.wait().ok();
                return Err(HelperError::verification(format!("waiting on spctl: {e}")));
            }
        }
    }
}

impl BundleVerifier for LiveBundleVerifier {
    fn verify_bundle(
        &self,
        app: &Path,
        expected_bundle_id: &str,
        allowed_teams: &[String],
        requirement: &str,
        require_gatekeeper: bool,
    ) -> Result<(), HelperError> {
        if !app.is_absolute() || allowed_teams.is_empty() || requirement.is_empty() {
            return Err(HelperError::verification(
                "refusing bundle verification with incomplete trust policy",
            ));
        }
        let path_bytes = app.as_os_str().as_bytes();
        if path_bytes.contains(&0) {
            return Err(HelperError::verification("bundle path contains NUL"));
        }
        let path_len = isize::try_from(path_bytes.len())
            .map_err(|_| HelperError::verification("bundle path is too long"))?;
        // SAFETY: `path_bytes` is a valid POSIX path slice of `path_len` bytes.
        let url = CfRef::from_owned(unsafe {
            CFURLCreateFromFileSystemRepresentation(ptr::null(), path_bytes.as_ptr(), path_len, 1)
        })
        .ok_or_else(|| HelperError::verification("could not create CFURL for staged bundle"))?;

        let mut raw_code: *const c_void = ptr::null();
        // SAFETY: `url` is a live `CFURLRef`; `raw_code` receives a `+1` `SecStaticCodeRef`.
        let st = unsafe {
            SecStaticCodeCreateWithPath(url.as_ptr(), K_SEC_CS_DEFAULT_FLAGS, &raw mut raw_code)
        };
        let code = CfRef::from_owned(raw_code);
        if st != ERR_SEC_SUCCESS {
            return Err(HelperError::verification(format!(
                "SecStaticCodeCreateWithPath failed (OSStatus {st})"
            )));
        }
        let code =
            code.ok_or_else(|| HelperError::verification("SecStaticCodeCreateWithPath null"))?;

        let req = create_requirement(requirement)?;
        let flags = K_SEC_CS_CHECK_ALL_ARCHITECTURES
            | K_SEC_CS_CHECK_NESTED_CODE
            | K_SEC_CS_STRICT_VALIDATE
            | K_SEC_CS_CHECK_GATEKEEPER_ARCHITECTURES
            | K_SEC_CS_RESTRICT_SYMLINKS
            | K_SEC_CS_RESTRICT_TO_APP_LIKE;
        // SAFETY: `code` and `req` are live `Security.framework` objects.
        let valid = unsafe { SecStaticCodeCheckValidity(code.as_ptr(), flags, req.as_ptr()) };
        if valid != ERR_SEC_SUCCESS {
            return Err(HelperError::verification(format!(
                "SecStaticCodeCheckValidity rejected staged bundle (OSStatus {valid})"
            )));
        }

        let mut raw_info: *const c_void = ptr::null();
        // SAFETY: `code` is a live `SecStaticCodeRef`; `raw_info` receives a `+1` `CFDictionaryRef`.
        let info_st = unsafe {
            SecCodeCopySigningInformation(
                code.as_ptr(),
                K_SEC_CS_SIGNING_INFORMATION,
                &raw mut raw_info,
            )
        };
        let info = CfRef::from_owned(raw_info);
        if info_st != ERR_SEC_SUCCESS {
            return Err(HelperError::verification(format!(
                "SecCodeCopySigningInformation failed (OSStatus {info_st})"
            )));
        }
        let info =
            info.ok_or_else(|| HelperError::verification("missing signing information dict"))?;

        // SAFETY: `kSecCodeInfoIdentifier` and `kSecCodeInfoTeamIdentifier` are constant framework symbols.
        let (actual_id, actual_team) = unsafe {
            (
                cf_dict_get_string(&info, kSecCodeInfoIdentifier),
                cf_dict_get_string(&info, kSecCodeInfoTeamIdentifier),
            )
        };
        if actual_id.as_deref() != Some(expected_bundle_id) {
            return Err(HelperError::verification(format!(
                "signed identifier {actual_id:?} did not match {expected_bundle_id:?}"
            )));
        }
        let team_ok = actual_team
            .as_deref()
            .is_some_and(|t| allowed_teams.iter().any(|allowed| allowed == t));
        if !team_ok {
            return Err(HelperError::verification(format!(
                "signed TeamIdentifier {actual_team:?} is not in allowed policy"
            )));
        }

        if require_gatekeeper {
            run_spctl_assess(app)?;
        }
        Ok(())
    }
}
