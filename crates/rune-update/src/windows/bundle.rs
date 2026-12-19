//! Windows bundle identity (`BundleId`), handle-bound SHA-256 hashing, 128-bit `FileIdInfo`
//! tracking (with `win_disable_file_id_info` fault hook simulating FAT32/exFAT), and process exit
//! probing.

use std::io::Read as _;
use std::os::windows::{
    fs::{MetadataExt as _, OpenOptionsExt as _},
    io::AsRawHandle as _,
};
use std::path::{Path, PathBuf};
use std::{fs, io};

use crate::crypto::{DigestProvider, ShaDigestProvider, hash_reader_sha256};
use rune_win32::Win32::{
    Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0},
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_ID_INFO, FILE_READ_ATTRIBUTES, FileIdInfo, GetFileInformationByHandleEx,
    },
    System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
};

pub use super::warm::{StandbyWarmGuard, warm_standby_image_pages};
pub use crate::tx::windows::remove_file_safe;

/// `FaultSite::Custom` key forcing `file_id_128` to return `None` (simulating FAT32 / exFAT).
pub const FAULT_WIN_DISABLE_FILE_ID_INFO: &str = "win_disable_file_id_info";

/// Identifies a verified Windows bundle across same-volume renames on NTFS, ReFS (128-bit
/// `FileIdInfo`), and filesystems without stable file IDs (`exe_len` + `exe_sha256`, plus
/// optional companion `dll_len` + `dll_sha256` for packaged thin-launcher builds).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BundleId {
    pub file_id: Option<String>,
    pub exe_len: u64,
    pub exe_sha256: String,
    pub dll_len: Option<u64>,
    pub dll_sha256: Option<String>,
}

impl BundleId {
    /// Serializes this bundle identity to compact UTF-8 JSON.
    pub fn to_json_string(&self) -> Result<String, String> {
        crate::json::to_string(self)
    }

    /// Parses a [`BundleId`] from a UTF-8 JSON string (accepting legacy 3-field `v1` records).
    pub fn from_json_str(json: &str) -> Result<Self, String> {
        crate::json::from_str(json)
    }
}

/// Computes the full [`BundleId`] of `dir` for `exe_name` and optional `companion_dll`.
pub fn identify(dir: &Path, exe_name: &str, companion_dll: Option<&str>) -> io::Result<BundleId> {
    identify_with(dir, exe_name, companion_dll, &ShaDigestProvider)
}

