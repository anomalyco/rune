//! Safe RAII wrapper around `windows_sys::Win32::System::Registry` replacing `windows-registry`.

#![allow(unsafe_code)]

use crate::com::HResult;
use core::ptr;
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_DATA, ERROR_INVALID_PARAMETER, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS,
    ERROR_SUCCESS,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_CONFIG, HKEY_CURRENT_USER,
    HKEY_CURRENT_USER_LOCAL_SETTINGS, HKEY_DYN_DATA, HKEY_LOCAL_MACHINE, HKEY_PERFORMANCE_DATA,
    HKEY_PERFORMANCE_NLSTEXT, HKEY_PERFORMANCE_TEXT, HKEY_USERS, KEY_READ, KEY_WRITE,
    REG_DWORD, REG_EXPAND_SZ, REG_MULTI_SZ, REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS, REG_SZ,
    REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteTreeW, RegDeleteValueW,
    RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW, RegQueryInfoKeyW, RegQueryValueExW,
    RegSetValueExW,
};

/// Result type for Windows Registry operations (carrying `HRESULT_FROM_WIN32` errors).
pub type RegResult<T> = Result<T, HResult>;

/// Predefined `HKEY_CURRENT_USER` root hive.
pub const CURRENT_USER: RegKey = RegKey { handle: HKEY_CURRENT_USER, owned: false };
/// Predefined `HKEY_LOCAL_MACHINE` root hive.
pub const LOCAL_MACHINE: RegKey = RegKey { handle: HKEY_LOCAL_MACHINE, owned: false };
/// Predefined `HKEY_CLASSES_ROOT` root hive.
pub const CLASSES_ROOT: RegKey = RegKey { handle: HKEY_CLASSES_ROOT, owned: false };

/// Raw registry value bytes together with its Win32 `REG_*` type tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegValue {
    pub ty: REG_VALUE_TYPE,
    pub bytes: Vec<u8>,
}

