#![cfg(target_os = "windows")]
#![allow(unsafe_code)]

//! Runtime checks for `RegGetValueW` and `GetComputerNameExW` bindings on Windows.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr::{null, null_mut};

use rune_win32::Win32::Foundation::{
    GetLastError, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS, ERROR_UNSUPPORTED_TYPE,
};
use rune_win32::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteValueW, RegGetValueW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_CREATE_KEY_DISPOSITION, REG_DWORD,
    REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RRF_RT_REG_DWORD,
};
use rune_win32::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};
use rune_win32::Win32::System::Threading::GetCurrentThreadId;

fn to_wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

struct DisposableRegKey {
    subkey: Vec<u16>,
    hkey: HKEY,
    values: Vec<Vec<u16>>,
    cleaned: bool,
}

impl DisposableRegKey {
    fn create(subkey: Vec<u16>) -> Self {
        let mut hkey: HKEY = null_mut();
        let mut disposition: REG_CREATE_KEY_DISPOSITION = 0;
        // SAFETY: `subkey` is NUL-terminated UTF-16; `hkey` and `disposition` are valid out-pointers.
        let rc = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                0,
                null(),
                REG_OPTION_NON_VOLATILE,
                KEY_READ | KEY_WRITE,
                null(),
                &raw mut hkey,
                &raw mut disposition,
            )
        };
        assert_eq!(
            rc, ERROR_SUCCESS,
            "failed to create disposable HKCU test key"
        );
        assert!(
            !hkey.is_null(),
            "RegCreateKeyExW returned null handle on success"
        );
        Self {
            subkey,
            hkey,
            values: Vec::new(),
            cleaned: false,
        }
    }

    fn set_raw_value(&mut self, name: &str, value_type: REG_VALUE_TYPE, data: &[u8]) -> Vec<u16> {
        let wide_name = to_wide_nul(name);
        // SAFETY: `self.hkey` is open for `KEY_WRITE`, `wide_name` is NUL-terminated UTF-16,
        // and `data` is valid for `data.len()` bytes.
        let rc = unsafe {
            RegSetValueExW(
                self.hkey,
                wide_name.as_ptr(),
                0,
                value_type,
                data.as_ptr(),
                u32::try_from(data.len()).expect("test value fits in u32"),
            )
        };
        assert_eq!(rc, ERROR_SUCCESS, "failed to write test registry value");
        self.values.push(wide_name.clone());
        wide_name
    }

    fn cleanup_and_assert(mut self) {
        self.cleaned = true;
        for value_name in &self.values {
            // SAFETY: `self.hkey` is an open handle owned by this guard and `value_name` is NUL-terminated.
            let rc = unsafe { RegDeleteValueW(self.hkey, value_name.as_ptr()) };
            assert_eq!(rc, ERROR_SUCCESS, "failed to remove test registry value");
        }
        // SAFETY: `self.hkey` is owned by this guard and closed once.
        let close_rc = unsafe { RegCloseKey(self.hkey) };
        self.hkey = null_mut();
        assert_eq!(
            close_rc, ERROR_SUCCESS,
            "failed to close disposable test key"
        );

        // SAFETY: `self.subkey` is NUL-terminated and identifies only this test's private leaf key.
        let delete_rc = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, self.subkey.as_ptr()) };
        assert_eq!(
            delete_rc, ERROR_SUCCESS,
            "failed to remove disposable test key"
        );
    }
}

impl Drop for DisposableRegKey {
    fn drop(&mut self) {
        if self.cleaned {
            return;
        }
        if !self.hkey.is_null() {
            for value_name in &self.values {
                // SAFETY: Best-effort cleanup of test-owned values during unwind.
                let _ = unsafe { RegDeleteValueW(self.hkey, value_name.as_ptr()) };
            }
            // SAFETY: Best-effort close of test-owned key handle during unwind.
            let _ = unsafe { RegCloseKey(self.hkey) };
            self.hkey = null_mut();
        }
        // SAFETY: Best-effort removal of only this test's private leaf key during unwind.
        let _ = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, self.subkey.as_ptr()) };
    }
}