/// Like [`identify`], hashing binaries through `digest`.
pub fn identify_with(
    dir: &Path, exe_name: &str, companion_dll: Option<&str>, digest: &dyn DigestProvider,
) -> io::Result<BundleId> {
    let dir_meta = fs::symlink_metadata(dir)?;
    if dir_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !dir_meta.is_dir() {
        return Err(io::Error::other(
            "bundle directory is missing or a reparse point",
        ));
    }
    let exe = dir.join(exe_name);
    let meta = fs::symlink_metadata(&exe)?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !meta.is_file() {
        return Err(io::Error::other(
            "bundle executable is missing or a reparse point",
        ));
    }
    let (exe_len, exe_sha256) = hash_file_with(&exe, digest)?;
    let (dll_path, dll_len, dll_sha256) = match companion_dll {
        Some(dll_name) => {
            let dll = dir.join(dll_name);
            match fs::symlink_metadata(&dll) {
                Ok(dll_meta) => {
                    if dll_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
                        || !dll_meta.is_file()
                    {
                        return Err(io::Error::other(
                            "bundle library is not a regular file or is a reparse point",
                        ));
                    }
                    let (len, sha) = hash_file_with(&dll, digest)?;
                    (Some(dll), Some(len), Some(sha))
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => (None, None, None),
                Err(e) => return Err(e),
            }
        }
        None => (None, None, None),
    };
    let file_id = bundle_file_id(dir, &exe, dll_path.as_deref());
    Ok(BundleId { file_id, exe_len, exe_sha256, dll_len, dll_sha256 })
}

/// Strict bundle identity verification (never accepts a legacy pre-DLL receipt for a thin-launcher
/// bundle carrying a companion DLL).
pub fn matches_id(
    dir: &Path, exe_name: &str, companion_dll: Option<&str>, expected: &BundleId,
) -> bool {
    matches_id_inner(dir, exe_name, companion_dll, expected, None, &ShaDigestProvider)
}

/// Like [`matches_id`], hashing binaries through `digest` when falling back from `file_id`.
pub fn matches_id_with(
    dir: &Path, exe_name: &str, companion_dll: Option<&str>, expected: &BundleId,
    digest: &dyn DigestProvider,
) -> bool {
    matches_id_inner(dir, exe_name, companion_dll, expected, None, digest)
}

/// Like [`matches_id`], but permits a legacy pre-DLL receipt (`dll_len == None && dll_sha256 == None`)
/// to match a thin-launcher directory when the companion DLL's PE version positively equals
/// `expected_version`.
pub fn matches_id_for_version(
    dir: &Path, exe_name: &str, companion_dll: Option<&str>, expected: &BundleId,
    expected_version: &str,
) -> bool {
    matches_id_inner(dir, exe_name, companion_dll, expected, Some(expected_version), &ShaDigestProvider)
}

/// Like [`matches_id_for_version`], hashing binaries through `digest`.
pub fn matches_id_for_version_with(
    dir: &Path, exe_name: &str, companion_dll: Option<&str>, expected: &BundleId,
    expected_version: &str, digest: &dyn DigestProvider,
) -> bool {
    matches_id_inner(dir, exe_name, companion_dll, expected, Some(expected_version), digest)
}

fn normalize_version(v: &str) -> &str {
    let trimmed = v.trim();
    trimmed.strip_prefix('v').unwrap_or(trimmed)
}

fn matches_id_inner(
    dir: &Path, exe_name: &str, companion_dll: Option<&str>, expected: &BundleId,
    expected_version: Option<&str>, digest: &dyn DigestProvider,
) -> bool {
    let exe = dir.join(exe_name);
    let Ok(dir_meta) = fs::symlink_metadata(dir) else {
        return false;
    };
    let Ok(exe_meta) = fs::symlink_metadata(&exe) else {
        return false;
    };
    if (dir_meta.file_attributes() | exe_meta.file_attributes()) & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || !dir_meta.is_dir()
        || !exe_meta.is_file()
    {
        return false;
    }
    if expected.exe_len != 0 && exe_meta.len() != expected.exe_len {
        return false;
    }

    let dll_path = companion_dll.map(|name| dir.join(name));
    let dll_meta = match dll_path.as_deref() {
        Some(dll) => match fs::symlink_metadata(dll) {
            Ok(m) => {
                if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !m.is_file() {
                    return false;
                }
                Some(m)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(_) => return false,
        },
        None => None,
    };

    let expects_dll = expected.dll_len.is_some() || expected.dll_sha256.is_some();
    if expects_dll {
        let Some(dm) = &dll_meta else {
            return false;
        };
        if let Some(want_len) = expected.dll_len
            && dm.len() != want_len
        {
            return false;
        }
    }

    // A legacy pre-DLL receipt cannot match a thin-launcher bundle on `exe_sha256` alone because
    // thin-launcher `.exe` binaries are frozen across releases: require the companion DLL's PE
    // version to positively match `expected_version`.
    let legacy_thin = !expects_dll && dll_meta.is_some();
    let legacy_version_ok = || {
        let Some(want_ver) = expected_version
            .map(normalize_version)
            .filter(|v| !v.is_empty())
        else {
            return false;
        };
        read_bundle_version(dir, exe_name, companion_dll)
            .as_deref()
            .map(normalize_version)
            == Some(want_ver)
    };

    if let Some(want) = &expected.file_id {
        let live_dll = dll_meta.is_some().then_some(dll_path.as_deref()).flatten();
        if !legacy_thin && bundle_file_id(dir, &exe, live_dll).as_ref() == Some(want) {
            return true;
        }
        if legacy_thin
            && (bundle_file_id(dir, &exe, live_dll).as_ref() == Some(want)
                || bundle_file_id(dir, &exe, None).as_ref() == Some(want))
            && legacy_version_ok()
        {
            return true;
        }
    }

    if expected.exe_sha256.is_empty()
        || !hash_file_with(&exe, digest)
            .is_ok_and(|(len, sha)| len == expected.exe_len && sha == expected.exe_sha256)
    {
        return false;
    }
    if legacy_thin {
        return legacy_version_ok();
    }
    if !expects_dll {
        return true;
    }
    let Some(dll) = dll_path.as_deref() else {
        return false;
    };
    let Some(want_dll_len) = expected.dll_len else {
        return false;
    };
    let Some(want_dll_sha) = expected.dll_sha256.as_deref().filter(|s| !s.is_empty()) else {
        return false;
    };
    hash_file_with(dll, digest).is_ok_and(|(len, sha)| len == want_dll_len && sha == want_dll_sha)
}

/// Computes the 2- or 3-segment `file_id` (`dir/exe` or `dir/exe/dll`) currently on disk.
pub fn current_file_id(dir: &Path, exe_name: &str, companion_dll: Option<&str>) -> Option<String> {
    let exe = dir.join(exe_name);
    let dll_path = match companion_dll {
        Some(name) => {
            let dll = dir.join(name);
            match fs::symlink_metadata(&dll) {
                Ok(m) if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 && m.is_file() => {
                    Some(dll)
                }
                Ok(_) => return None,
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(_) => return None,
            }
        }
        None => None,
    };
    bundle_file_id(dir, &exe, dll_path.as_deref())
}

fn bundle_file_id(dir: &Path, exe: &Path, dll: Option<&Path>) -> Option<String> {
    let dir_id = file_id_128(dir)?;
    let exe_id = file_id_128(exe)?;
    match dll {
        Some(dll) => Some(format!("{dir_id}/{exe_id}/{}", file_id_128(dll)?)),
        None => Some(format!("{dir_id}/{exe_id}")),
    }
}

pub(crate) fn file_id_128_of(path: &Path) -> Option<String> {
    file_id_128(path)
}

#[allow(unsafe_code)]
fn file_id_128(path: &Path) -> Option<String> {
    #[cfg(any(test, feature = "test-hooks"))]
    if crate::fault::check_site(&crate::fault::FaultSite::Custom(
        FAULT_WIN_DISABLE_FILE_ID_INFO.to_owned(),
    ))
    .is_some()
    {
        return None;
    }

    let f = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    let mut info = std::mem::MaybeUninit::<FILE_ID_INFO>::uninit();
    // SAFETY: `f` is a valid open handle and `FILE_ID_INFO` matches `FileIdInfo`.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            f.as_raw_handle(),
            FileIdInfo,
            info.as_mut_ptr().cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    // SAFETY: `GetFileInformationByHandleEx` succeeded and initialized `info`.
    let info = unsafe { info.assume_init() };
    if info.FileId.Identifier == [0u8; 16] {
        return None;
    }
    let hex = crate::model::encode_hex(&info.FileId.Identifier);
    Some(format!("{:016x}:{hex}", info.VolumeSerialNumber))
}

/// Handle-bound SHA-256 hash of a regular non-reparse file (`FILE_FLAG_OPEN_REPARSE_POINT`).
pub fn hash_file(path: &Path) -> io::Result<(u64, String)> {
    hash_file_with(path, &ShaDigestProvider)
}

/// Like [`hash_file`], hashing through `digest`.
pub fn hash_file_with(path: &Path, digest: &dyn DigestProvider) -> io::Result<(u64, String)> {
    let mut f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = f.metadata()?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !meta.is_file() {
        return Err(io::Error::other(
            "bundle binary is not a regular file or is a reparse point",
        ));
    }
    let mut buf = [0u8; 64 * 1024];
    let (total, sum) = hash_reader_sha256(&mut f, digest, &mut buf)?;
    Ok((total, crate::model::encode_hex(&sum)))
}

/// Returns `true` only once `pid` has exited (`WAIT_OBJECT_0` or `ERROR_INVALID_PARAMETER`).
#[allow(unsafe_code)]
pub fn process_gone(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: queries synchronization state only and closes the handle once before returning.
    let h = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if h.is_null() {
        return io::Error::last_os_error().raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32);
    }
    // SAFETY: `h` is a valid owned `PROCESS_SYNCHRONIZE` handle closed right after waiting.
    let done = unsafe { WaitForSingleObject(h, 0) == WAIT_OBJECT_0 };
    // SAFETY: `h` is owned by this function and closed once.
    unsafe { CloseHandle(h) };
    done
}

/// Reads the bundle's PE version (checking `companion_dll` ahead of `exe_name`), delegating to
/// [`crate::win_install::bundle_version`] when `win-install` is enabled.
#[cfg(feature = "win-install")]
pub fn read_bundle_version(
    dir: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
) -> Option<String> {
    crate::win_install::bundle_version(dir, exe_name, companion_dll)
}

#[cfg(not(feature = "win-install"))]
pub fn read_bundle_version(
    dir: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
) -> Option<String> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt as _;

    #[allow(unsafe_code)]
    #[link(name = "version")]
    unsafe extern "system" {
        fn GetFileVersionInfoSizeW(file: *const u16, handle: *mut u32) -> u32;
        fn GetFileVersionInfoW(file: *const u16, handle: u32, len: u32, data: *mut c_void) -> i32;
        fn VerQueryValueW(
            block: *const c_void,
            sub_block: *const u16,
            buffer: *mut *const c_void,
            len: *mut u32,
        ) -> i32;
    }

    #[allow(unsafe_code)]
    fn query_bytes<'a>(data: &'a [u8], sub_block: &str, unit_bytes: usize) -> Option<&'a [u8]> {
        let query: Vec<u16> = sub_block.encode_utf16().chain([0]).collect();
        let mut ptr: *const c_void = core::ptr::null();
        let mut len = 0u32;
        // SAFETY: `data` is initialized by `GetFileVersionInfoW` and `query` is NUL-terminated.
        if unsafe {
            VerQueryValueW(
                data.as_ptr().cast(),
                query.as_ptr(),
                &raw mut ptr,
                &raw mut len,
            )
        } == 0
            || ptr.is_null()
            || len == 0
        {
            return None;
        }
        let base = data.as_ptr().addr();
        let start = ptr.addr();
        let byte_len = (len as usize).checked_mul(unit_bytes)?;
        if start < base || start.checked_add(byte_len)? > base.checked_add(data.len())? {
            return None;
        }
        Some(&data[start - base..start - base + byte_len])
    }

    fn query_translations(data: &[u8]) -> Vec<(u16, u16)> {
        let Some(raw) = query_bytes(data, r"\VarFileInfo\Translation", 1) else {
            return Vec::new();
        };
        raw.chunks_exact(4)
            .map(|c| {
                (
                    u16::from_le_bytes([c[0], c[1]]),
                    u16::from_le_bytes([c[2], c[3]]),
                )
            })
            .collect()
    }

    #[allow(unsafe_code)]
    fn read_pe(path: &Path) -> Option<String> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut dummy = 0u32;
        // SAFETY: `wide` is NUL-terminated UTF-16 and `dummy` is writable.
        let size = unsafe { GetFileVersionInfoSizeW(wide.as_ptr(), &raw mut dummy) };
        if size == 0 || size > 4 * 1024 * 1024 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        // SAFETY: `wide` is NUL-terminated and `data` owns `size` writable bytes.
        if unsafe { GetFileVersionInfoW(wide.as_ptr(), 0, size, data.as_mut_ptr().cast()) } == 0 {
            return None;
        }
        let mut langs = query_translations(&data);
        if !langs.contains(&(0x0409, 0x04B0)) {
            langs.push((0x0409, 0x04B0));
        }
        for (lang, cp) in langs {
            for field in ["ProductVersion", "FileVersion"] {
                let sub = format!(r"\StringFileInfo\{lang:04x}{cp:04x}\{field}");
                let Some(slice) = query_bytes(&data, &sub, 2) else {
                    continue;
                };
                let units: Vec<u16> = slice
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                let nul = units.iter().position(|&u| u == 0).unwrap_or(units.len());
                if let Ok(text) = String::from_utf16(&units[..nul]) {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_owned());
                    }
                }
            }
        }
        None
    }

    let dir_meta = fs::symlink_metadata(dir).ok()?;
    if dir_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !dir_meta.is_dir() {
        return None;
    }
    if let Some(dll_name) = companion_dll {
        let dll = dir.join(dll_name);
        match fs::symlink_metadata(&dll) {
            Ok(m) if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 && m.is_file() => {
                return read_pe(&dll);
            }
            Ok(_) => return None,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    let exe = dir.join(exe_name);
    let m = fs::symlink_metadata(&exe).ok()?;
    if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !m.is_file() {
        return None;
    }
    read_pe(&exe)
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Runs `<exe> --version` and verifies its stdout banner against `expected_version` and
/// `build_channel` (`R-04` / `R-17`).
pub fn verify_version_banner(
    exe: &Path,
    app_slug: &str,
    app_name: &str,
    expected_version: &str,
    build_channel: crate::model::BuildChannel,
) -> Result<(), String> {
    verify_version_banner_with_options(
        exe,
        app_slug,
        app_name,
        expected_version,
        build_channel,
        false,
    )
}

/// Runs `<exe> --version` and verifies its stdout banner against `expected_version`, optionally
/// permitting any non-empty parenthesized channel when `allow_any_channel` is `true` (used when
/// `WindowsPublisherPolicy::Disabled` permits cross-channel local/dev testing).
pub fn verify_version_banner_with_options(
    exe: &Path,
    app_slug: &str,
    app_name: &str,
    expected_version: &str,
    build_channel: crate::model::BuildChannel,
    allow_any_channel: bool,
) -> Result<(), String> {
    use std::os::windows::process::CommandExt as _;
    use std::process::{Command, Stdio};

    let mut child = Command::new(exe)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("could not run {} --version: {e}", exe.display()))?;
    let began = rune_core::time::now();
    let budget = std::time::Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return Err(format!("{} --version exited with {status}", exe.display()));
                }
                let mut raw = String::new();
                if let Some(mut stdout) = child.stdout.take() {
                    stdout.read_to_string(&mut raw).ok();
                }
                let reported = raw.trim();
                let ch = build_channel.as_str();
                let expected_slug = format!("{app_slug} {expected_version} ({ch})");
                let expected_name = format!("{app_name} {expected_version} ({ch})");
                if reported == expected_slug || reported == expected_name {
                    return Ok(());
                }
                if allow_any_channel {
                    let any_ch = |prefix: &str| {
                        reported
                            .strip_prefix(prefix)
                            .and_then(|rest| rest.strip_suffix(')'))
                            .is_some_and(|c| !c.is_empty() && !c.contains(['(', ')']))
                    };
                    if any_ch(&format!("{app_slug} {expected_version} ("))
                        || any_ch(&format!("{app_name} {expected_version} ("))
                    {
                        return Ok(());
                    }
                }
                return Err(format!(
                    "reconstructed binary reported '{reported}', expected '{expected_slug}'"
                ));
            }
            Ok(None) if rune_core::time::now().saturating_duration_since(began) >= budget => {
                child.kill().ok();
                child.wait().ok();
                return Err(format!("{} --version timed out", exe.display()));
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
            Err(e) => return Err(format!("waiting on {} --version: {e}", exe.display())),
        }
    }
}

