//! Conservative `.ready-*` / legacy `.staged` retention rules, shared `.<folder>.stage-receipt.json`
//! I/O, and reparse-safe PE version extraction (`bundle_version`).
//!
//! `bundle_version` reads `ProductVersion` / `FileVersion` from `companion_dll` first (failing
//! closed on reparse points or non-files, and falling back to `exe` ONLY on `ErrorKind::NotFound`).

use std::ffi::c_void;
use std::io::ErrorKind;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rune_win32::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, WAIT_OBJECT_0,
};
use rune_win32::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

const REPARSE: u32 = 0x0400;
/// Mirrors `tx::windows::inplace::STAGE_DRAINING_MARKER` so `win-install` builds without `local-tx`.
const STAGE_DRAINING_MARKER: &str = ".rune-stage-draining";

fn has_stage_draining_marker(dir: &Path) -> bool {
    !matches!(
        std::fs::symlink_metadata(dir.join(STAGE_DRAINING_MARKER)),
        Err(e) if e.kind() == ErrorKind::NotFound
    )
}

/// Minimum age before an unowned legacy `.ready-<sha256>` or `.staged` folder may be retired
/// without a PID tag (still requiring a positively parsed superseded version).
pub const LEGACY_READY_GRACE: Duration = Duration::from_secs(24 * 60 * 60);

/// Ownership parsed from the suffix after `.<folder>.ready-`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadyOwner {
    /// Modern PID-tagged stage: `<64-hex-sha256>-<pid>-<seq>`.
    Pid { pid: u32 },
    /// Legacy pre-PID stage: exact 64 ASCII hex digits (`<sha256>`).
    LegacySha,
    /// Unrecognized or malformed suffix: retained conservatively.
    Unknown,
}

/// Shared on-disk record of the active staged ready bundle beside `root`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageReceipt {
    pub dir: String,
    pub version: String,
    pub channel: Option<String>,
}

impl StageReceipt {
    /// Returns `true` when this receipt is compatible with `active_channel` (accepting legacy
    /// receipts with `channel: None` and refusing any receipt tagged for a different channel).
    pub fn matches_channel(&self, active_channel: &str) -> bool {
        match self.channel.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => true,
            Some(ch) => ch == active_channel.trim(),
        }
    }
}

/// Inputs for deciding whether a staged sibling beside the install root is superseded.
pub struct ReadySweepContext<'a> {
    /// Version currently running or freshly installed at `root`.
    pub current_version: &'a str,
    /// Executable filename in each bundle directory.
    pub exe: &'a str,
    /// Optional companion library filename in thin-launcher bundles.
    pub companion_dll: Option<&'a str>,
    /// Verified pending stage to retain, if any: `(dir_file_name, staged_version)`.
    pub keep_ready: Option<(&'a str, &'a str)>,
    /// PID of the sweeping process.
    pub self_pid: u32,
}

/// ASCII case-insensitive `strip_prefix` safe on arbitrary UTF-8 names.
pub fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let len = prefix.len();
    s.is_char_boundary(len)
        .then(|| s[..len].eq_ignore_ascii_case(prefix).then_some(&s[len..]))
        .flatten()
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn valid_stage_sibling_name(root: &Path, dir: &str) -> bool {
    if dir.is_empty() || dir.contains(['/', '\\', '\0', ':']) || dir.contains("..") {
        return false;
    }
    let Some(folder) = root.file_name().map(|n| n.to_string_lossy()) else {
        return false;
    };
    if folder.is_empty() {
        return false;
    }
    let ready_prefix = format!(".{folder}.ready-");
    let legacy_staged = format!(".{folder}.staged");
    strip_prefix_ci(dir, &ready_prefix).is_some() || dir.eq_ignore_ascii_case(&legacy_staged)
}

