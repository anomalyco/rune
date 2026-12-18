#![cfg(target_os = "windows")]
#![allow(unsafe_code)]

//! Windows DPAPI integration tests for `CryptProtectData` and
//! `CryptUnprotectData` using `CRYPTPROTECT_UI_FORBIDDEN` and `LocalFree`.
//!
//! All assertions compare synthetic payloads and entropy in memory without
//! printing record contents, entropy bytes, or user identity.

use core::ptr;
use rune_win32::Win32::Foundation::{HLOCAL, LocalFree};
use rune_win32::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_PROMPTSTRUCT, CRYPTPROTECT_UI_FORBIDDEN,
    CryptProtectData, CryptUnprotectData,
};

struct LocalBlob {
    blob: CRYPT_INTEGER_BLOB,
    zero_on_drop: bool,
}

impl LocalBlob {
    fn empty(zero_on_drop: bool) -> Self {
        Self { blob: CRYPT_INTEGER_BLOB::default(), zero_on_drop }
    }

    fn as_slice(&self) -> &[u8] {
        if self.blob.pbData.is_null() || self.blob.cbData == 0 {
            &[]
        } else {
            // SAFETY: DPAPI populates `pbData` with `cbData` readable bytes.
            unsafe { core::slice::from_raw_parts(self.blob.pbData, self.blob.cbData as usize) }
        }
    }
}

impl Drop for LocalBlob {
    fn drop(&mut self) {
        if !self.blob.pbData.is_null() {
            if self.zero_on_drop && self.blob.cbData > 0 {
                // SAFETY: `pbData` is a caller-owned LocalAlloc buffer of `cbData` bytes.
                unsafe {
                    for i in 0..self.blob.cbData as usize {
                        ptr::write_volatile(self.blob.pbData.add(i), 0);
                    }
                }
            }
            // SAFETY: DPAPI output buffers are allocated with LocalAlloc and
            // must be freed with `LocalFree`.
            let rem: HLOCAL = unsafe { LocalFree(self.blob.pbData.cast()) };
            self.blob.pbData = ptr::null_mut();
            self.blob.cbData = 0;
            debug_assert!(rem.is_null(), "LocalFree failed for DPAPI blob");
        }
    }
}

struct LocalWideString {
    ptr: rune_win32::core::PWSTR,
}

impl LocalWideString {
    fn empty() -> Self {
        Self { ptr: ptr::null_mut() }
    }

    fn to_u16_vec(&self) -> Option<Vec<u16>> {
        if self.ptr.is_null() {
            return None;
        }
        let mut units = Vec::new();
        let mut cur = self.ptr;
        // SAFETY: DPAPI allocates a NUL-terminated UTF-16 string in `*ppszdatadescr`.
        unsafe {
            while *cur != 0 {
                units.push(*cur);
                cur = cur.add(1);
            }
        }
        Some(units)
    }
}

impl Drop for LocalWideString {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `*ppszdatadescr` is allocated with LocalAlloc and must be
            // freed with `LocalFree`.
            let rem: HLOCAL = unsafe { LocalFree(self.ptr.cast()) };
            self.ptr = ptr::null_mut();
            debug_assert!(rem.is_null(), "LocalFree failed for DPAPI description");
        }
    }
}

// Compile-time ABI parity against upstream `windows-sys` 0.61.2 on every
// Windows architecture (evaluated even under `cargo check --tests`).
const _: () = {
    use core::mem::{align_of, offset_of, size_of};
    use rune_win32::Win32::Security::Cryptography as RuneCrypto;
    use windows_sys::Win32::Security::Cryptography as SdkCrypto;

    assert!(RuneCrypto::CRYPTPROTECT_UI_FORBIDDEN == SdkCrypto::CRYPTPROTECT_UI_FORBIDDEN);
    assert!(
        size_of::<RuneCrypto::CRYPTPROTECT_PROMPTSTRUCT>()
            == size_of::<SdkCrypto::CRYPTPROTECT_PROMPTSTRUCT>()
    );
    assert!(
        align_of::<RuneCrypto::CRYPTPROTECT_PROMPTSTRUCT>()
            == align_of::<SdkCrypto::CRYPTPROTECT_PROMPTSTRUCT>()
    );
    assert!(
        offset_of!(RuneCrypto::CRYPTPROTECT_PROMPTSTRUCT, cbSize)
            == offset_of!(SdkCrypto::CRYPTPROTECT_PROMPTSTRUCT, cbSize)
    );
    assert!(
        offset_of!(RuneCrypto::CRYPTPROTECT_PROMPTSTRUCT, dwPromptFlags)
            == offset_of!(SdkCrypto::CRYPTPROTECT_PROMPTSTRUCT, dwPromptFlags)
    );
    assert!(
        offset_of!(RuneCrypto::CRYPTPROTECT_PROMPTSTRUCT, hwndApp)
            == offset_of!(SdkCrypto::CRYPTPROTECT_PROMPTSTRUCT, hwndApp)
    );
    assert!(
        offset_of!(RuneCrypto::CRYPTPROTECT_PROMPTSTRUCT, szPrompt)
            == offset_of!(SdkCrypto::CRYPTPROTECT_PROMPTSTRUCT, szPrompt)
    );
};

fn blob_from_bytes(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(bytes.len()).expect("synthetic input fits in u32"),
        pbData: bytes.as_ptr().cast_mut(),
    }
}