/// Flushes every `.exe` and `.dll` under `dir` to disk so subsequent image loads avoid stalls.
pub fn flush(dir: &Path) {
    let mut files = Vec::new();
    binaries(dir, &mut files);
    for path in &files {
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .and_then(|file| file.sync_all())
            .ok();
    }
}

/// Warms a staged executable (and its companion DLL) by running `<exe> --version` once (10 s cap).
pub fn first_start(exe: &Path) {
    use std::os::windows::process::CommandExt as _;
    use std::process::{Command, Stdio};

    let Ok(mut child) = Command::new(exe)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    else {
        return;
    };
    let began = rune_core::time::now();
    let budget = std::time::Duration::from_secs(10);
    loop {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        if rune_core::time::now().saturating_duration_since(began) >= budget {
            child.kill().ok();
            child.wait().ok();
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

pub(super) const MAX_BUNDLE_ENTRIES: usize = 32_768;

pub(super) fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

pub(super) fn has_binary_ext(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        let e = e.trim();
        e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("dll")
    })
}

pub(super) fn reparse_err(path: &Path) -> String {
    format!("refusing symlink or reparse point: {}", path.display())
}

pub(super) fn ensure_real_dir(path: &Path, label: &str) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("could not inspect {label} {}: {e}", path.display()))?;
    if is_reparse_or_symlink(&meta) {
        return Err(reparse_err(path));
    }
    if !meta.is_dir() {
        return Err(format!("{label} is not a directory: {}", path.display()));
    }
    Ok(())
}