/// Path of the shared stage-receipt marker file beside `root` (`<parent>/.<folder>.stage-receipt.json`).
pub fn stage_receipt_path(root: &Path) -> Option<PathBuf> {
    let parent = root.parent()?;
    let folder = root.file_name()?.to_string_lossy();
    if folder.is_empty() {
        return None;
    }
    Some(parent.join(format!(".{folder}.stage-receipt.json")))
}

/// Path of the shared cross-process stage-receipt lock file beside `root`
/// (`<parent>/.<folder>.stage.lock`).
pub fn stage_lock_path(root: &Path) -> Option<PathBuf> {
    let parent = root.parent()?;
    let folder = root.file_name()?.to_string_lossy();
    if folder.is_empty() {
        return None;
    }
    Some(parent.join(format!(".{folder}.stage.lock")))
}

/// Acquires an exclusive blocking OS lock (`LockFileEx`) on `<parent>/.<folder>.stage.lock`
/// without following reparse points, serializing concurrent stage-receipt writes and conditional
/// clears across processes and in-process handles.
pub(crate) fn lock_stage_receipt(root: &Path) -> Option<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt as _;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

    let path = stage_lock_path(root)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return None;
    }
    file.lock().ok()?;
    Some(file)
}

#[cfg_attr(not(all(test, feature = "in-app")), allow(dead_code))]
pub(crate) fn write_stage_receipt_unlocked(root: &Path, dir_name: &str, version: &str) {
    write_stage_receipt_with_channel_unlocked(root, dir_name, version, None);
}

pub(crate) fn write_stage_receipt_with_channel_unlocked(
    root: &Path,
    dir_name: &str,
    version: &str,
    channel: Option<&str>,
) {
    if !valid_stage_sibling_name(root, dir_name) || version.trim().is_empty() {
        return;
    }
    let Some(path) = stage_receipt_path(root) else {
        return;
    };
    if std::fs::symlink_metadata(&path).is_ok_and(|m| is_reparse_or_symlink(&m)) {
        return;
    }
    let clean_channel = channel.map(str::trim).filter(|s| !s.is_empty());
    let payload_val = match clean_channel {
        Some(ch) => rune_json::json!({ "dir": dir_name, "version": version, "channel": ch }),
        None => rune_json::json!({ "dir": dir_name, "version": version }),
    };
    let Ok(payload) = rune_json::to_string(&payload_val) else {
        return;
    };
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    if std::fs::symlink_metadata(&tmp).is_ok_and(|m| is_reparse_or_symlink(&m)) {
        return;
    }
    if std::fs::write(&tmp, payload).is_ok() && std::fs::rename(&tmp, &path).is_err() {
        std::fs::remove_file(&tmp).ok();
    }
}

/// Atomically writes the shared on-disk stage receipt beside `root` under `.{folder}.stage.lock`.
pub fn write_stage_receipt(root: &Path, dir_name: &str, version: &str) {
    write_stage_receipt_with_channel(root, dir_name, version, None);
}

/// Like [`write_stage_receipt`], also tagging the receipt with the active feed `channel`.
pub fn write_stage_receipt_with_channel(
    root: &Path,
    dir_name: &str,
    version: &str,
    channel: Option<&str>,
) {
    let Some(_lock) = lock_stage_receipt(root) else {
        return;
    };
    write_stage_receipt_with_channel_unlocked(root, dir_name, version, channel);
}

/// Reads the shared on-disk stage receipt beside `root` when its referenced ready bundle directory
/// still exists as a non-reparse directory.
pub fn read_stage_receipt(root: &Path) -> Option<StageReceipt> {
    let path = stage_receipt_path(root)?;
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let doc = rune_json::parse(text).ok()?;
    let val = doc.root();
    let dir = val.get("dir")?.as_str()?.to_owned();
    let version = val.get("version")?.as_str()?.trim().to_owned();
    if version.is_empty() || !valid_stage_sibling_name(root, &dir) {
        return None;
    }
    let channel = val
        .get("channel")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let target = root.parent()?.join(&dir);
    let tmeta = std::fs::symlink_metadata(&target).ok()?;
    if is_reparse_or_symlink(&tmeta) || !tmeta.is_dir() {
        return None;
    }
    Some(StageReceipt {
        dir,
        version,
        channel,
    })
}