#[test]
fn dpapi_opens_sdk_protected_record_without_entropy_and_frees_description() {
    let plaintext = b"synthetic-dpapi-record-no-entropy";
    let expected_descr: Vec<u16> = "synthetic-record".encode_utf16().collect();
    let sdk_in = windows_sys::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(plaintext.len()).expect("len fits in u32"),
        pbData: plaintext.as_ptr().cast_mut(),
    };
    let mut sdk_protected = windows_sys::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB::default();

    // Protect a synthetic record with the upstream Windows SDK binding.
    // SAFETY: All pointers are valid; reserved and prompt pointers are null.
    let ok = unsafe {
        windows_sys::Win32::Security::Cryptography::CryptProtectData(
            &raw const sdk_in,
            rune_win32::w!("synthetic-record"),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            windows_sys::Win32::Security::Cryptography::CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut sdk_protected,
        )
    };
    assert!(ok != 0, "windows_sys CryptProtectData failed");

    // Transfer ownership of the DPAPI buffer to `LocalBlob` so `LocalFree` runs on drop.
    let protected = LocalBlob {
        blob: CRYPT_INTEGER_BLOB {
            cbData: sdk_protected.cbData,
            pbData: sdk_protected.pbData,
        },
        zero_on_drop: false,
    };

    let mut descr = LocalWideString::empty();
    let mut recovered = LocalBlob::empty(true);
    let prompt: *const CRYPTPROTECT_PROMPTSTRUCT = ptr::null();

    // Unprotect with `rune_win32` without UI.
    // SAFETY: `protected.blob` is a valid DPAPI ciphertext blob; output pointers are valid.
    let ok = unsafe {
        CryptUnprotectData(
            &raw const protected.blob,
            &raw mut descr.ptr,
            ptr::null(),
            ptr::null(),
            prompt,
            CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut recovered.blob,
        )
    };
    assert!(ok != 0, "rune_win32 CryptUnprotectData failed");
    assert!(
        recovered.as_slice() == plaintext,
        "unprotected payload did not match synthetic input",
    );
    assert!(
        descr.to_u16_vec().as_deref() == Some(expected_descr.as_slice()),
        "unprotected description did not match expected UTF-16 string",
    );
}

#[test]
fn dpapi_round_trip_with_and_without_entropy_and_wrong_entropy_failure() {
    let plaintext = b"synthetic-dpapi-record-with-entropy";
    let entropy = b"synthetic-optional-entropy-01";
    let wrong_entropy = b"synthetic-optional-entropy-02";
    let prompt: *const CRYPTPROTECT_PROMPTSTRUCT = ptr::null();

    // 1. Round-trip without entropy and without description.
    let plain_in = blob_from_bytes(plaintext);
    let mut protected_plain = LocalBlob::empty(false);
    // SAFETY: Input blob is valid for the duration of the call; output is caller-owned.
    let ok = unsafe {
        CryptProtectData(
            &raw const plain_in,
            ptr::null(),
            ptr::null(),
            ptr::null(),
            prompt,
            CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut protected_plain.blob,
        )
    };
    assert!(ok != 0, "CryptProtectData without entropy failed");

    let mut unprotected_plain = LocalBlob::empty(true);
    // SAFETY: Ciphertext blob is valid; null `ppszdatadescr` skips description allocation.
    let ok = unsafe {
        CryptUnprotectData(
            &raw const protected_plain.blob,
            ptr::null_mut(),
            ptr::null(),
            ptr::null(),
            prompt,
            CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut unprotected_plain.blob,
        )
    };
    assert!(ok != 0, "CryptUnprotectData without entropy failed");
    assert!(
        unprotected_plain.as_slice() == plaintext,
        "round-trip payload without entropy did not match",
    );

    // 2. Round-trip with optional entropy.
    let entropy_blob = blob_from_bytes(entropy);
    let mut protected_entropy = LocalBlob::empty(false);
    // SAFETY: Input and entropy blobs are valid for the duration of the call.
    let ok = unsafe {
        CryptProtectData(
            &raw const plain_in,
            ptr::null(),
            &raw const entropy_blob,
            ptr::null(),
            prompt,
            CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut protected_entropy.blob,
        )
    };
    assert!(ok != 0, "CryptProtectData with entropy failed");

    let mut unprotected_entropy = LocalBlob::empty(true);
    // SAFETY: Ciphertext and matching entropy blobs are valid.
    let ok = unsafe {
        CryptUnprotectData(
            &raw const protected_entropy.blob,
            ptr::null_mut(),
            &raw const entropy_blob,
            ptr::null(),
            prompt,
            CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut unprotected_entropy.blob,
        )
    };
    assert!(ok != 0, "CryptUnprotectData with matching entropy failed");
    assert!(
        unprotected_entropy.as_slice() == plaintext,
        "round-trip payload with entropy did not match",
    );

    // 3. Failure with incorrect entropy.
    let wrong_entropy_blob = blob_from_bytes(wrong_entropy);
    let mut failed_wrong = LocalBlob::empty(true);
    // SAFETY: Ciphertext and mismatched entropy blobs are valid.
    let ok = unsafe {
        CryptUnprotectData(
            &raw const protected_entropy.blob,
            ptr::null_mut(),
            &raw const wrong_entropy_blob,
            ptr::null(),
            prompt,
            CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut failed_wrong.blob,
        )
    };
    assert!(ok == 0, "CryptUnprotectData unexpectedly succeeded with wrong entropy");

    // 4. Failure with missing (null) entropy.
    let mut failed_missing = LocalBlob::empty(true);
    // SAFETY: Ciphertext blob is valid; null entropy should fail decryption.
    let ok = unsafe {
        CryptUnprotectData(
            &raw const protected_entropy.blob,
            ptr::null_mut(),
            ptr::null(),
            ptr::null(),
            prompt,
            CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut failed_missing.blob,
        )
    };
    assert!(ok == 0, "CryptUnprotectData unexpectedly succeeded with missing entropy");
}
