//! Cached operating system name and version across platforms.

use std::fmt;

/// Operating system name and version, read once per process by [`os_version`].
///
/// Formats as `"{name} {version}"` (for example `"macOS 26.2"`, `"Windows 10.0.26100"`,
/// `"Ubuntu 24.04"`, `"Android 15"`), or just `"{name}"` when there is no separate version string
/// (such as rolling-release Linux distributions like `"Arch Linux"`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct OsVersion {
    name: String,
    version: String,
    major: Option<u32>,
    minor: Option<u32>,
    patch: Option<u32>,
    build: Option<u32>,
}

impl OsVersion {
    #[cfg(any(all(unix, not(target_arch = "wasm32")), test))]
    fn from_dotted(name: impl Into<String>, version: impl Into<String>) -> Self {
        let version = version.into();
        let (major, minor, patch) = parse_dotted_version(&version);
        Self { name: name.into(), version, major, minor, patch, build: None }
    }

    /// Human-readable operating system name (for example `"macOS"`, `"iOS"`, `"Windows"`,
    /// `"Ubuntu"`, `"Android"`, or `"Linux"`).
    pub fn name(&self) -> &str { &self.name }

    /// Version string (for example `"26.2"`, `"10.0.26100"`, `"24.04"`, `"15"`, or `""`
    /// on rolling-release distributions with no `VERSION_ID`).
    pub fn version(&self) -> &str { &self.version }

    /// Parsed major version component, when the version begins with a number.
    pub const fn major(&self) -> Option<u32> { self.major }

    /// Parsed minor version component, when present.
    pub const fn minor(&self) -> Option<u32> { self.minor }

    /// Parsed patch version component, when present (for example `1` in `"15.4.1"`).
    ///
    /// On Windows, the third dotted number in `"{major}.{minor}.{build}"` is the OS build number
    /// exposed via [`Self::build`]; [`Self::patch`] is `None`.
    pub const fn patch(&self) -> Option<u32> { self.patch }

    /// Operating system build number (for example `26100` from `RtlGetVersion` on Windows),
    /// or `None` on platforms that do not report a numeric build number here.
    pub const fn build(&self) -> Option<u32> { self.build }
}

impl fmt::Display for OsVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.name.is_empty(), self.version.is_empty()) {
            (false, false) if contains_version_token(&self.name, &self.version) => {
                f.write_str(&self.name)
            }
            (false, false) => write!(f, "{} {}", self.name, self.version),
            (false, true) => f.write_str(&self.name),
            (true, false) => f.write_str(&self.version),
            (true, true) => Ok(()),
        }
    }
}

/// The host operating system name and version, queried once and cached for the process.
///
/// Subsequent calls return the cached `&'static OsVersion` with zero syscalls and zero allocations.
///
/// - macOS / iOS (and other Apple targets): `sysctlbyname("kern.osproductversion")`, except on
///   Apple simulators (`target_abi = "sim"`), which read `SIMULATOR_RUNTIME_VERSION` instead
///   because simulators share the macOS host kernel (returning `None` if unset, empty, or
///   unparseable rather than falling back to the host version).
/// - Windows: `RtlGetVersion` from `ntdll.dll` (major, minor, and build number regardless of
///   application manifest).
/// - Linux: `/etc/os-release` (falling back to `/usr/lib/os-release` and then `uname`).
/// - Android: `__system_property_get("ro.build.version.release")` (falling back to `uname`).
/// - Other non-Wasm Unix targets: `uname`.
/// - Web (`wasm32`) and other targets: `None`.
pub fn os_version() -> Option<&'static OsVersion> {
    #[cfg(any(target_vendor = "apple", windows, all(unix, not(target_arch = "wasm32"))))]
    {
        static OS_VERSION: std::sync::OnceLock<Option<OsVersion>> = std::sync::OnceLock::new();
        OS_VERSION.get_or_init(query_os_version).as_ref()
    }
    #[cfg(not(any(target_vendor = "apple", windows, all(unix, not(target_arch = "wasm32")))))]
    {
        None
    }
}

fn contains_version_token(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(needle) {
        let pos = start + rel;
        let end = pos + needle.len();
        let before_ok = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric();
        let after_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        let Some(ch) = haystack[pos..].chars().next() else {
            break;
        };
        start = pos + ch.len_utf8();
    }
    false
}