pub(crate) fn clear_stage_receipt_unlocked(root: &Path, only_if_dir: Option<&str>) {
    let Some(path) = stage_receipt_path(root) else {
        return;
    };
    if std::fs::symlink_metadata(&path).is_ok_and(|m| is_reparse_or_symlink(&m)) {
        return;
    }
    if let Some(expected) = only_if_dir {
        let Ok(bytes) = std::fs::read(&path) else {
            return;
        };
        let matches = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|text| rune_json::parse(text).ok())
            .and_then(|doc| {
                doc.root()
                    .get("dir")?
                    .as_str()
                    .map(|d| d.eq_ignore_ascii_case(expected))
            })
            .unwrap_or(false);
        if !matches {
            return;
        }
    }
    std::fs::remove_file(&path).ok();
}

/// Clears the shared on-disk stage receipt beside `root` under `.{folder}.stage.lock`.
pub fn clear_stage_receipt(root: &Path, only_if_dir: Option<&str>) {
    let Some(_lock) = lock_stage_receipt(root) else {
        return;
    };
    clear_stage_receipt_unlocked(root, only_if_dir);
}

/// Parses the owner tag from the suffix after `.<folder>.ready-`.
pub fn parse_ready_owner(rest: &str) -> ReadyOwner {
    if is_sha256_hex(rest) {
        return ReadyOwner::LegacySha;
    }
    let Some((sha, tail)) = rest.split_once('-') else {
        return ReadyOwner::Unknown;
    };
    if !is_sha256_hex(sha) {
        return ReadyOwner::Unknown;
    }
    let Some((pid_s, seq_s)) = tail.split_once('-') else {
        return ReadyOwner::Unknown;
    };
    let (Ok(pid), Ok(_seq)) = (pid_s.parse::<u32>(), seq_s.parse::<u64>()) else {
        return ReadyOwner::Unknown;
    };
    if pid == 0 {
        return ReadyOwner::Unknown;
    }
    ReadyOwner::Pid { pid }
}

/// Returns `true` only once `pid` has completely exited (signaled handle or `ERROR_INVALID_PARAMETER`).
#[allow(unsafe_code)]
pub fn process_gone(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: queries synchronization state only and closes any returned handle once.
    let h = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if !h.is_null() {
        // SAFETY: `h` is a valid owned `PROCESS_SYNCHRONIZE` handle closed immediately after.
        let done = unsafe { WaitForSingleObject(h, 0) == WAIT_OBJECT_0 };
        // SAFETY: `h` is owned by this function and closed once.
        unsafe { CloseHandle(h) };
        done
    } else {
        // SAFETY: reads this thread's last Win32 error set by the failed `OpenProcess` call above.
        unsafe { GetLastError() == ERROR_INVALID_PARAMETER }
    }
}

type ComparableVersion<'a> = ([u32; 3], Option<(&'a str, u64)>);

fn parse_comparable_version(v: &str) -> Option<ComparableVersion<'_>> {
    let trimmed = v.trim();
    let v = trimmed.strip_prefix('v').unwrap_or(trimmed);
    let (core, pre) = match v.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (v, None),
    };
    let mut parts = core.split('.').map(|p| p.parse::<u32>().ok());
    let nums = [parts.next()??, parts.next()??, parts.next()??];
    if parts.next().is_some() {
        return None;
    }
    let pre = match pre {
        None => None,
        Some(rest) => {
            let (tag, num) = rest.rsplit_once(['-', '.'])?;
            if tag.is_empty() {
                return None;
            }
            Some((tag, num.parse::<u64>().ok()?))
        }
    };
    Some((nums, pre))
}

