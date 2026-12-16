//! Win32/COM `GUID` and `HRESULT` value types.

#![allow(unsafe_code)]

use core::fmt;
use core::mem::{align_of, size_of};
use core::ptr;
use windows_sys::Win32::System::Diagnostics::Debug::{
    FORMAT_MESSAGE_FROM_SYSTEM, FORMAT_MESSAGE_IGNORE_INSERTS, FormatMessageW,
};

/// 128-bit COM/WinRT GUID with exact Win32 `GUID` ABI layout.
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

const _: () = {
    assert!(size_of::<Guid>() == size_of::<windows_sys::core::GUID>());
    assert!(align_of::<Guid>() == align_of::<windows_sys::core::GUID>());
};

impl Guid {
    /// Constructs a GUID from its four standard RFC 4122 / Win32 fields.
    #[inline]
    pub const fn from_values(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> Self {
        Self { data1, data2, data3, data4 }
    }

    /// Constructs a GUID from a big-endian 128-bit literal (e.g. `0x0000010e_0000_0000_c000_000000000046`).
    #[inline]
    pub const fn from_u128(uuid: u128) -> Self {
        Self {
            data1: (uuid >> 96) as u32,
            data2: ((uuid >> 80) & 0xffff) as u16,
            data3: ((uuid >> 64) & 0xffff) as u16,
            data4: (uuid as u64).to_be_bytes(),
        }
    }

    /// Converts this GUID back to its 128-bit canonical integer representation.
    #[inline]
    pub const fn to_u128(self) -> u128 {
        ((self.data1 as u128) << 96)
            | ((self.data2 as u128) << 80)
            | ((self.data3 as u128) << 64)
            | (u64::from_be_bytes(self.data4) as u128)
    }

    /// Converts to `windows_sys::core::GUID`.
    #[inline]
    pub const fn to_sys(self) -> windows_sys::core::GUID {
        windows_sys::core::GUID {
            data1: self.data1,
            data2: self.data2,
            data3: self.data3,
            data4: self.data4,
        }
    }

    /// Converts from `windows_sys::core::GUID`.
    #[inline]
    pub const fn from_sys(guid: windows_sys::core::GUID) -> Self {
        Self {
            data1: guid.data1,
            data2: guid.data2,
            data3: guid.data3,
            data4: guid.data4,
        }
    }
}

impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{{{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}}}",
            self.data1,
            self.data2,
            self.data3,
            self.data4[0],
            self.data4[1],
            self.data4[2],
            self.data4[3],
            self.data4[4],
            self.data4[5],
            self.data4[6],
            self.data4[7],
        )
    }
}

impl fmt::Debug for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Transparent wrapper around a Win32/COM `HRESULT` (`i32`).
#[repr(transparent)]
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct HResult(pub i32);

/// Result type for COM, WinRT, and Windows Registry calls.
pub type ComResult<T> = Result<T, HResult>;

impl HResult {
    pub const S_OK: Self = Self(0);
    pub const S_FALSE: Self = Self(1);
    pub const E_UNEXPECTED: Self = Self(0x8000_FFFF_u32 as i32);
    pub const E_NOTIMPL: Self = Self(0x8000_4001_u32 as i32);
    pub const E_NOINTERFACE: Self = Self(0x8000_4002_u32 as i32);
    pub const E_POINTER: Self = Self(0x8000_4003_u32 as i32);
    pub const E_ABORT: Self = Self(0x8000_4004_u32 as i32);
    pub const E_FAIL: Self = Self(0x8000_4005_u32 as i32);
    pub const E_ACCESSDENIED: Self = Self(0x8007_0005_u32 as i32);
    pub const E_OUTOFMEMORY: Self = Self(0x8007_000E_u32 as i32);
    pub const E_INVALIDARG: Self = Self(0x8007_0057_u32 as i32);
    pub const RPC_E_CHANGED_MODE: Self = Self(0x8001_0106_u32 as i32);
    pub const CLASS_E_NOAGGREGATION: Self = Self(0x8004_0110_u32 as i32);
    pub const CO_E_NOTINITIALIZED: Self = Self(0x8004_01F0_u32 as i32);

    /// Returns `true` when `SUCCEEDED(hr)` (`hr >= 0`).
    #[inline]
    pub const fn is_ok(self) -> bool {
        self.0 >= 0
    }

    /// Returns `true` when `FAILED(hr)` (`hr < 0`).
    #[inline]
    pub const fn is_err(self) -> bool {
        self.0 < 0
    }

    /// Converts a non-negative `HRESULT` into `Ok(())` and a negative one into `Err(self)`.
    #[inline]
    pub const fn ok(self) -> ComResult<()> {
        if self.0 >= 0 { Ok(()) } else { Err(self) }
    }

    /// Converts a non-negative `HRESULT` into `Ok(value)` and a negative one into `Err(self)`.
    #[inline]
    pub fn ok_or<T>(self, value: T) -> ComResult<T> {
        if self.0 >= 0 { Ok(value) } else { Err(self) }
    }

    /// Returns the raw `i32` HRESULT code.
    #[inline]
    pub const fn code(self) -> i32 {
        self.0
    }

    /// Encodes a Win32 error code using the standard `HRESULT_FROM_WIN32` rule.
    #[inline]
    pub const fn from_win32(err: u32) -> Self {
        if err == 0 {
            Self::S_OK
        } else if (err as i32) <= 0 {
            Self(err as i32)
        } else {
            Self(((err & 0x0000_FFFF) | 0x8007_0000) as i32)
        }
    }

    /// Formats the system error message for this `HRESULT`, if Windows knows one.
    pub fn message(self) -> Option<String> {
        let mut buf = [0u16; 512];
        // SAFETY: `buf` is a valid writable UTF-16 buffer of `buf.len()` code units.
        let len = unsafe {
            FormatMessageW(
                FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS,
                ptr::null(),
                self.0 as u32,
                0,
                buf.as_mut_ptr(),
                buf.len() as u32,
                ptr::null(),
            )
        };
        if len == 0 {
            return None;
        }
        let text = String::from_utf16_lossy(&buf[..len as usize]);
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }
}

impl fmt::Debug for HResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HResult(0x{:08X})", self.0 as u32)
    }
}

impl fmt::Display for HResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(msg) = self.message() {
            write!(f, "0x{:08X}: {msg}", self.0 as u32)
        } else {
            write!(f, "0x{:08X}", self.0 as u32)
        }
    }
}

impl std::error::Error for HResult {}