/// Parses up to three leading dotted numeric components (`major[.minor[.patch]]`) from a version
/// string such as `"26.2"`, `"15.4.1"`, `"24.04"`, or `"6.8.0-45-generic"`.
#[cfg(any(all(unix, not(target_arch = "wasm32")), test))]
pub(crate) fn parse_dotted_version(s: &str) -> (Option<u32>, Option<u32>, Option<u32>) {
    let s = s.trim();
    if s.is_empty() {
        return (None, None, None);
    }
    let mut parts = [None; 3];
    for (slot, raw) in parts.iter_mut().zip(s.split('.')) {
        let digit_len = raw.bytes().take_while(u8::is_ascii_digit).count();
        if digit_len == 0 {
            break;
        }
        let Ok(value) = raw[..digit_len].parse::<u32>() else {
            break;
        };
        *slot = Some(value);
        // Stop after a segment that carries a non-numeric suffix (for example "6.8-rc1.2").
        if digit_len < raw.len() {
            break;
        }
    }
    (parts[0], parts[1], parts[2])
}

#[cfg(any(target_vendor = "apple", test))]
pub(crate) fn from_apple_product_version(name: &str, raw: &str) -> Option<OsVersion> {
    let version = raw.trim();
    (!version.is_empty()).then(|| OsVersion::from_dotted(name, version))
}

#[cfg(any(windows, test))]
pub(crate) fn format_windows_version(major: u32, minor: u32, build: u32) -> OsVersion {
    OsVersion {
        name: String::from("Windows"),
        version: format!("{major}.{minor}.{build}"),
        major: Some(major),
        minor: Some(minor),
        patch: None,
        build: Some(build),
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_os_release(contents: &str) -> Option<OsVersion> {
    let (mut name, mut version_id, mut pretty_name) = (None, None, None);
    for line in contents.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "NAME" => name = non_empty(unquote_os_release_value(value)),
            "VERSION_ID" => version_id = non_empty(unquote_os_release_value(value)),
            "PRETTY_NAME" => pretty_name = non_empty(unquote_os_release_value(value)),
            _ => {}
        }
    }
    let (os_name, version) = match (name, version_id, pretty_name) {
        (Some(name), Some(ver), _) => (name, ver),
        (Some(_), None, Some(pretty)) => (pretty, String::new()),
        (Some(name), None, None) => (name, String::new()),
        (None, Some(ver), Some(pretty)) => (pretty, ver),
        (None, None, Some(pretty)) => (pretty, String::new()),
        (None, Some(ver), None) => (String::from("Linux"), ver),
        (None, None, None) => return None,
    };
    Some(OsVersion::from_dotted(os_name, version))
}

#[cfg(any(target_os = "linux", test))]
fn non_empty(s: String) -> Option<String> { (!s.is_empty()).then_some(s) }

/// Unquotes an `os-release(5)` assignment value using shell-compatible quoting rules:
/// - double-quoted: unescapes only `\"`, `\\`, `\$`, and `` \` `` (leaving other `\x` intact);
/// - single-quoted: literal bytes with no unescaping;
/// - unquoted: unescapes backslash-escaped characters (`\x` -> `x`).
#[cfg(any(target_os = "linux", test))]
fn unquote_os_release_value(raw: &str) -> String {
    let raw = raw.trim();
    if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some(esc @ ('"' | '\\' | '$' | '`')) => out.push(esc),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return out.trim().to_owned();
    }
    if let Some(inner) = raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return inner.trim().to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            } else {
                out.push('\\');
            }
        } else {
            out.push(c);
        }
    }
    out.trim().to_owned()
}

#[cfg(any(target_os = "android", test))]
pub(crate) fn from_android_release(raw: &str) -> Option<OsVersion> {
    let version = raw.trim();
    (!version.is_empty()).then(|| OsVersion::from_dotted("Android", version))
}

#[cfg(any(all(unix, not(target_vendor = "apple"), not(target_arch = "wasm32")), test))]
pub(crate) fn from_uname(sysname: &str, release: &str) -> Option<OsVersion> {
    let (name, version) = (sysname.trim(), release.trim());
    if name.is_empty() && version.is_empty() {
        return None;
    }
    Some(OsVersion::from_dotted(name, version))
}