pub(super) fn has_regular_file(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(m) if is_reparse_or_symlink(&m) => Err(reparse_err(path)),
        Ok(m) => Ok(m.is_file()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("could not inspect {}: {e}", path.display())),
    }
}

/// Iteratively validates a staged bundle tree and collects its regular `.exe` and `.dll` files.
pub(crate) fn validate_and_collect_binaries(root: &Path) -> Result<Vec<PathBuf>, String> {
    super::stage::validate_and_collect_binaries(root)
}

pub(crate) fn binaries(dir: &Path, out: &mut Vec<PathBuf>) {
    if ensure_real_dir(dir, "bundle directory").is_err() {
        return;
    }
    let mut stack = vec![dir.to_path_buf()];
    let mut seen = 0usize;
    while let Some(cur) = stack.pop() {
        let Ok(entries) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MAX_BUNDLE_ENTRIES {
                return;
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if is_reparse_or_symlink(&meta) {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() && has_binary_ext(&path) {
                out.push(path);
            }
        }
    }
}

/// Resolves `%SystemRoot%\System32\tar.exe`, falling back to `C:\Windows\System32\tar.exe`
/// when `system_root` is unset or empty.
pub fn tar_exe_path_from(system_root: Option<&std::ffi::OsStr>) -> std::path::PathBuf {
    system_root
        .filter(|v| !v.is_empty())
        .map_or_else(
            || std::path::PathBuf::from(r"C:\Windows"),
            std::path::PathBuf::from,
        )
        .join("System32")
        .join("tar.exe")
}

/// Unpacks a `.zip` archive into `into` using `overlay::extract_archive` when
/// `feature = "win-install"` is enabled, or `System32\tar.exe -xf -` plus validation otherwise.
pub(crate) fn unpack_zip(zip: &Path, into: &Path) -> Result<(), String> {
    #[cfg(feature = "win-install")]
    {
        crate::win_install::overlay::extract_archive(zip, into)
    }
    #[cfg(not(feature = "win-install"))]
    {
        use std::os::windows::process::CommandExt as _;
        use std::process::Command;

        ensure_real_dir(into, "unpack dir")?;
        let archive =
            fs::File::open(zip).map_err(|e| format!("could not open update archive: {e}"))?;
        let sys_root = std::env::var_os("SystemRoot");
        let tar = tar_exe_path_from(sys_root.as_deref());
        let out = Command::new(tar)
            .args(["-xf", "-"])
            .current_dir(into)
            .stdin(archive)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("failed to run tar.exe: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "could not unpack zip archive: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        validate_and_collect_binaries(into).map(|_| ())
    }
}

pub(crate) fn locate(unpacked: &Path, exe_name: &str) -> Result<PathBuf, String> {
    ensure_real_dir(unpacked, "unpacked dir")?;
    if has_regular_file(&unpacked.join(exe_name))? {
        return Ok(unpacked.to_path_buf());
    }
    let mut dirs = Vec::new();
    for entry in fs::read_dir(unpacked).map_err(|e| format!("could not read unpacked dir: {e}"))? {
        let path = entry
            .map_err(|e| format!("could not read unpacked entry: {e}"))?
            .path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| format!("could not inspect {}: {e}", path.display()))?;
        if is_reparse_or_symlink(&meta) {
            return Err(reparse_err(&path));
        }
        if meta.is_dir() {
            dirs.push(path);
        }
    }
    match dirs.as_slice() {
        [one] if has_regular_file(&one.join(exe_name))? => Ok(one.clone()),
        _ => Err(format!("the update archive has no {exe_name}")),
    }
}
