//! Best-effort `F_RDADVISE` page-cache prefetch for macOS update handoff.
//!
//! Runs on a detached `update-warm` thread started before `kqueue` waits on the exiting PID so
//! disk reads overlap with app shutdown. Parses the staged 64-bit Mach-O executable on disk to
//! advise both `__TEXT` (up to `32 MiB`) and `__DATA_CONST` (full segment), plus any configured
//! `Contents/Frameworks/<prefix>*.dylib`, bundle fonts, and app data files, capped at `64 MiB`.

#![allow(unsafe_code)]

use std::ffi::OsString;
use std::io::Read as _;
use std::os::fd::AsRawFd as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rune_core::time::Instant;

/// Maximum total bytes advised across executable, dylibs, fonts, and data files (`64 MiB`).
pub const MAX_PREFETCH_BYTES: usize = 64 * 1024 * 1024;
/// Maximum `__TEXT` bytes advised on the main Mach-O executable (`32 MiB`).
pub const MAIN_EXE_PREFETCH_BYTES: usize = 32 * 1024 * 1024;
/// Chunk size per `fcntl(F_RDADVISE)` call (`2 MiB`).
pub const RDADVISE_CHUNK: usize = 2 * 1024 * 1024;

const MH_MAGIC_64: u32 = 0xfeed_facf;
const MAX_LOAD_COMMANDS_BYTES: usize = 256 * 1024;

/// Environment variable passing an optional Frameworks dylib prefix to the `--apply-update` helper.
pub const ENV_WARM_DYLIB_PREFIX: &str = "RUNE_UPDATE_WARM_DYLIB_PREFIX";
/// Environment variable passing colon-separated bundle font filenames to warm.
pub const ENV_WARM_FONTS: &str = "RUNE_UPDATE_WARM_FONTS";
/// Environment variable passing colon-separated profile data filenames to warm.
pub const ENV_WARM_DATA_FILES: &str = "RUNE_UPDATE_WARM_DATA_FILES";
/// Environment variable passing colon-separated env var names that disable page-cache warming.
pub const ENV_WARM_DISABLE_ENV_VARS: &str = "RUNE_UPDATE_WARM_DISABLE_ENV_VARS";

/// Parameterized page-cache prewarm configuration (zero app-specific hardcoded filenames).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WarmConfig {
    /// Filename prefix inside `Contents/Frameworks/` for `.dylib` files to advise.
    pub mac_dylib_prefix: Option<String>,
    /// Filenames inside `Contents/Resources/fonts/` to advise.
    pub mac_bundle_fonts: Vec<String>,
    /// Filenames inside the host's profile `data_dir` to advise (e.g. SQLite/WAL files).
    pub data_files: Vec<String>,
    /// Optional extra environment variable names that disable warming when set to `off`/`helper-off`.
    pub disable_env_vars: Vec<String>,
}

impl WarmConfig {
    /// Reconstructs `WarmConfig` from `RUNE_UPDATE_WARM_*` helper environment variables.
    pub fn from_env() -> Self {
        Self::default().merge_env()
    }

    /// Overlays explicit `RUNE_UPDATE_WARM_*` environment variables on top of `self`, preserving
    /// compiled-in defaults (including `disable_env_vars`) when env vars are unset or empty.
    pub fn merge_env(&self) -> Self {
        self.merge_env_with(rune_core::env::var_os)
    }