/// Returns `true` when `candidate` is positively known to be equal to or older than `reference`.
pub fn is_superseded_version(candidate: &str, reference: &str) -> bool {
    let (candidate, reference) = (candidate.trim(), reference.trim());
    if candidate.is_empty() || reference.is_empty() {
        return false;
    }
    if candidate == reference {
        return true;
    }
    let (Some((s_core, s_pre)), Some((c_core, c_pre))) = (
        parse_comparable_version(candidate),
        parse_comparable_version(reference),
    ) else {
        return false;
    };
    match (s_pre, c_pre) {
        (None, None) => s_core <= c_core,
        (Some((st, sn)), Some((ct, cn))) if st.eq_ignore_ascii_case(ct) => {
            (s_core, sn) <= (c_core, cn)
        }
        _ => false,
    }
}

fn is_reparse_or_symlink(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink() || meta.file_attributes() & REPARSE != 0
}

fn is_older_than(meta: &std::fs::Metadata, grace: Duration) -> bool {
    meta.modified()
        .is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= grace))
}

fn dir_lock_free(dir: &Path) -> bool {
    let lock = dir.join(".lock");
    match std::fs::symlink_metadata(&lock) {
        Ok(m) if is_reparse_or_symlink(&m) => return false,
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return true,
        Err(_) => return false,
    }
    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock)
    {
        Ok(file) => file.try_lock().is_ok(),
        Err(e) if e.kind() == ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

fn version_superseded_in_ctx(candidate: &str, ctx: &ReadySweepContext<'_>) -> bool {
    is_superseded_version(candidate, ctx.current_version)
        || ctx
            .keep_ready
            .is_some_and(|(_, keep_ver)| is_superseded_version(candidate, keep_ver))
}

/// Conservative check for retiring a `.<folder>.ready-<rest>` sibling directory.
pub fn should_retire_ready(
    entry_name: &str,
    path: &Path,
    rest: &str,
    ctx: &ReadySweepContext<'_>,
) -> bool {
    if ctx
        .keep_ready
        .is_some_and(|(keep_name, _)| keep_name.eq_ignore_ascii_case(entry_name))
    {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if is_reparse_or_symlink(&meta) || !meta.is_dir() || !dir_lock_free(path) {
        return false;
    }
    let is_pid_owned = match parse_ready_owner(rest) {
        ReadyOwner::Unknown => return false,
        ReadyOwner::Pid { pid } if pid != ctx.self_pid && !process_gone(pid) => return false,
        ReadyOwner::LegacySha if !is_older_than(&meta, LEGACY_READY_GRACE) => return false,
        ReadyOwner::Pid { .. } => true,
        ReadyOwner::LegacySha => false,
    };
    if is_pid_owned {
        let exe_path = path.join(ctx.exe);
        match std::fs::symlink_metadata(&exe_path) {
            Ok(m) if !is_reparse_or_symlink(&m) && m.is_file() => {
                if has_stage_draining_marker(path) {
                    return true;
                }
            }
            Ok(m) if is_reparse_or_symlink(&m) => return false,
            Ok(_) => return true,
            Err(e) if e.kind() == ErrorKind::NotFound => return true,
            Err(_) => return false,
        }
    }
    let Some(cand_ver) = bundle_version(path, ctx.exe, ctx.companion_dll) else {
        return false;
    };
    version_superseded_in_ctx(&cand_ver, ctx)
}

/// Returns `true` when a non-pinned, non-winning `.<folder>.ready-<rest>` directory is owned by
/// `self_pid` or an exited PID, is a regular non-reparse directory whose `.lock` is free, and has
/// no reparse point at `<exe>`, so sweep can unconditionally retire all surplus dead-PID `.ready-*`
/// bundles (including cross-channel incomparable prerelease builds).
pub fn is_retirable_dead_pid_ready(path: &Path, rest: &str, exe: &str, self_pid: u32) -> bool {
    let ReadyOwner::Pid { pid } = parse_ready_owner(rest) else {
        return false;
    };
    if pid != self_pid && !process_gone(pid) {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if is_reparse_or_symlink(&meta) || !meta.is_dir() || !dir_lock_free(path) {
        return false;
    }
    match std::fs::symlink_metadata(path.join(exe)) {
        Ok(m) if is_reparse_or_symlink(&m) => false,
        Ok(_) => true,
        Err(e) if e.kind() == ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

/// Selects the single winning unpinned dead-PID (or `self_pid`) `.ready-*` candidate with a
/// regular non-reparse `exe` file that is not superseded by `running_version` (or `pinned` when
/// supplied) under a strict, order-independent total ordering:
/// 1. Within each `(core, prerelease_tag)` track, pick the highest `(pre_num, mtime, name)`.
/// 2. Across tracks (including incomparable cross-channel prerelease tags), pick the highest
///    `(has_semver, core, is_stable, mtime, name)` so cross-channel ties break deterministically by
///    newest mtime then directory name.
#[allow(clippy::too_many_arguments)]
pub fn pick_highest_ready_candidate(
    entries: &[(String, PathBuf)],
    ready_prefix: &str,
    running_version: &str,
    exe: &str,
    companion_dll: Option<&str>,
    self_pid: u32,
    pinned: Option<(&str, &str)>,
) -> Option<(String, String)> {
    use std::collections::BTreeMap;
    use std::time::{SystemTime, UNIX_EPOCH};

    type TrackKey = (bool, [u32; 3], Option<String>);
    type TrackVal = (u64, SystemTime, String, String);
    type CrossKey = (bool, [u32; 3], bool, SystemTime, String);

    let mut by_track: BTreeMap<TrackKey, TrackVal> = BTreeMap::new();
    for (entry_name, path) in entries {
        if pinned.is_some_and(|(pin_name, _)| pin_name.eq_ignore_ascii_case(entry_name)) {
            continue;
        }
        let Some(rest) = strip_prefix_ci(entry_name, ready_prefix) else {
            continue;
        };
        let ReadyOwner::Pid { pid } = parse_ready_owner(rest) else {
            continue;
        };
        if pid != self_pid && !process_gone(pid) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            continue;
        };
        if is_reparse_or_symlink(&meta) || !meta.is_dir() || !dir_lock_free(path) {
            continue;
        }
        // Require a regular non-reparse `<exe>` file and absence of `.rune-stage-draining` so a
        // partially drained or DLL-only directory can never win retention ahead of complete bundles.
        if has_stage_draining_marker(path) {
            continue;
        }
        let Ok(exe_meta) = std::fs::symlink_metadata(path.join(exe)) else {
            continue;
        };
        if is_reparse_or_symlink(&exe_meta) || !exe_meta.is_file() {
            continue;
        }
        let Some(ver) = bundle_version(path, exe, companion_dll) else {
            continue;
        };
        if is_superseded_version(&ver, running_version)
            || pinned.is_some_and(|(_, pin_ver)| is_superseded_version(&ver, pin_ver))
        {
            continue;
        }
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        let (track, pre_num): (TrackKey, u64) = match parse_comparable_version(&ver) {
            Some((core, None)) => ((true, core, None), 0),
            Some((core, Some((tag, num)))) => ((true, core, Some(tag.to_ascii_lowercase())), num),
            None => ((false, [0, 0, 0], None), 0),
        };
        let cand: TrackVal = (pre_num, mtime, entry_name.clone(), ver);
        match by_track.entry(track) {
            std::collections::btree_map::Entry::Occupied(mut occ) => {
                let cur = occ.get_mut();
                if (cand.0, cand.1, &cand.2) > (cur.0, cur.1, &cur.2) {
                    *cur = cand;
                }
            }
            std::collections::btree_map::Entry::Vacant(vac) => {
                vac.insert(cand);
            }
        }
    }

    let mut best: Option<(CrossKey, String, String)> = None;
    for ((has_semver, core, pre_tag), (_, mtime, name, ver)) in by_track {
        let is_stable = has_semver && pre_tag.is_none();
        let rank: CrossKey = (has_semver, core, is_stable, mtime, name.clone());
        if best.as_ref().is_none_or(|(b_rank, _, _)| rank > *b_rank) {
            best = Some((rank, name, ver));
        }
    }
    best.map(|(_, name, ver)| (name, ver))
}

/// Conservative check for retiring a legacy `.<folder>.staged` sibling directory.
pub fn should_retire_legacy_staged(
    entry_name: &str,
    path: &Path,
    ctx: &ReadySweepContext<'_>,
) -> bool {
    if ctx
        .keep_ready
        .is_some_and(|(keep_name, _)| keep_name.eq_ignore_ascii_case(entry_name))
    {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if is_reparse_or_symlink(&meta)
        || !meta.is_dir()
        || !is_older_than(&meta, LEGACY_READY_GRACE)
        || !dir_lock_free(path)
    {
        return false;
    }
    let Some(cand_ver) = bundle_version(path, ctx.exe, ctx.companion_dll) else {
        return false;
    };
    version_superseded_in_ctx(&cand_ver, ctx)
}

/// Reads `ProductVersion` (falling back to `FileVersion`) from `dir\<companion_dll>` first when
/// configured and present, failing closed on reparse points or non-files and falling back to
/// `dir\<exe>` ONLY when the companion DLL is `NotFound` (or `companion_dll` is `None`).
pub fn bundle_version(dir: &Path, exe: &str, companion_dll: Option<&str>) -> Option<String> {
    let dir_meta = std::fs::symlink_metadata(dir).ok()?;
    if is_reparse_or_symlink(&dir_meta) || !dir_meta.is_dir() {
        return None;
    }
    if let Some(dll_name) = companion_dll {
        let dll = dir.join(dll_name);
        match std::fs::symlink_metadata(&dll) {
            Ok(dll_meta) => {
                if is_reparse_or_symlink(&dll_meta) || !dll_meta.is_file() {
                    return None;
                }
                return read_pe_version(&dll);
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    let exe_path = dir.join(exe);
    let exe_meta = std::fs::symlink_metadata(&exe_path).ok()?;
    if is_reparse_or_symlink(&exe_meta) || !exe_meta.is_file() {
        return None;
    }
    read_pe_version(&exe_path)
}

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

/// Reads `ProductVersion` (falling back to `FileVersion`) from a PE binary's `VS_VERSION_INFO`.
#[allow(unsafe_code)]
pub fn read_pe_version(binary: &Path) -> Option<String> {
    let wide: Vec<u16> = binary.as_os_str().encode_wide().chain([0]).collect();
    let mut dummy = 0u32;
    // SAFETY: `wide` is NUL-terminated UTF-16 and `dummy` is a writable out-param.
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
            if let Some(ver) = query_version_string(&data, &sub) {
                return Some(ver);
            }
        }
    }
    None
}

#[allow(unsafe_code)]
fn query_bytes<'a>(data: &'a [u8], sub_block: &str, unit_bytes: usize) -> Option<&'a [u8]> {
    let query: Vec<u16> = sub_block.encode_utf16().chain([0]).collect();
    let mut ptr: *const c_void = core::ptr::null();
    let mut len = 0u32;
    // SAFETY: `data` is an initialized version-info block from `GetFileVersionInfoW` and `query`
    // is NUL-terminated; `VerQueryValueW` returns a pointer into `data`.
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
    let end = base.checked_add(data.len())?;
    let start = ptr.addr();
    let byte_len = (len as usize).checked_mul(unit_bytes)?;
    if start < base || start.checked_add(byte_len)? > end {
        return None;
    }
    let off = start - base;
    Some(&data[off..off + byte_len])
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

fn query_version_string(data: &[u8], sub_block: &str) -> Option<String> {
    let raw = query_bytes(data, sub_block, 2)?;
    let units: Vec<u16> = raw
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let nul = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    let text = String::from_utf16(&units[..nul]).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}