#[test]
fn reg_get_value_w_reads_dword_and_enforces_type_presence_and_buffer_size() {
    let pid = std::process::id();
    // SAFETY: `GetCurrentThreadId` has no preconditions.
    let tid = unsafe { GetCurrentThreadId() };
    let subkey = to_wide_nul(&format!("Software\\RuneWin32RegGetValueTest_{pid}_{tid}"));

    let mut key = DisposableRegKey::create(subkey.clone());

    let expected: u32 = 0x1234_5678;
    let dword_name = key.set_raw_value("TestDword", REG_DWORD, &expected.to_ne_bytes());

    let string_units = to_wide_nul("not-a-dword");
    let string_bytes: Vec<u8> = string_units
        .iter()
        .flat_map(|unit| unit.to_ne_bytes())
        .collect();
    let string_name = key.set_raw_value("TestString", REG_SZ, &string_bytes);
    let missing_name = to_wide_nul("MissingValue");

    // 1. Sizing call reports required length in bytes.
    let mut value_type: REG_VALUE_TYPE = 0;
    let mut byte_len: u32 = 0;
    // SAFETY: `subkey` and `dword_name` are NUL-terminated UTF-16; `pvdata` is null for sizing.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            dword_name.as_ptr(),
            RRF_RT_REG_DWORD,
            &raw mut value_type,
            null_mut(),
            &raw mut byte_len,
        )
    };
    assert_eq!(rc, ERROR_SUCCESS);
    assert_eq!(value_type, REG_DWORD);
    assert_eq!(byte_len, size_of::<u32>() as u32);

    // 2. Single-call typed read under the subkey returns the stored DWORD.
    let mut actual: u32 = 0;
    let mut value_type: REG_VALUE_TYPE = 0;
    let mut byte_len: u32 = size_of::<u32>() as u32;
    // SAFETY: `actual` provides 4 writable bytes matching `byte_len`.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            dword_name.as_ptr(),
            RRF_RT_REG_DWORD,
            &raw mut value_type,
            (&raw mut actual).cast::<c_void>(),
            &raw mut byte_len,
        )
    };
    assert_eq!(rc, ERROR_SUCCESS);
    assert_eq!(value_type, REG_DWORD);
    assert_eq!(byte_len, size_of::<u32>() as u32);
    assert_eq!(actual, expected);

    // 3. Mismatched stored type (`REG_SZ`) is rejected by `RRF_RT_REG_DWORD`.
    let mut mismatched: u32 = 0;
    let mut byte_len: u32 = size_of::<u32>() as u32;
    // SAFETY: `mismatched` provides 4 writable bytes matching `byte_len`.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            string_name.as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut mismatched).cast::<c_void>(),
            &raw mut byte_len,
        )
    };
    assert_eq!(rc, ERROR_UNSUPPORTED_TYPE);

    // 4. Missing value returns `ERROR_FILE_NOT_FOUND`.
    let mut missing: u32 = 0;
    let mut byte_len: u32 = size_of::<u32>() as u32;
    // SAFETY: `missing` provides 4 writable bytes matching `byte_len`.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            missing_name.as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut missing).cast::<c_void>(),
            &raw mut byte_len,
        )
    };
    assert_eq!(rc, ERROR_FILE_NOT_FOUND);

    // 5. Undersized buffer returns `ERROR_MORE_DATA` and writes required byte count.
    let mut small = [0u8; 2];
    let mut byte_len: u32 = small.len() as u32;
    // SAFETY: `small` provides 2 writable bytes matching `byte_len`.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            dword_name.as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            small.as_mut_ptr().cast::<c_void>(),
            &raw mut byte_len,
        )
    };
    assert_eq!(rc, ERROR_MORE_DATA);
    assert_eq!(byte_len, size_of::<u32>() as u32);

    key.cleanup_and_assert();
}