impl RegValue {
    #[inline]
    pub const fn ty(&self) -> REG_VALUE_TYPE {
        self.ty
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// Safe RAII handle to a Windows Registry key (`RegCloseKey` on `Drop` for opened/created keys).
pub struct RegKey {
    handle: HKEY,
    owned: bool,
}

// SAFETY: Win32 `HKEY` handles are process-wide kernel handles safe to send and share across threads.
unsafe impl Send for RegKey {}
// SAFETY: Win32 `HKEY` handles are process-wide kernel handles safe to send and share across threads.
unsafe impl Sync for RegKey {}

#[inline]
fn check_win32(code: u32) -> RegResult<()> {
    if code == ERROR_SUCCESS { Ok(()) } else { Err(HResult::from_win32(code)) }
}

#[inline]
fn is_predefined_hkey(handle: HKEY) -> bool {
    const PREDEFINED: [HKEY; 10] = [
        HKEY_CLASSES_ROOT,
        HKEY_CURRENT_USER,
        HKEY_LOCAL_MACHINE,
        HKEY_USERS,
        HKEY_PERFORMANCE_DATA,
        HKEY_CURRENT_CONFIG,
        HKEY_DYN_DATA,
        HKEY_CURRENT_USER_LOCAL_SETTINGS,
        HKEY_PERFORMANCE_TEXT,
        HKEY_PERFORMANCE_NLSTEXT,
    ];
    PREDEFINED.contains(&handle)
}

fn to_wide_nul(s: &str) -> RegResult<Vec<u16>> {
    if s.contains('\0') {
        return Err(HResult::from_win32(ERROR_INVALID_PARAMETER));
    }
    let mut wide = Vec::with_capacity(s.len() + 1);
    wide.extend(s.encode_utf16());
    wide.push(0);
    Ok(wide)
}

fn bytes_to_wide(bytes: &[u8]) -> RegResult<Vec<u16>> {
    if bytes.len() % 2 != 0 {
        return Err(HResult::from_win32(ERROR_INVALID_DATA));
    }
    Ok(bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect())
}

struct KeyInfo {
    subkeys: u32,
    max_subkey_len: u32,
    values: u32,
    max_value_name_len: u32,
}

impl RegKey {
    fn open_with_access(&self, subkey: &str, access: REG_SAM_FLAGS) -> RegResult<Self> {
        let subkey_w = to_wide_nul(subkey)?;
        let mut out: HKEY = ptr::null_mut();
        // SAFETY: `self.handle` is a valid `HKEY`, `subkey_w` is NUL-terminated, and `out` is writable.
        let status = unsafe { RegOpenKeyExW(self.handle, subkey_w.as_ptr(), 0, access, &mut out) };
        check_win32(status)?;
        Ok(Self { handle: out, owned: out != self.handle && !is_predefined_hkey(out) })
    }

    fn query_info(&self) -> RegResult<KeyInfo> {
        let mut info = KeyInfo { subkeys: 0, max_subkey_len: 0, values: 0, max_value_name_len: 0 };
        // SAFETY: `self.handle` is a valid `HKEY` and all output pointers are writable `u32`s.
        let status = unsafe {
            RegQueryInfoKeyW(
                self.handle,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
                &mut info.subkeys,
                &mut info.max_subkey_len,
                ptr::null_mut(),
                &mut info.values,
                &mut info.max_value_name_len,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        check_win32(status)?;
        Ok(info)
    }

    /// Opens an existing subkey for reading (`KEY_READ`).
    #[inline]
    pub fn open_read(&self, subkey: &str) -> RegResult<Self> {
        self.open_with_access(subkey, KEY_READ)
    }

    /// Alias for [`Self::open_read`].
    #[inline]
    pub fn open(&self, subkey: &str) -> RegResult<Self> {
        self.open_read(subkey)
    }

    /// Opens an existing subkey for writing (`KEY_WRITE`).
    #[inline]
    pub fn open_write(&self, subkey: &str) -> RegResult<Self> {
        self.open_with_access(subkey, KEY_WRITE)
    }

    /// Opens an existing subkey for reading and writing (`KEY_READ | KEY_WRITE`).
    #[inline]
    pub fn open_rw(&self, subkey: &str) -> RegResult<Self> {
        self.open_with_access(subkey, KEY_READ | KEY_WRITE)
    }

    /// Creates or opens a subkey for reading and writing (`KEY_READ | KEY_WRITE`).
    pub fn create_write(&self, subkey: &str) -> RegResult<Self> {
        let subkey_w = to_wide_nul(subkey)?;
        let mut out: HKEY = ptr::null_mut();
        // SAFETY: `self.handle` is a valid `HKEY`, `subkey_w` is NUL-terminated, and `out` is writable.
        let status = unsafe {
            RegCreateKeyExW(
                self.handle,
                subkey_w.as_ptr(),
                0,
                ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_READ | KEY_WRITE,
                ptr::null(),
                &mut out,
                ptr::null_mut(),
            )
        };
        check_win32(status)?;
        Ok(Self { handle: out, owned: out != self.handle && !is_predefined_hkey(out) })
    }

    /// Alias for [`Self::create_write`].
    #[inline]
    pub fn create(&self, subkey: &str) -> RegResult<Self> {
        self.create_write(subkey)
    }

    /// Reads a raw value (type code + raw bytes), growing the buffer if modified concurrently.
    pub fn get_value(&self, name: &str) -> RegResult<RegValue> {
        let name_w = to_wide_nul(name)?;
        let (mut ty, mut len): (REG_VALUE_TYPE, u32) = (0, 0);
        // SAFETY: Size-query call (`lpdata = null`) writes required byte length into `len`.
        let status = unsafe {
            RegQueryValueExW(self.handle, name_w.as_ptr(), ptr::null(), &mut ty, ptr::null_mut(), &mut len)
        };
        check_win32(status)?;
        let mut buf = vec![0u8; len as usize];
        loop {
            let mut written = buf.len() as u32;
            let data_ptr = if buf.is_empty() { ptr::null_mut() } else { buf.as_mut_ptr() };
            // SAFETY: `data_ptr` has `written` writable bytes (or is null when `written == 0`).
            let status = unsafe {
                RegQueryValueExW(self.handle, name_w.as_ptr(), ptr::null(), &mut ty, data_ptr, &mut written)
            };
            if status == ERROR_MORE_DATA || (status == ERROR_SUCCESS && (written as usize) > buf.len()) {
                buf.resize(written as usize, 0);
                continue;
            }
            check_win32(status)?;
            buf.truncate(written as usize);
            return Ok(RegValue { ty, bytes: buf });
        }
    }

    /// Reads raw bytes of a registry value regardless of its `REG_*` type.
    #[inline]
    pub fn get_bytes(&self, name: &str) -> RegResult<Vec<u8>> {
        self.get_value(name).map(|v| v.bytes)
    }

    /// Reads a `REG_DWORD` value as `u32`.
    pub fn get_u32(&self, name: &str) -> RegResult<u32> {
        let val = self.get_value(name)?;
        if val.ty != REG_DWORD || val.bytes.len() != 4 {
            return Err(HResult::from_win32(ERROR_INVALID_DATA));
        }
        Ok(u32::from_le_bytes([val.bytes[0], val.bytes[1], val.bytes[2], val.bytes[3]]))
    }

    /// Reads a `REG_SZ` or `REG_EXPAND_SZ` value as a UTF-8 `String`.
    pub fn get_string(&self, name: &str) -> RegResult<String> {
        let val = self.get_value(name)?;
        if val.ty != REG_SZ && val.ty != REG_EXPAND_SZ {
            return Err(HResult::from_win32(ERROR_INVALID_DATA));
        }
        let wide = bytes_to_wide(&val.bytes)?;
        let end = wide.iter().position(|&u| u == 0).unwrap_or(wide.len());
        Ok(String::from_utf16_lossy(&wide[..end]))
    }

    /// Reads a `REG_MULTI_SZ` value as a list of UTF-8 strings.
    pub fn get_multi_string(&self, name: &str) -> RegResult<Vec<String>> {
        let val = self.get_value(name)?;
        if val.ty != REG_MULTI_SZ {
            return Err(HResult::from_win32(ERROR_INVALID_DATA));
        }
        let wide = bytes_to_wide(&val.bytes)?;
        let mut out = Vec::new();
        for part in wide.split(|&u| u == 0) {
            if part.is_empty() {
                break;
            }
            out.push(String::from_utf16_lossy(part));
        }
        Ok(out)
    }

    /// Writes raw bytes with an explicit Win32 `REG_*` type tag.
    pub fn set_bytes(&self, name: &str, ty: REG_VALUE_TYPE, data: &[u8]) -> RegResult<()> {
        let name_w = to_wide_nul(name)?;
        let len = u32::try_from(data.len())
            .map_err(|_| HResult::from_win32(ERROR_INVALID_PARAMETER))?;
        let ptr = if data.is_empty() { ptr::null() } else { data.as_ptr() };
        // SAFETY: `self.handle` is valid, `name_w` is NUL-terminated, and `ptr` has `len` bytes.
        let status = unsafe { RegSetValueExW(self.handle, name_w.as_ptr(), 0, ty, ptr, len) };
        check_win32(status)
    }

    /// Writes a `REG_DWORD` value.
    #[inline]
    pub fn set_u32(&self, name: &str, value: u32) -> RegResult<()> {
        self.set_bytes(name, REG_DWORD, &value.to_le_bytes())
    }

    /// Writes a `REG_SZ` string value.
    pub fn set_string(&self, name: &str, value: &str) -> RegResult<()> {
        let wide = to_wide_nul(value)?;
        let mut bytes = Vec::with_capacity(wide.len() * 2);
        for u in wide {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        self.set_bytes(name, REG_SZ, &bytes)
    }

    /// Deletes a named value from this key.
    pub fn delete_value(&self, name: &str) -> RegResult<()> {
        let name_w = to_wide_nul(name)?;
        // SAFETY: `self.handle` is a valid `HKEY` and `name_w` is NUL-terminated.
        check_win32(unsafe { RegDeleteValueW(self.handle, name_w.as_ptr()) })
    }

    /// Alias for [`Self::delete_value`].
    #[inline]
    pub fn remove_value(&self, name: &str) -> RegResult<()> {
        self.delete_value(name)
    }

    /// Recursively deletes a subkey and all of its descendants via `RegDeleteTreeW`.
    pub fn delete_tree(&self, subkey: &str) -> RegResult<()> {
        let subkey_w = to_wide_nul(subkey)?;
        // SAFETY: `self.handle` is a valid `HKEY` and `subkey_w` is NUL-terminated.
        check_win32(unsafe { RegDeleteTreeW(self.handle, subkey_w.as_ptr()) })
    }

    /// Alias for [`Self::delete_tree`].
    #[inline]
    pub fn remove_tree(&self, subkey: &str) -> RegResult<()> {
        self.delete_tree(subkey)
    }

    /// Deletes an empty direct subkey via `RegDeleteKeyW`.
    pub fn delete_key(&self, subkey: &str) -> RegResult<()> {
        let subkey_w = to_wide_nul(subkey)?;
        // SAFETY: `self.handle` is a valid `HKEY` and `subkey_w` is NUL-terminated.
        check_win32(unsafe { RegDeleteKeyW(self.handle, subkey_w.as_ptr()) })
    }

    /// Alias for [`Self::delete_key`].
    #[inline]
    pub fn remove_key(&self, subkey: &str) -> RegResult<()> {
        self.delete_key(subkey)
    }

    /// Returns `true` when this key has zero subkeys and zero values (zero heap allocations).
    pub fn is_empty(&self) -> RegResult<bool> {
        let info = self.query_info()?;
        Ok(info.subkeys == 0 && info.values == 0)
    }

    /// Enumerates all direct subkey names under this key.
    pub fn subkey_names(&self) -> RegResult<Vec<String>> {
        let info = self.query_info()?;
        let mut buf = vec![0u16; (info.max_subkey_len as usize).saturating_add(2).max(256)];
        let (mut names, mut index) = (Vec::with_capacity(info.subkeys as usize), 0u32);
        loop {
            let mut len = buf.len() as u32;
            // SAFETY: `buf` has `len` writable UTF-16 code units.
            let status = unsafe {
                RegEnumKeyExW(
                    self.handle,
                    index,
                    buf.as_mut_ptr(),
                    &mut len,
                    ptr::null(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            if status == ERROR_NO_MORE_ITEMS {
                return Ok(names);
            }
            if status == ERROR_MORE_DATA {
                buf.resize(buf.len().saturating_mul(2), 0);
                continue;
            }
            check_win32(status)?;
            names.push(String::from_utf16_lossy(&buf[..len as usize]));
            index += 1;
        }
    }

    /// Enumerates all value names directly under this key.
    pub fn value_names(&self) -> RegResult<Vec<String>> {
        let info = self.query_info()?;
        let mut buf = vec![0u16; (info.max_value_name_len as usize).saturating_add(2).max(256)];
        let (mut names, mut index) = (Vec::with_capacity(info.values as usize), 0u32);
        loop {
            let mut len = buf.len() as u32;
            // SAFETY: `buf` has `len` writable UTF-16 code units.
            let status = unsafe {
                RegEnumValueW(
                    self.handle,
                    index,
                    buf.as_mut_ptr(),
                    &mut len,
                    ptr::null(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            if status == ERROR_NO_MORE_ITEMS {
                return Ok(names);
            }
            if status == ERROR_MORE_DATA {
                buf.resize(buf.len().saturating_mul(2), 0);
                continue;
            }
            check_win32(status)?;
            names.push(String::from_utf16_lossy(&buf[..len as usize]));
            index += 1;
        }
    }
}

impl Drop for RegKey {
    #[inline]
    fn drop(&mut self) {
        if self.owned && !self.handle.is_null() {
            // SAFETY: `self.handle` is an owned non-null `HKEY` opened/created by this `RegKey`.
            unsafe { RegCloseKey(self.handle) };
        }
    }
}

#[cfg(test)]
#[path = "win_reg_tests.rs"]
mod tests;