    /// Pure testable variant of [`Self::merge_env`] reading environment values via `get`.
    pub fn merge_env_with(&self, get: impl Fn(&str) -> Option<OsString>) -> Self {
        let get_str = |key: &str| -> Option<String> { get(key)?.into_string().ok() };
        let split_files = |key: &str| -> Option<Vec<String>> {
            let v = get_str(key)?;
            let items: Vec<String> = v
                .split(':')
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.contains(['/', '\\']))
                .map(str::to_owned)
                .collect();
            (!items.is_empty()).then_some(items)
        };
        let split_env_keys = |key: &str| -> Option<Vec<String>> {
            let v = get_str(key)?;
            let items: Vec<String> = v
                .split(':')
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.contains(['=', '\0']))
                .map(str::to_owned)
                .collect();
            (!items.is_empty()).then_some(items)
        };
        let mac_dylib_prefix = get_str(ENV_WARM_DYLIB_PREFIX)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty() && !s.contains(['/', '\\']))
            .or_else(|| self.mac_dylib_prefix.clone());
        Self {
            mac_dylib_prefix,
            mac_bundle_fonts: split_files(ENV_WARM_FONTS)
                .unwrap_or_else(|| self.mac_bundle_fonts.clone()),
            data_files: split_files(ENV_WARM_DATA_FILES).unwrap_or_else(|| self.data_files.clone()),
            disable_env_vars: split_env_keys(ENV_WARM_DISABLE_ENV_VARS)
                .unwrap_or_else(|| self.disable_env_vars.clone()),
        }
    }

    /// Returns `true` when page-cache warming is disabled via `RUNE_IMAGE_PAGES` or a configured
    /// disable environment variable (`off` or `helper-off`).
    pub fn is_disabled(&self) -> bool {
        self.is_disabled_with(rune_core::env::var_os)
    }

    /// Pure testable variant of [`Self::is_disabled`] reading environment values via `get`.
    pub fn is_disabled_with(&self, get: impl Fn(&str) -> Option<OsString>) -> bool {
        let is_off = |key: &str| get(key).is_some_and(|v| v == "off" || v == "helper-off");
        if is_off("RUNE_IMAGE_PAGES") {
            return true;
        }
        self.disable_env_vars.iter().any(|k| is_off(k))
    }
}

/// 64-bit Mach-O header (`struct mach_header_64` from `<mach-o/loader.h>`).
#[repr(C)]
#[derive(Clone, Copy)]
struct MachHeader64 {
    magic: u32,
    _cputype: i32,
    _cpusubtype: i32,
    _filetype: u32,
    ncmds: u32,
    sizeofcmds: u32,
    _flags: u32,
    _reserved: u32,
}

/// Completion summary `(wall_us, delta_us, warmed_bytes, files_advised)` populated by `update-warm`.
pub type WarmDone = Arc<Mutex<Option<(u64, u64, usize, usize)>>>;

/// Returns current wall-clock time in microseconds since the Unix epoch via `CLOCK_REALTIME`.
pub fn now_realtime_us() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid writable `libc::timespec`.
    if unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts) } == 0 && ts.tv_sec >= 0 {
        (ts.tv_sec as u64)
            .saturating_mul(1_000_000)
            .saturating_add((ts.tv_nsec.max(0) as u64) / 1_000)
    } else {
        0
    }
}

/// Spawns the detached `update-warm` page-cache prefetcher for the staged bundle and configured
/// profile data files. Swap and relaunch never block on it.
pub fn spawn_page_cache_warm(
    staged: PathBuf,
    exe_rel: PathBuf,
    data_dir: Option<PathBuf>,
    config: WarmConfig,
    started_mono: Instant,
) -> WarmDone {
    let slot: WarmDone = Arc::new(Mutex::new(None));
    if config.is_disabled() {
        return slot;
    }
    let done = slot.clone();
    std::thread::Builder::new()
        .name("update-warm".into())
        .spawn(move || {
            let (warmed_bytes, files) =
                warm_bundle_sync(&staged, &exe_rel, data_dir.as_deref(), &config);
            let wall_us = now_realtime_us();
            let delta_us = started_mono.elapsed().as_micros() as u64;
            if let Ok(mut guard) = done.lock() {
                *guard = Some((wall_us, delta_us, warmed_bytes, files));
            }
        })
        .ok();
    slot
}