#[cfg(target_vendor = "apple")]
const fn apple_os_name() -> &'static str {
    if cfg!(target_os = "macos") { "macOS" }
    else if cfg!(target_os = "ios") { "iOS" }
    else if cfg!(target_os = "tvos") { "tvOS" }
    else if cfg!(target_os = "watchos") { "watchOS" }
    else if cfg!(target_os = "visionos") { "visionOS" }
    else { "Darwin" }
}

/// Parses CoreSimulator's `SIMULATOR_RUNTIME_VERSION` value into an [`OsVersion`], returning
/// `None` when absent, blank, or not a sequence of dot-separated unsigned integers.
#[cfg(any(all(target_vendor = "apple", target_abi = "sim"), test))]
pub(crate) fn parse_simulator_runtime_version(name: &str, val: Option<&str>) -> Option<OsVersion> {
    let version = val?.trim();
    let valid = version.split('.').all(|part| {
        !part.is_empty()
            && part.bytes().all(|b| b.is_ascii_digit())
            && part.parse::<u32>().is_ok()
    });
    if !valid {
        return None;
    }
    from_apple_product_version(name, version)
}

#[cfg(all(target_vendor = "apple", target_abi = "sim"))]
fn query_os_version() -> Option<OsVersion> {
    // Apple simulators share the macOS host kernel, so `sysctlbyname("kern.osproductversion")`
    // reports the host macOS version (for example 15.x on macOS 15) instead of the simulated OS.
    // CoreSimulator sets `SIMULATOR_RUNTIME_VERSION`; returning `None` when it is unset, empty,
    // or unparseable avoids misreporting the host macOS version. `procwatch` has no Rune
    // dependencies, so it reads the environment variable directly.
    #[allow(clippy::disallowed_methods)]
    let raw = std::env::var("SIMULATOR_RUNTIME_VERSION").ok();
    parse_simulator_runtime_version(apple_os_name(), raw.as_deref())
}

#[cfg(all(target_vendor = "apple", not(target_abi = "sim")))]
fn parse_apple_sysctl_bytes(slice: &[u8]) -> Option<OsVersion> {
    if slice.is_empty() {
        return None;
    }
    let slice = slice.split(|&b| b == 0).next().unwrap_or(slice);
    from_apple_product_version(apple_os_name(), std::str::from_utf8(slice).ok()?)
}

#[cfg(all(target_vendor = "apple", not(target_abi = "sim")))]
#[allow(unsafe_code)]
fn query_os_version() -> Option<OsVersion> {
    const MAX_LEN: usize = 1024;
    let name = c"kern.osproductversion".as_ptr();
    let mut buf = [0u8; 64];
    let mut len = buf.len();
    // SAFETY: `sysctlbyname` writes at most `len` bytes into `buf` and updates `len`.
    let rc = unsafe {
        libc::sysctlbyname(name, buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0)
    };
    if rc == 0 {
        return parse_apple_sysctl_bytes(&buf[..len.min(buf.len())]);
    }
    if std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOMEM) {
        return None;
    }
    let mut needed = 0usize;
    // SAFETY: passing a null output pointer queries the required byte length into `needed`.
    let rc = unsafe {
        libc::sysctlbyname(name, std::ptr::null_mut(), &mut needed, std::ptr::null_mut(), 0)
    };
    if rc != 0 || needed == 0 || needed > MAX_LEN {
        return None;
    }
    let mut heap = vec![0u8; needed];
    let mut got = heap.len();
    // SAFETY: `heap` has `got` writable bytes; `sysctlbyname` writes at most `got` bytes.
    let rc = unsafe {
        libc::sysctlbyname(name, heap.as_mut_ptr().cast(), &mut got, std::ptr::null_mut(), 0)
    };
    if rc != 0 {
        return None;
    }
    parse_apple_sysctl_bytes(&heap[..got.min(heap.len())])
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn query_os_version() -> Option<OsVersion> {
    use std::ffi::c_void;

    /// Win32 `OSVERSIONINFOW` (`wdm.h` / `winnt.h`), as `RtlGetVersion` fills it.
    #[repr(C)]
    struct OsVersionInfoW {
        os_version_info_size: u32,
        major_version: u32,
        minor_version: u32,
        build_number: u32,
        platform_id: u32,
        csd_version: [u16; 128],
    }

    const _: () = assert!(std::mem::size_of::<OsVersionInfoW>() == 276);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(module_name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, proc_name: *const u8) -> Option<unsafe extern "system" fn() -> isize>;
    }

    // "ntdll.dll\0" in UTF-16.
    const NTDLL_W: [u16; 10] = [
        b'n' as u16, b't' as u16, b'd' as u16, b'l' as u16, b'l' as u16,
        b'.' as u16, b'd' as u16, b'l' as u16, b'l' as u16, 0,
    ];

    // SAFETY: `ntdll.dll` is mapped into every Win32 process; `GetModuleHandleW` takes a
    // NUL-terminated UTF-16 string and returns a handle valid for the process lifetime.
    // `RtlGetVersion` fills `OsVersionInfoW` sized by `os_version_info_size` and returns 0 on success.
    unsafe {
        let ntdll = GetModuleHandleW(NTDLL_W.as_ptr());
        if ntdll.is_null() {
            return None;
        }
        let get = GetProcAddress(ntdll, c"RtlGetVersion".as_ptr().cast())?;
        let get = std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            unsafe extern "system" fn(*mut OsVersionInfoW) -> i32,
        >(get);
        let mut info = OsVersionInfoW {
            os_version_info_size: std::mem::size_of::<OsVersionInfoW>() as u32,
            major_version: 0, minor_version: 0, build_number: 0, platform_id: 0,
            csd_version: [0; 128],
        };
        (get(&mut info) == 0).then(|| {
            format_windows_version(info.major_version, info.minor_version, info.build_number)
        })
    }
}