#[test]
fn get_computer_name_ex_w_dns_hostname_matches_sdk() {
    let mut rune_len: u32 = 0;
    // SAFETY: Passing null buffer with `*nsize == 0` queries the required UTF-16 length incl. NUL.
    let ok = unsafe { GetComputerNameExW(ComputerNameDnsHostname, null_mut(), &raw mut rune_len) };
    assert_eq!(ok, 0, "sizing call must fail with ERROR_MORE_DATA");
    // SAFETY: `GetLastError` reads the calling thread's last-error code.
    assert_eq!(unsafe { GetLastError() }, ERROR_MORE_DATA);
    assert!(
        rune_len > 0,
        "sizing call must report UTF-16 code units including NUL"
    );

    let mut sdk_len: u32 = 0;
    // SAFETY: Same sizing query via `windows-sys` SDK reference binding.
    let sdk_ok = unsafe {
        windows_sys::Win32::System::SystemInformation::GetComputerNameExW(
            windows_sys::Win32::System::SystemInformation::ComputerNameDnsHostname,
            null_mut(),
            &raw mut sdk_len,
        )
    };
    assert_eq!(sdk_ok, 0, "SDK sizing call must fail with ERROR_MORE_DATA");
    // SAFETY: `GetLastError` reads the calling thread's last-error code.
    assert_eq!(unsafe { GetLastError() }, ERROR_MORE_DATA);
    assert_eq!(
        rune_len, sdk_len,
        "required UTF-16 buffer length must match SDK"
    );

    if rune_len > 1 {
        let mut tiny = [0u16; 1];
        let mut tiny_len: u32 = tiny.len() as u32;
        // SAFETY: `tiny` provides 1 writable UTF-16 code unit matching `tiny_len`.
        let tiny_ok = unsafe {
            GetComputerNameExW(
                ComputerNameDnsHostname,
                tiny.as_mut_ptr(),
                &raw mut tiny_len,
            )
        };
        assert_eq!(
            tiny_ok, 0,
            "undersized buffer must fail with ERROR_MORE_DATA"
        );
        // SAFETY: `GetLastError` reads the calling thread's last-error code.
        assert_eq!(unsafe { GetLastError() }, ERROR_MORE_DATA);
        assert_eq!(
            tiny_len, rune_len,
            "undersized call must report required UTF-16 length"
        );
    }

    let mut rune_buf = vec![0u16; rune_len as usize];
    let mut rune_written = rune_len;
    // SAFETY: `rune_buf` has capacity `rune_len` UTF-16 code units matching `rune_written`.
    let ok = unsafe {
        GetComputerNameExW(
            ComputerNameDnsHostname,
            rune_buf.as_mut_ptr(),
            &raw mut rune_written,
        )
    };
    assert_ne!(ok, 0, "GetComputerNameExW read call must succeed");
    assert_eq!(
        rune_written + 1,
        rune_len,
        "written length must be UTF-16 code units excluding trailing NUL",
    );
    assert_eq!(
        rune_buf[rune_written as usize], 0,
        "output must be NUL-terminated"
    );

    let mut sdk_buf = vec![0u16; sdk_len as usize];
    let mut sdk_written = sdk_len;
    // SAFETY: `sdk_buf` has capacity `sdk_len` UTF-16 code units matching `sdk_written`.
    let sdk_ok = unsafe {
        windows_sys::Win32::System::SystemInformation::GetComputerNameExW(
            windows_sys::Win32::System::SystemInformation::ComputerNameDnsHostname,
            sdk_buf.as_mut_ptr(),
            &raw mut sdk_written,
        )
    };
    assert_ne!(sdk_ok, 0, "SDK GetComputerNameExW read call must succeed");
    assert_eq!(
        rune_written, sdk_written,
        "written UTF-16 code-unit count must match SDK"
    );

    // Compare in memory without formatting or logging the machine's host name.
    assert!(
        rune_buf[..rune_written as usize] == sdk_buf[..sdk_written as usize],
        "DNS host name UTF-16 code units must match SDK",
    );
}