/// Synchronously runs `F_RDADVISE` page-cache prefetching over `staged/<exe_rel>`, configured
/// Frameworks dylibs, bundle fonts, and `data_dir` files. Returns `(warmed_bytes, files_advised)`.
pub fn warm_bundle_sync(
    staged: &Path,
    exe_rel: &Path,
    data_dir: Option<&Path>,
    config: &WarmConfig,
) -> (usize, usize) {
    let mut remaining = MAX_PREFETCH_BYTES;
    let mut files = 0usize;

    rdadvise_macho(
        &staged.join(exe_rel),
        MAIN_EXE_PREFETCH_BYTES,
        &mut remaining,
        &mut files,
    );

    if let Some(ref prefix) = config.mac_dylib_prefix {
        let frameworks = staged.join("Contents/Frameworks");
        for path in sorted_matching_files(&frameworks, prefix, ".dylib") {
            rdadvise_file(&path, remaining, &mut remaining, &mut files);
        }
    }

    if !config.mac_bundle_fonts.is_empty() {
        let fonts = staged.join("Contents/Resources/fonts");
        for name in &config.mac_bundle_fonts {
            rdadvise_file(&fonts.join(name), remaining, &mut remaining, &mut files);
        }
    }

    if let Some(dir) = data_dir {
        for name in &config.data_files {
            rdadvise_file(&dir.join(name), remaining, &mut remaining, &mut files);
        }
    }

    (MAX_PREFETCH_BYTES.saturating_sub(remaining), files)
}

fn sorted_matching_files(dir: &Path, prefix: &str, suffix: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            e.file_type().is_ok_and(|t| t.is_file())
                && e.file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with(prefix) && n.ends_with(suffix))
        })
        .map(|e| e.path())
        .collect();
    rune_core::sort::small_sort_unstable_by(&mut paths, |a, b| a < b);
    paths
}

fn seg_name(raw: &[libc::c_char; 16]) -> &[u8] {
    // SAFETY: `c_char` and `u8` have identical size and alignment (1), and all bit patterns are valid.
    let bytes = unsafe { std::slice::from_raw_parts(raw.as_ptr().cast::<u8>(), raw.len()) };
    let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    &bytes[..len]
}

fn parse_macho_segments(
    file: &mut std::fs::File,
) -> Option<(Option<(u64, u64)>, Option<(u64, u64)>)> {
    let mut hdr_bytes = [0u8; size_of::<MachHeader64>()];
    file.read_exact(&mut hdr_bytes).ok()?;
    // SAFETY: `hdr_bytes` has the exact byte length of `MachHeader64`, a plain integer C struct.
    let hdr = unsafe { hdr_bytes.as_ptr().cast::<MachHeader64>().read_unaligned() };
    if hdr.magic != MH_MAGIC_64 {
        return None;
    }
    let sizeofcmds = hdr.sizeofcmds as usize;
    if sizeofcmds == 0 || sizeofcmds > MAX_LOAD_COMMANDS_BYTES {
        return None;
    }
    let mut cmd_buf = vec![0u8; sizeofcmds];
    file.read_exact(&mut cmd_buf).ok()?;

    let mut off = 0usize;
    let mut text = None;
    let mut data_const = None;
    for _ in 0..hdr.ncmds {
        if off
            .checked_add(size_of::<libc::load_command>())
            .is_none_or(|end| end > cmd_buf.len())
        {
            break;
        }
        // SAFETY: bounds checked above against `cmd_buf.len()`.
        let lc = unsafe {
            cmd_buf
                .as_ptr()
                .add(off)
                .cast::<libc::load_command>()
                .read_unaligned()
        };
        let cmdsize = lc.cmdsize as usize;
        if cmdsize < size_of::<libc::load_command>()
            || off
                .checked_add(cmdsize)
                .is_none_or(|end| end > cmd_buf.len())
        {
            break;
        }
        if lc.cmd == libc::LC_SEGMENT_64 && cmdsize >= size_of::<libc::segment_command_64>() {
            // SAFETY: `cmdsize >= size_of::<segment_command_64>()` and fits inside `cmd_buf`.
            let seg = unsafe {
                cmd_buf
                    .as_ptr()
                    .add(off)
                    .cast::<libc::segment_command_64>()
                    .read_unaligned()
            };
            let name = seg_name(&seg.segname);
            if name == b"__TEXT" && seg.filesize > 0 && text.is_none() {
                text = Some((seg.fileoff, seg.filesize));
            } else if name == b"__DATA_CONST" && seg.filesize > 0 && data_const.is_none() {
                data_const = Some((seg.fileoff, seg.filesize));
            }
        }
        off += cmdsize;
    }
    (text.is_some() || data_const.is_some()).then_some((text, data_const))
}

