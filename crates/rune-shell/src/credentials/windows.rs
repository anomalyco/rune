//! Credential Manager: generic credentials keyed by `TargetName`.
//!
//! Service-only operations (`read`, `write`, `delete`) use `service` directly as `TargetName`.
//! Exact-account operations (`read_account`, `write_account`, `delete_account`) encode
//! `(service, account)` into a deterministic, injective composite `TargetName` so multiple
//! accounts can coexist under one service. `CredWriteW` replaces a target whole or not at all.
#![allow(unsafe_code)]

use std::fmt::Write as _;

use rune_core::zeroize::Zeroizing;

use super::{Credential, CredentialError};

/// Win32 `CRED_MAX_CREDENTIAL_BLOB_SIZE` (2,560 bytes).
#[doc(hidden)] pub const MAX_CREDENTIAL_BLOB_SIZE: usize = 2560;
/// Win32 `CRED_MAX_GENERIC_TARGET_NAME_LENGTH` (32,767 UTF-16 code units including NUL).
#[doc(hidden)] pub const MAX_GENERIC_TARGET_NAME_LENGTH: usize = 32_767;
/// Win32 `CRED_MAX_USERNAME_LENGTH` (513 UTF-16 code units including NUL).
#[doc(hidden)] pub const MAX_USERNAME_LENGTH: usize = 513;

#[doc(hidden)] pub const WIN32_ERROR_ACCESS_DENIED: u32 = 5;
#[doc(hidden)] pub const WIN32_ERROR_NOT_FOUND: u32 = 1168;

/// Encodes `(service, account)` into a deterministic, injective `TargetName` for Windows
/// Credential Manager.
///
/// The length-prefixed layout (`rune:acct:<service_utf8_len>:<service>:<account>`) eliminates
/// delimiter ambiguity and remains recognizable in Credential Manager UI; the trailing 128-bit
/// lowercase BLAKE3 tag keeps distinct casings (such as `"Alice"` vs `"alice"`) on separate
/// targets despite Windows matching `TargetName` case-insensitively.
#[doc(hidden)] pub fn account_target_name(service: &str, account: &str) -> String {
    let mut hasher = rune_core::blake3::Hasher::new();
    hasher.update(b"rune:credentials:account:v1\0");
    hasher.update(&(service.len() as u64).to_le_bytes());
    hasher.update(service.as_bytes());
    hasher.update(&(account.len() as u64).to_le_bytes());
    hasher.update(account.as_bytes());
    let hex = hasher.finalize().to_hex();
    let tag = &hex.as_str()[..32];
    let mut out = String::with_capacity(
        "rune:acct:::#".len() + 20 + service.len() + account.len() + tag.len(),
    );
    write!(out, "rune:acct:{}:{service}:{account}#{tag}", service.len()).ok();
    out
}

/// Formats the legacy `keyring` crate `TargetName` (`{account}.{service}`) used on Windows
/// Credential Manager.
#[doc(hidden)]
pub fn legacy_keyring_target_name(service: &str, account: &str) -> String {
    let mut out = String::with_capacity(account.len() + 1 + service.len());
    out.push_str(account);
    out.push('.');
    out.push_str(service);
    out
}

/// Decodes a Windows `keyring` UTF-16LE password blob into a zeroizing UTF-8 byte buffer.
///
/// Rejects odd byte lengths, unpaired UTF-16 surrogates, and decoded outputs exceeding
/// [`MAX_CREDENTIAL_BLOB_SIZE`] with [`CredentialError::Invalid`], sizing the output buffer
/// upfront so no secret-bearing intermediate buffer is reallocated without zeroization.
#[doc(hidden)]
pub fn decode_utf16le_password(bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>, CredentialError> {
    if bytes.len() % 2 != 0 {
        return Err(CredentialError::Invalid);
    }
    let units = || {
        bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
    };
    let mut utf8_len = 0usize;
    for decoded in std::char::decode_utf16(units()) {
        utf8_len =
            utf8_len.saturating_add(decoded.map_err(|_| CredentialError::Invalid)?.len_utf8());
    }
    if utf8_len > MAX_CREDENTIAL_BLOB_SIZE {
        return Err(CredentialError::Invalid);
    }
    let mut out = Zeroizing::new(Vec::with_capacity(utf8_len));
    let mut buf = Zeroizing::new([0u8; 4]);
    for decoded in std::char::decode_utf16(units()) {
        if let Ok(ch) = decoded {
            out.extend_from_slice(ch.encode_utf8(&mut *buf).as_bytes());
        }
    }
    Ok(out)
}

/// Encodes `s` as NUL-terminated UTF-16 and checks that its length (including the NUL terminator,
/// matching the Win32 Credential Manager RPC buffer bounds `CRED_MAX_GENERIC_TARGET_NAME_LENGTH`
/// and `CRED_MAX_USERNAME_LENGTH`) fits in `max_units_with_nul`.
#[doc(hidden)] pub fn encode_wide(s: &str, max_units_with_nul: usize) -> Result<Vec<u16>, CredentialError> {
    if max_units_with_nul == 0 {
        return Err(CredentialError::Invalid);
    }
    let cap = s.len().saturating_add(1).min(max_units_with_nul);
    let mut wide = Vec::with_capacity(cap);
    for unit in s.encode_utf16() {
        if wide.len() + 1 >= max_units_with_nul {
            return Err(CredentialError::Invalid);
        }
        wide.push(unit);
    }
    wide.push(0);
    Ok(wide)
}