#[cfg(target_os = "linux")]
fn read_bounded_text(path: &str) -> Option<String> {
    use std::io::Read as _;
    const MAX_BYTES: u64 = 16 * 1024;
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(target_os = "linux")]
fn query_os_version() -> Option<OsVersion> {
    for path in ["/etc/os-release", "/usr/lib/os-release"] {
        if let Some(text) = read_bounded_text(path) {
            if let Some(os) = parse_os_release(&text) {
                return Some(os);
            }
        }
    }
    query_uname(None)
}

#[cfg(target_os = "android")]
#[allow(unsafe_code)]
fn query_os_version() -> Option<OsVersion> {
    use std::ffi::{c_char, c_int};
    const PROP_VALUE_MAX: usize = 92;
    unsafe extern "C" {
        fn __system_property_get(name: *const c_char, value: *mut c_char) -> c_int;
    }
    let mut buf: [c_char; PROP_VALUE_MAX] = [0; PROP_VALUE_MAX];
    // SAFETY: `"ro.build.version.release"` is NUL-terminated and `buf` holds `PROP_VALUE_MAX`
    // (`92`) `c_char` bytes as required by Bionic's `__system_property_get`.
    let len = unsafe { __system_property_get(c"ro.build.version.release".as_ptr(), buf.as_mut_ptr()) };
    if len > 0 {
        let count = (len as usize).min(buf.len());
        if let Some(os) = from_android_release(&c_chars_to_string(&buf[..count])) {
            return Some(os);
        }
    }
    query_uname(Some("Android"))
}

#[cfg(all(
    unix,
    not(target_arch = "wasm32"),
    not(any(target_vendor = "apple", target_os = "linux", target_os = "android"))
))]
fn query_os_version() -> Option<OsVersion> { query_uname(None) }

#[cfg(all(unix, not(target_vendor = "apple"), not(target_arch = "wasm32")))]
fn c_chars_to_string(buf: &[std::ffi::c_char]) -> String {
    let bytes: Vec<u8> = buf.iter().map(|c| c.to_ne_bytes()[0]).take_while(|&b| b != 0).collect();
    String::from_utf8_lossy(&bytes).trim().to_owned()
}

#[cfg(all(unix, not(target_vendor = "apple"), not(target_arch = "wasm32")))]
#[allow(unsafe_code)]
fn query_uname(override_name: Option<&str>) -> Option<OsVersion> {
    let mut info = std::mem::MaybeUninit::<libc::utsname>::zeroed();
    // SAFETY: `info` is a valid writable `libc::utsname` buffer.
    if unsafe { libc::uname(info.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: `info` was zero-initialized before the call and `libc::uname` returned 0.
    let info = unsafe { info.assume_init() };
    let sysname = override_name.map_or_else(|| c_chars_to_string(&info.sysname), str::to_owned);
    from_uname(&sysname, &c_chars_to_string(&info.release))
}

#[cfg(test)]
#[path = "os_version_tests.rs"]
mod tests;