fn rdadvise_macho(path: &Path, text_cap: usize, remaining: &mut usize, files: &mut usize) {
    if *remaining == 0 || text_cap == 0 {
        return;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return;
    };
    let Ok(meta) = file.metadata() else {
        return;
    };
    if !meta.is_file() || meta.len() == 0 {
        return;
    }
    let file_len = meta.len();
    let fd = file.as_raw_fd();
    let mut advised_any = false;
    if let Some((text, data_const)) = parse_macho_segments(&mut file) {
        if let Some((off, size)) = text {
            advised_any |= rdadvise_range(fd, file_len, off, size.min(text_cap as u64), remaining);
        }
        if let Some((off, size)) = data_const {
            advised_any |= rdadvise_range(fd, file_len, off, size, remaining);
        }
    } else {
        advised_any |= rdadvise_range(fd, file_len, 0, file_len.min(text_cap as u64), remaining);
    }
    if advised_any {
        *files += 1;
    }
}

fn rdadvise_file(path: &Path, cap: usize, remaining: &mut usize, files: &mut usize) {
    if *remaining == 0 || cap == 0 {
        return;
    }
    let Ok(file) = std::fs::File::open(path) else {
        return;
    };
    let Ok(meta) = file.metadata() else {
        return;
    };
    if !meta.is_file() || meta.len() == 0 {
        return;
    }
    let file_len = meta.len();
    if rdadvise_range(
        file.as_raw_fd(),
        file_len,
        0,
        file_len.min(cap as u64),
        remaining,
    ) {
        *files += 1;
    }
}

fn rdadvise_range(
    fd: libc::c_int,
    file_len: u64,
    start: u64,
    len: u64,
    remaining: &mut usize,
) -> bool {
    if *remaining == 0 || start >= file_len || len == 0 {
        return false;
    }
    let end = start.saturating_add(len).min(file_len);
    let want = usize::try_from(end.saturating_sub(start))
        .unwrap_or(usize::MAX)
        .min(*remaining);
    let mut done = 0usize;
    while done < want {
        let count = RDADVISE_CHUNK.min(want - done);
        let radv = libc::radvisory {
            ra_offset: (start + done as u64) as libc::off_t,
            ra_count: count as libc::c_int,
        };
        // SAFETY: `fd` is an open read-only file descriptor for the duration of this loop and
        // `&radv` points to an initialized `libc::radvisory` passed to `F_RDADVISE`.
        if unsafe { libc::fcntl(fd, libc::F_RDADVISE, std::ptr::from_ref(&radv)) } < 0 {
            break;
        }
        done += count;
        *remaining = remaining.saturating_sub(count);
    }
    done > 0
}

/// Propagates optional `v2` supervisor and prewarm configuration via `RUNE_UPDATE_*` env vars
/// (keeping `--apply-update` CLI argv 100% frozen and `v1`-compatible per `R-02`).
pub fn propagate_helper_env(
    cmd: &mut std::process::Command,
    config: &crate::config::UpdaterConfig,
    warm: &WarmConfig,
) {
    if let Some(ref prefix) = config.legacy_env_prefix {
        cmd.env(super::spawn::ENV_LEGACY_PREFIX, prefix);
    }
    if !config.gui_exe_names.is_empty() {
        cmd.env(super::spawn::ENV_GUI_EXES, config.gui_exe_names.join(":"));
    }
    if !config.excluded_sibling_binaries.is_empty() {
        cmd.env(
            super::spawn::ENV_EXCLUDED_SIBLINGS,
            config.excluded_sibling_binaries.join(":"),
        );
    }
    if let Some(ref dylib_prefix) = warm.mac_dylib_prefix {
        cmd.env(ENV_WARM_DYLIB_PREFIX, dylib_prefix);
    }
    if !warm.mac_bundle_fonts.is_empty() {
        cmd.env(ENV_WARM_FONTS, warm.mac_bundle_fonts.join(":"));
    }
    if !warm.data_files.is_empty() {
        cmd.env(ENV_WARM_DATA_FILES, warm.data_files.join(":"));
    }
    if !warm.disable_env_vars.is_empty() {
        cmd.env(ENV_WARM_DISABLE_ENV_VARS, warm.disable_env_vars.join(":"));
    }
}