fn check_wide_len(s: &str, max_units_with_nul: usize) -> Result<(), CredentialError> {
    if s.encode_utf16().count() >= max_units_with_nul {
        return Err(CredentialError::Invalid);
    }
    Ok(())
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn error_from_code(call: &str, code: u32) -> CredentialError {
    match code {
        WIN32_ERROR_ACCESS_DENIED => CredentialError::Denied,
        _ => CredentialError::Failed(format!("{call} failed ({code})")),
    }
}

#[doc(hidden)] pub fn delete_result_from_error(code: u32) -> Result<bool, CredentialError> {
    if code == WIN32_ERROR_NOT_FOUND {
        Ok(false)
    } else {
        Err(error_from_code("CredDeleteW", code))
    }
}

/// Minimal seam over Windows Credential Manager so unit tests can verify target-name encoding,
/// UTF-16 and blob length limits, and multi-account isolation on every platform without touching
/// the real Credential Manager.
#[doc(hidden)] pub trait CredOps {
    fn cred_write(
        &self,
        target: &mut [u16],
        user: &mut [u16],
        secret: &[u8],
    ) -> Result<(), CredentialError>;
    fn cred_read(&self, target: &[u16]) -> Result<Option<Credential>, CredentialError>;
    fn cred_delete(&self, target: &[u16]) -> Result<bool, CredentialError>;
}

fn write_target_with<O: CredOps>(
    ops: &O,
    target: &str,
    account: &str,
    secret: &[u8],
) -> Result<(), CredentialError> {
    if secret.len() > MAX_CREDENTIAL_BLOB_SIZE {
        return Err(CredentialError::Invalid);
    }
    let mut target = encode_wide(target, MAX_GENERIC_TARGET_NAME_LENGTH)?;
    let mut user = encode_wide(account, MAX_USERNAME_LENGTH)?;
    ops.cred_write(&mut target, &mut user, secret)
}

fn read_target_with<O: CredOps>(ops: &O, target: &str) -> Result<Option<Credential>, CredentialError> {
    let target = encode_wide(target, MAX_GENERIC_TARGET_NAME_LENGTH)?;
    ops.cred_read(&target)
}

fn delete_target_with<O: CredOps>(ops: &O, target: &str) -> Result<bool, CredentialError> {
    let target = encode_wide(target, MAX_GENERIC_TARGET_NAME_LENGTH)?;
    ops.cred_delete(&target)
}

#[doc(hidden)] pub fn write_with<O: CredOps>(
    ops: &O,
    service: &str,
    account: &str,
    secret: &[u8],
) -> Result<(), CredentialError> {
    write_target_with(ops, service, account, secret)
}

#[doc(hidden)] pub fn read_with<O: CredOps>(ops: &O, service: &str) -> Result<Option<Credential>, CredentialError> {
    read_target_with(ops, service)
}

#[doc(hidden)] pub fn delete_with<O: CredOps>(ops: &O, service: &str) -> Result<bool, CredentialError> {
    delete_target_with(ops, service)
}

#[doc(hidden)] pub fn write_account_with<O: CredOps>(
    ops: &O,
    service: &str,
    account: &str,
    secret: &[u8],
) -> Result<(), CredentialError> {
    let target = account_target_name(service, account);
    write_target_with(ops, &target, account, secret)
}

#[doc(hidden)] pub fn read_account_with<O: CredOps>(
    ops: &O,
    service: &str,
    account: &str,
) -> Result<Option<Credential>, CredentialError> {
    check_wide_len(account, MAX_USERNAME_LENGTH)?;
    let target = account_target_name(service, account);
    read_target_with(ops, &target)
}

#[doc(hidden)] pub fn delete_account_with<O: CredOps>(
    ops: &O,
    service: &str,
    account: &str,
) -> Result<bool, CredentialError> {
    check_wide_len(account, MAX_USERNAME_LENGTH)?;
    let target = account_target_name(service, account);
    delete_target_with(ops, &target)
}

/// Migrates a legacy Windows `keyring` `{account}.{service}` entry into Rune's composite
/// `account_target_name` slot, deleting the legacy entry only after the new write succeeds.
///
/// Returns `Ok(false)` when the new slot is already populated, the legacy entry is absent, or
/// the legacy entry carries a different non-empty `UserName` (avoiding collisions such as
/// `("a.b", "c")` vs `("b", "c.a")` or distinct casings).
#[doc(hidden)]
pub fn migrate_legacy_keyring_with<O: CredOps>(
    ops: &O,
    service: &str,
    account: &str,
    decode_utf16le: bool,
) -> Result<bool, CredentialError> {
    if read_account_with(ops, service, account)?.is_some() {
        return Ok(false);
    }
    let legacy = legacy_keyring_target_name(service, account);
    let Some(legacy_cred) = read_target_with(ops, &legacy)? else {
        return Ok(false);
    };
    if !legacy_cred.account().is_empty() && legacy_cred.account() != account {
        return Ok(false);
    }
    if decode_utf16le {
        let decoded = decode_utf16le_password(legacy_cred.secret())?;
        write_account_with(ops, service, account, &decoded)?;
    } else {
        write_account_with(ops, service, account, legacy_cred.secret())?;
    }
    drop(legacy_cred);
    let _ = delete_target_with(ops, &legacy)?;
    Ok(true)
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod native {
    use rune_core::wipe::wipe_bytes;
    use rune_win32::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_NOT_FOUND, GetLastError};
    use rune_win32::Win32::Security::Credentials::{
        CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_MAX_GENERIC_TARGET_NAME_LENGTH, CRED_MAX_USERNAME_LENGTH,
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW,
        CredWriteW,
    };

    use super::{
        CredOps, MAX_CREDENTIAL_BLOB_SIZE, MAX_GENERIC_TARGET_NAME_LENGTH, MAX_USERNAME_LENGTH,
        WIN32_ERROR_ACCESS_DENIED, WIN32_ERROR_NOT_FOUND, delete_account_with,
        delete_result_from_error, delete_with, error_from_code, migrate_legacy_keyring_with,
        read_account_with, read_with, write_account_with, write_with,
    };
    use crate::credentials::{Credential, CredentialError};

    const _: () = {
        assert!(MAX_CREDENTIAL_BLOB_SIZE == CRED_MAX_CREDENTIAL_BLOB_SIZE as usize);
        assert!(MAX_GENERIC_TARGET_NAME_LENGTH == CRED_MAX_GENERIC_TARGET_NAME_LENGTH as usize);
        assert!(MAX_USERNAME_LENGTH == CRED_MAX_USERNAME_LENGTH as usize);
        assert!(WIN32_ERROR_ACCESS_DENIED == ERROR_ACCESS_DENIED);
        assert!(WIN32_ERROR_NOT_FOUND == ERROR_NOT_FOUND);
    };

    /// Owns a `CREDENTIALW` buffer returned by `CredReadW`: wipes its secret blob with a volatile
    /// zeroing write and frees the block on every exit path, including panics and allocation
    /// failures.
    #[doc(hidden)] pub struct CredGuard {
        ptr: *mut CREDENTIALW,
        free: unsafe fn(*mut CREDENTIALW),
    }

    impl CredGuard {
        #[doc(hidden)] pub fn new(
            ptr: *mut CREDENTIALW,
            free: unsafe fn(*mut CREDENTIALW),
        ) -> Self {
            Self { ptr, free }
        }

        fn as_ref(&self) -> &CREDENTIALW {
            // SAFETY: `CredGuard` is only constructed with a valid, non-null `CREDENTIALW` pointer
            // owned until `Drop`.
            unsafe { &*self.ptr }
        }
    }

    impl Drop for CredGuard {
        fn drop(&mut self) {
            if self.ptr.is_null() {
                return;
            }
            // SAFETY: `self.ptr` is a valid, exclusively owned `CREDENTIALW` block until `free`
            // runs. `rune_core::wipe::wipe_bytes` performs volatile writes with a compiler fence
            // so the wipe cannot be eliminated as dead before `CredFree`.
            unsafe {
                let c = &*self.ptr;
                if !c.CredentialBlob.is_null() && c.CredentialBlobSize > 0 {
                    wipe_bytes(std::slice::from_raw_parts_mut(
                        c.CredentialBlob,
                        c.CredentialBlobSize as usize,
                    ));
                }
                (self.free)(self.ptr);
            }
        }
    }

    /// # Safety
    /// `ptr` must be a buffer allocated by `CredReadW`, freed at most once.
    unsafe fn cred_free(ptr: *mut CREDENTIALW) {
        // SAFETY: caller upholds that `ptr` came from `CredReadW` and has not been freed.
        unsafe { CredFree(ptr.cast()) };
    }

    struct RealCredManager;

    impl CredOps for RealCredManager {
        fn cred_write(
            &self,
            target: &mut [u16],
            user: &mut [u16],
            secret: &[u8],
        ) -> Result<(), CredentialError> {
            let blob = if secret.is_empty() {
                std::ptr::null_mut()
            } else {
                secret.as_ptr().cast_mut()
            };
            let credential = CREDENTIALW {
                Type: CRED_TYPE_GENERIC,
                TargetName: target.as_mut_ptr(),
                CredentialBlobSize: secret.len() as u32,
                CredentialBlob: blob,
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                UserName: user.as_mut_ptr(),
                ..CREDENTIALW::default()
            };
            // SAFETY: every pointer in `credential` outlives the call, which only reads them.
            if unsafe { CredWriteW(&credential, 0) } == 0 {
                // SAFETY: reads this thread's last error code immediately after the failing Win32 call.
                let code = unsafe { GetLastError() };
                return Err(error_from_code("CredWriteW", code));
            }
            Ok(())
        }

        fn cred_read(&self, target: &[u16]) -> Result<Option<Credential>, CredentialError> {
            let mut found: *mut CREDENTIALW = std::ptr::null_mut();
            // SAFETY: `target` is NUL-terminated; on success `found` points at a block owned by `CredGuard`.
            if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut found) } == 0 {
                // SAFETY: reads this thread's last error code immediately after the failing Win32 call.
                let code = unsafe { GetLastError() };
                if code == ERROR_NOT_FOUND {
                    return Ok(None);
                }
                return Err(error_from_code("CredReadW", code));
            }
            if found.is_null() {
                return Ok(None);
            }
            let guard = CredGuard::new(found, cred_free);
            let c = guard.as_ref();
            // SAFETY: `c` points into the single allocated block owned by `guard`, which outlives both
            // slices and wipes + frees the block on drop.
            let (account, secret) = unsafe {
                let secret = if c.CredentialBlob.is_null() || c.CredentialBlobSize == 0 {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec()
                };
                let account = if c.UserName.is_null() {
                    String::new()
                } else {
                    let len = (0..).take_while(|&i| *c.UserName.add(i) != 0).count();
                    String::from_utf16_lossy(std::slice::from_raw_parts(c.UserName, len))
                };
                (account, secret)
            };
            drop(guard);
            Ok(Some(Credential::new(account, secret)))
        }

        fn cred_delete(&self, target: &[u16]) -> Result<bool, CredentialError> {
            // SAFETY: `target` is NUL-terminated.
            if unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
                // SAFETY: reads this thread's last error code immediately after the failing Win32 call.
                let code = unsafe { GetLastError() };
                return delete_result_from_error(code);
            }
            Ok(true)
        }
    }

    #[doc(hidden)] pub fn write(
        service: &str,
        account: &str,
        secret: &[u8],
    ) -> Result<(), CredentialError> {
        write_with(&RealCredManager, service, account, secret)
    }

    #[doc(hidden)] pub fn read(service: &str) -> Result<Option<Credential>, CredentialError> {
        read_with(&RealCredManager, service)
    }

    #[doc(hidden)] pub fn delete(service: &str) -> Result<bool, CredentialError> {
        delete_with(&RealCredManager, service)
    }

    #[doc(hidden)] pub fn write_account(
        service: &str,
        account: &str,
        secret: &[u8],
    ) -> Result<(), CredentialError> {
        write_account_with(&RealCredManager, service, account, secret)
    }

    #[doc(hidden)] pub fn read_account(
        service: &str,
        account: &str,
    ) -> Result<Option<Credential>, CredentialError> {
        read_account_with(&RealCredManager, service, account)
    }

    #[doc(hidden)] pub fn delete_account(
        service: &str,
        account: &str,
    ) -> Result<bool, CredentialError> {
        delete_account_with(&RealCredManager, service, account)
    }

    #[doc(hidden)]
    pub fn migrate_legacy_keyring(
        service: &str,
        account: &str,
        decode_utf16le: bool,
    ) -> Result<bool, CredentialError> {
        migrate_legacy_keyring_with(&RealCredManager, service, account, decode_utf16le)
    }
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub use native::{
    delete, delete_account, migrate_legacy_keyring, read, read_account, write, write_account,
};
#[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
#[doc(hidden)] pub use native::CredGuard;
