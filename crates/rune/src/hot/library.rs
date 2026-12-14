#![cfg(all(feature = "hot", not(target_arch = "wasm32")))]
//! Cross-platform native `cdylib` loading (`HotLibrary`) and loopback staging listener for
//! `rune dev --cdylib`.
//!
//! Shadow copies (`gen-<N>.{dll,dylib,so}`) isolate each reload generation on disk so rebuilds
//! never collide with OS file locks (including Windows DLL/PDB locks). Loaded native modules are
//! intentionally pinned for the process lifetime (never `dlclose`d or `FreeLibrary`d) because
//! closures, vtables, and `&'static str` literals returned by a generation may stay live in
//! `RuntimeCore`.

use std::fmt;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use super::Hub;

/// Environment variable naming the staging directory where `rune dev --cdylib` publishes
/// shadow copies (`gen-<N>.{dll,dylib,so}`) and `current.json`.
pub const CDYLIB_DIR_ENV: &str = "RUNE_HOT_CDYLIB_DIR";

/// Environment variable naming the loopback `127.0.0.1:<port>` control socket where
/// `rune dev --cdylib` pushes `RELOAD <generation> <path>\n` notifications.
pub const CDYLIB_CONTROL_ENV: &str = "RUNE_HOT_CDYLIB_CONTROL";

/// Default exported `extern "C"` symbol returning [`super::HotAbiDescriptor`] checked before
/// resolving or calling any Rust-ABI view/handler entry points.
pub const HOT_DESCRIPTOR_SYMBOL: &str = "rune_hot_abi_descriptor";

/// Default exported symbol name resolved by [`super::HotViewSlot::reload_library`] after
/// [`HOT_DESCRIPTOR_SYMBOL`] validation succeeds.
pub const HOT_VIEW_SYMBOL: &str = "rune_hot_view_table";

/// Number of most recent shadow-copied generations retained in a staging directory.
pub const KEEP_GENERATIONS: usize = 2;

/// Platform file extension for native `cdylib` libraries (`"dll"`, `"dylib"`, or `"so"`).
pub const fn cdylib_extension() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "dll"
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        "dylib"
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "ios")))]
    {
        "so"
    }
}

/// Formats a shadow-copied library filename (`gen-<generation>.<ext>`).
pub fn shadow_filename_for(generation: u64, ext: &str) -> String {
    format!("gen-{generation}.{ext}")
}

/// Formats a shadow-copied library filename for the current platform (`gen-<N>.{dll,dylib,so}`).
pub fn shadow_filename(generation: u64) -> String {
    shadow_filename_for(generation, cdylib_extension())
}

/// Parses the generation number from a shadow-copied filename (`gen-<N>.{dll,dylib,so}`).
pub fn parse_shadow_generation(name: &str) -> Option<u64> {
    let rest = name.strip_prefix("gen-")?;
    let (digits, ext) = rest.split_once('.')?;
    if !matches!(ext, "dll" | "dylib" | "so") || digits.is_empty() {
        return None;
    }
    digits.parse::<u64>().ok()
}

/// Removes stale `gen-<N>.{dll,dylib,so}` shadow copies in `staging_dir`, keeping the newest
/// `keep_latest` generations. Locked or already-deleted files are skipped safely.
pub fn cleanup_stale_generations(staging_dir: &Path, keep_latest: usize) -> usize {
    let Ok(entries) = fs::read_dir(staging_dir) else {
        return 0;
    };
    let mut gens: Vec<(u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && let Some(generation) = parse_shadow_generation(name)
        {
            gens.push((generation, path));
        }
    }
    if gens.len() <= keep_latest {
        return 0;
    }
    gens.sort_by_key(|(generation, _)| *generation);
    let remove_count = gens.len() - keep_latest;
    let mut removed = 0usize;
    for (_, path) in gens.into_iter().take(remove_count) {
        if fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Errors returned while shadow-copying, loading, or resolving symbols from a [`HotLibrary`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotLibraryError {
    Io { path: PathBuf, detail: String },
    LoadFailed { path: PathBuf, detail: String },
    InvalidSymbol { symbol: String },
    InvalidSymbolSize { symbol: String, size: usize },
    SymbolNotFound { symbol: String, detail: String },
}

impl fmt::Display for HotLibraryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, detail } => {
                write!(f, "hot library I/O error at {}: {detail}", path.display())
            }
            Self::LoadFailed { path, detail } => {
                write!(f, "failed to load hot library {}: {detail}", path.display())
            }
            Self::InvalidSymbol { symbol } => {
                write!(f, "invalid hot library symbol name {symbol:?}")
            }
            Self::InvalidSymbolSize { symbol, size } => {
                write!(
                    f,
                    "hot library symbol {symbol:?} requested non-pointer type of {size} bytes"
                )
            }
            Self::SymbolNotFound { symbol, detail } => {
                write!(f, "hot library symbol {symbol:?} not found: {detail}")
            }
        }
    }
}

impl std::error::Error for HotLibraryError {}

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
#[allow(unsafe_code)]
mod raw {
    use std::ffi::CString;
    use std::mem::ManuallyDrop;
    use std::path::Path;

    use super::HotLibraryError;

    /// Intentionally wraps `libloading::Library` in `ManuallyDrop` so loaded hot-reload `cdylib`
    /// generations stay mapped for the process lifetime and are never `dlclose`d while closures,
    /// vtables, or `&'static str`s from previous generations may remain live.
    pub(super) struct RawLibrary(ManuallyDrop<libloading::Library>);

    impl RawLibrary {
        pub(super) unsafe fn open(path: &Path) -> Result<Self, HotLibraryError> {
            // SAFETY: caller upholds `HotLibrary::load_*` safety contract for `path`; the module
            // stays pinned in `ManuallyDrop` for the process lifetime.
            let lib = unsafe { libloading::Library::new(path) }.map_err(|err| {
                HotLibraryError::LoadFailed {
                    path: path.to_path_buf(),
                    detail: err.to_string(),
                }
            })?;
            Ok(Self(ManuallyDrop::new(lib)))
        }

        pub(super) unsafe fn symbol_ptr(&self, name: &str) -> Result<*const (), HotLibraryError> {
            let c_name = CString::new(name).map_err(|_| HotLibraryError::InvalidSymbol {
                symbol: name.to_owned(),
            })?;
            // SAFETY: `self.0` is pinned for the process lifetime and `c_name` is NUL-terminated.
            let sym =
                unsafe { self.0.get::<*const ()>(c_name.as_bytes_with_nul()) }.map_err(|err| {
                    HotLibraryError::SymbolNotFound {
                        symbol: name.to_owned(),
                        detail: err.to_string(),
                    }
                })?;
            let ptr = *sym;
            if ptr.is_null() {
                return Err(HotLibraryError::SymbolNotFound {
                    symbol: name.to_owned(),
                    detail: "resolved symbol address was null".to_owned(),
                });
            }
            Ok(ptr)
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
#[allow(unsafe_code)]
mod raw {
    use std::ffi::{CStr, CString};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use super::HotLibraryError;

    /// Intentionally has no `Drop` (`dlclose` is never called) so hot-reloaded `cdylib` code,
    /// vtables, and `&'static` data stay valid for the process lifetime.
    pub(super) struct RawLibrary(*mut libc::c_void);

    // SAFETY: POSIX `dlopen` handles are process-global, pinned for the process lifetime, and
    // thread-safe to transfer or query.
    unsafe impl Send for RawLibrary {}
    // SAFETY: see `Send` above.
    unsafe impl Sync for RawLibrary {}

    impl RawLibrary {
        pub(super) unsafe fn open(path: &Path) -> Result<Self, HotLibraryError> {
            let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
                HotLibraryError::LoadFailed {
                    path: path.to_path_buf(),
                    detail: "library path contains interior NUL byte".to_owned(),
                }
            })?;
            // SAFETY: caller upholds `HotLibrary::load_*` safety contract for `path`; `c_path`
            // is a valid NUL-terminated path and `RTLD_NOW | RTLD_LOCAL` avoids global namespace
            // collisions. The returned handle is pinned for the process lifetime.
            let handle =
                unsafe { libc::dlopen(c_path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if handle.is_null() {
                return Err(HotLibraryError::LoadFailed {
                    path: path.to_path_buf(),
                    detail: last_dlerror(),
                });
            }
            Ok(Self(handle))
        }

        pub(super) unsafe fn symbol_ptr(&self, name: &str) -> Result<*const (), HotLibraryError> {
            let c_name = CString::new(name).map_err(|_| HotLibraryError::InvalidSymbol {
                symbol: name.to_owned(),
            })?;
            // SAFETY: `self.0` is pinned for the process lifetime and `c_name` is NUL-terminated.
            let ptr = unsafe { libc::dlsym(self.0, c_name.as_ptr()) };
            if ptr.is_null() {
                return Err(HotLibraryError::SymbolNotFound {
                    symbol: name.to_owned(),
                    detail: last_dlerror(),
                });
            }
            Ok(ptr.cast_const().cast::<()>())
        }
    }

    fn last_dlerror() -> String {
        // SAFETY: `dlerror` returns NULL or a NUL-terminated error message string.
        let ptr = unsafe { libc::dlerror() };
        if ptr.is_null() {
            "dynamic loader error".to_owned()
        } else {
            // SAFETY: `ptr` is non-null and NUL-terminated per POSIX `dlerror`.
            unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned()
        }
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod raw {
    use std::ffi::CString;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{GetLastError, HMODULE};
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    use super::HotLibraryError;

    /// Intentionally has no `Drop` (`FreeLibrary` is never called) so hot-reloaded DLL code,
    /// vtables, and `&'static` data stay valid for the process lifetime.
    pub(super) struct RawLibrary(HMODULE);

    // SAFETY: Win32 `HMODULE` handles are process-global, pinned for the process lifetime, and
    // safe to transfer or query across threads.
    unsafe impl Send for RawLibrary {}
    // SAFETY: see `Send` above.
    unsafe impl Sync for RawLibrary {}

    impl RawLibrary {
        pub(super) unsafe fn open(path: &Path) -> Result<Self, HotLibraryError> {
            let wide: Vec<u16> = path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            // SAFETY: caller upholds `HotLibrary::load_*` safety contract for `path`; `wide` is a
            // valid NUL-terminated UTF-16 path and the loaded module stays pinned for the process
            // lifetime.
            let module = unsafe { LoadLibraryW(wide.as_ptr()) };
            if module.is_null() {
                // SAFETY: reads this thread's last Win32 error immediately after failure.
                let code = unsafe { GetLastError() };
                return Err(HotLibraryError::LoadFailed {
                    path: path.to_path_buf(),
                    detail: format!("LoadLibraryW failed (Win32 error {code})"),
                });
            }
            Ok(Self(module))
        }

        pub(super) unsafe fn symbol_ptr(&self, name: &str) -> Result<*const (), HotLibraryError> {
            let c_name = CString::new(name).map_err(|_| HotLibraryError::InvalidSymbol {
                symbol: name.to_owned(),
            })?;
            // SAFETY: `self.0` is pinned for the process lifetime and `c_name` is NUL-terminated.
            let proc = unsafe { GetProcAddress(self.0, c_name.as_ptr().cast::<u8>()) };
            match proc {
                Some(func) => Ok(func as *const ()),
                None => {
                    // SAFETY: reads this thread's last Win32 error immediately after failure.
                    let code = unsafe { GetLastError() };
                    Err(HotLibraryError::SymbolNotFound {
                        symbol: name.to_owned(),
                        detail: format!("GetProcAddress failed (Win32 error {code})"),
                    })
                }
            }
        }
    }
}

/// Loaded native `cdylib` generation backed by a shadow-copied shared library on disk.
///
/// The underlying OS module handle is pinned for the process lifetime (never `dlclose`d or
/// `FreeLibrary`d) so closures, vtables, and `'static` strings returned by a generation cannot
/// dangle after subsequent reloads.
pub struct HotLibrary {
    raw: raw::RawLibrary,
    path: PathBuf,
    generation: u64,
}

impl HotLibrary {
    /// Copies `source` into `staging_dir/gen-<generation>.{dll,dylib,so}`, opens the shadow copy
    /// (pinning its OS module handle for the process lifetime), and prunes older generations
    /// keeping the last [`KEEP_GENERATIONS`].
    ///
    /// # Safety
    /// Loading a native dynamic library (`dlopen` / `LoadLibraryW`) executes foreign initialization
    /// routines (`__attribute__((constructor))` / `DllMain`) inside this process. The caller must
    /// ensure `source` is a trusted native `cdylib` compiled for this host architecture and that
    /// its load-time initializers uphold Rust's safety invariants.
    #[allow(unsafe_code)]
    pub unsafe fn load_shadow(
        source: &Path,
        staging_dir: &Path,
        generation: u64,
    ) -> Result<Self, HotLibraryError> {
        fs::create_dir_all(staging_dir).map_err(|err| HotLibraryError::Io {
            path: staging_dir.to_path_buf(),
            detail: err.to_string(),
        })?;
        let dest = staging_dir.join(shadow_filename(generation));
        let temp = staging_dir.join(format!(".gen-{generation}.tmp"));
        fs::copy(source, &temp).map_err(|err| HotLibraryError::Io {
            path: source.to_path_buf(),
            detail: err.to_string(),
        })?;
        if let Err(err) = fs::rename(&temp, &dest) {
            fs::remove_file(&dest).ok();
            fs::rename(&temp, &dest).map_err(|err2| {
                fs::remove_file(&temp).ok();
                HotLibraryError::Io {
                    path: dest.clone(),
                    detail: format!("{err}; retry: {err2}"),
                }
            })?;
        }
        // SAFETY: forwarded from `load_shadow`'s caller contract; `dest` is an immutable shadow
        // copy of `source`.
        let lib = unsafe { Self::load_direct(&dest, generation)? };
        let _ = cleanup_stale_generations(staging_dir, KEEP_GENERATIONS);
        Ok(lib)
    }

    /// Opens an already-staged shadow copy at `path` directly and pins its OS module handle for
    /// the process lifetime.
    ///
    /// # Safety
    /// Loading a native dynamic library (`dlopen` / `LoadLibraryW`) executes foreign initialization
    /// routines (`__attribute__((constructor))` / `DllMain`) inside this process. The caller must
    /// ensure `path` points to a trusted, immutable shadow-copied `cdylib` compiled for this host
    /// architecture whose load-time initializers uphold Rust's safety invariants.
    #[allow(unsafe_code)]
    pub unsafe fn load_direct(path: &Path, generation: u64) -> Result<Self, HotLibraryError> {
        // SAFETY: forwarded from `load_direct`'s caller contract.
        let raw = unsafe { raw::RawLibrary::open(path)? };
        Ok(Self {
            raw,
            path: path.to_path_buf(),
            generation,
        })
    }

    /// Returns the reload generation number associated with this library.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns the filesystem path of the loaded shadow copy.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Resolves an exported pointer-sized symbol (such as a function pointer) from this library.
    ///
    /// # Safety
    /// The caller must ensure `T` is a pointer or function-pointer type matching the exact ABI
    /// signature exported under `name`.
    #[allow(unsafe_code)]
    pub unsafe fn symbol<T: Copy>(&self, name: &str) -> Result<T, HotLibraryError> {
        if std::mem::size_of::<T>() != std::mem::size_of::<*const ()>() {
            return Err(HotLibraryError::InvalidSymbolSize {
                symbol: name.to_owned(),
                size: std::mem::size_of::<T>(),
            });
        }
        // SAFETY: forwarded from caller's `symbol` contract; `self.raw` is pinned for the process
        // lifetime.
        let ptr = unsafe { self.raw.symbol_ptr(name)? };
        // SAFETY: `size_of::<T>() == size_of::<*const ()>()` was verified above, `ptr` is a valid
        // non-null address returned by the dynamic loader, and `T` matches the exported ABI per
        // the caller's safety invariant.
        Ok(unsafe { std::ptr::read_unaligned((&ptr as *const *const ()).cast::<T>()) })
    }
}

/// Metadata for the latest shadow-copied `cdylib` announced by `rune dev --cdylib`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedCdylib {
    pub generation: u64,
    pub path: PathBuf,
}

fn staged_slot() -> &'static Mutex<Option<StagedCdylib>> {
    static STAGED: OnceLock<Mutex<Option<StagedCdylib>>> = OnceLock::new();
    STAGED.get_or_init(|| Mutex::new(None))
}

/// Records `staged` if its generation is strictly newer than the currently stored entry.
/// Returns `true` when the slot was updated.
pub(crate) fn record_staged(staged: StagedCdylib) -> bool {
    if let Ok(mut guard) = staged_slot().lock() {
        let should_replace = guard
            .as_ref()
            .is_none_or(|prev| staged.generation > prev.generation);
        if should_replace {
            *guard = Some(staged);
            return true;
        }
    }
    false
}

/// Takes and clears the latest pending staged `cdylib`, if any.
pub fn take_staged_cdylib() -> Option<StagedCdylib> {
    staged_slot().lock().ok().and_then(|mut g| g.take())
}

/// Returns a clone of the latest pending staged `cdylib` without consuming it.
pub fn latest_staged_cdylib() -> Option<StagedCdylib> {
    staged_slot().lock().ok().and_then(|g| g.clone())
}

fn control_writer_slot() -> &'static Mutex<Option<TcpStream>> {
    static WRITER: OnceLock<Mutex<Option<TcpStream>>> = OnceLock::new();
    WRITER.get_or_init(|| Mutex::new(None))
}

pub(crate) fn set_control_writer(stream: Option<TcpStream>) {
    let previous = {
        let Ok(mut guard) = control_writer_slot().lock() else {
            return;
        };
        std::mem::replace(&mut *guard, stream)
    };
    drop(previous);
}

/// Formats a bidirectional `RESTART_REQUIRED <generation>\n` control line sent back to
/// `rune dev --cdylib`.
pub(crate) fn format_restart_required_line(generation: u64) -> String {
    format!("RESTART_REQUIRED {generation}\n")
}

/// Parses a `RESTART_REQUIRED <generation>` control line.
#[cfg(test)]
pub(crate) fn parse_restart_required_line(line: &str) -> Option<u64> {
    let rest = line.trim().strip_prefix("RESTART_REQUIRED ")?;
    rest.trim().parse::<u64>().ok()
}

/// Sends `RESTART_REQUIRED <generation>\n` back over the active `RUNE_HOT_CDYLIB_CONTROL`
/// stream so `rune dev --cdylib` can save `DevState` and restart cleanly after a state schema
/// change. Returns `true` when the request was flushed to the control socket.
pub fn send_restart_required(generation: u64) -> bool {
    let writer = {
        let Ok(guard) = control_writer_slot().lock() else {
            return false;
        };
        guard.as_ref().and_then(|stream| stream.try_clone().ok())
    };
    let Some(mut stream) = writer else {
        return false;
    };
    stream
        .set_write_timeout(Some(Duration::from_millis(250)))
        .ok();
    let payload = format_restart_required_line(generation);
    let ok = stream.write_all(payload.as_bytes()).is_ok() && stream.flush().is_ok();
    if !ok {
        set_control_writer(None);
    }
    ok
}

/// Parses a single `RELOAD <generation> <path>` line sent over `RUNE_HOT_CDYLIB_CONTROL`.
pub(crate) fn parse_reload_line(line: &str) -> Option<StagedCdylib> {
    let rest = line.trim().strip_prefix("RELOAD ")?;
    let (gen_str, path_str) = rest.split_once(' ')?;
    let generation = gen_str.parse::<u64>().ok()?;
    let path_trimmed = path_str.trim();
    if path_trimmed.is_empty() {
        return None;
    }
    Some(StagedCdylib {
        generation,
        path: PathBuf::from(path_trimmed),
    })
}

/// Reads `current.json` written by `rune dev --cdylib` inside `dir`.
pub(crate) fn read_staged_manifest(dir: &Path) -> Option<StagedCdylib> {
    let bytes = fs::read(dir.join("current.json")).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let generation = value.get("generation")?.as_u64()?;
    let path = value.get("path")?.as_str()?;
    if path.is_empty() {
        return None;
    }
    Some(StagedCdylib {
        generation,
        path: PathBuf::from(path),
    })
}

/// Reconciles `dir/current.json` into the staged slot and wakes `hub` when a newer generation
/// was already published before or during socket connection.
pub(crate) fn reconcile_staged_manifest(dir: &Path, hub: &'static Hub) -> bool {
    if let Some(manifest) = read_staged_manifest(dir)
        && record_staged(manifest)
    {
        hub.patched();
        return true;
    }
    false
}

/// Connects to `RUNE_HOT_CDYLIB_CONTROL` FIRST and then reconciles `RUNE_HOT_CDYLIB_DIR/current.json`
/// so reload notifications published during connect are never missed.
///
/// Returns `true` when native `cdylib` mode is active.
pub(crate) fn connect_cdylib_listener(hub: &'static Hub) -> bool {
    let var = rune_core::env::var;
    let dir = var(CDYLIB_DIR_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let control = var(CDYLIB_CONTROL_ENV).filter(|v| !v.is_empty());
    if dir.is_none() && control.is_none() {
        return false;
    }

    let Some(addr) = control.and_then(|s| s.parse::<SocketAddr>().ok()) else {
        if let Some(ref staging_dir) = dir {
            let _ = reconcile_staged_manifest(staging_dir, hub);
        }
        return true;
    };

    std::thread::Builder::new()
        .name("rune-hot-cdylib".into())
        .spawn(move || {
            let stream = match TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
                Ok(stream) => stream,
                Err(_) => {
                    eprintln!("rune-hot: could not connect to cdylib control socket at {addr}");
                    if let Some(ref staging_dir) = dir {
                        let _ = reconcile_staged_manifest(staging_dir, hub);
                    }
                    return;
                }
            };
            stream.set_nodelay(true).ok();
            if let Ok(writer) = stream.try_clone() {
                set_control_writer(Some(writer));
            }
            // Reconcile manifest AFTER subscribing to the control socket so any reload published
            // concurrently with startup/connect is observed without a race window.
            if let Some(ref staging_dir) = dir {
                let _ = reconcile_staged_manifest(staging_dir, hub);
            }
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if let Some(staged) = parse_reload_line(&line)
                            && record_staged(staged)
                        {
                            hub.patched();
                        }
                    }
                }
            }
            set_control_writer(None);
        })
        .ok();
    true
}

#[cfg(test)]
#[path = "library_tests.rs"]
mod tests;
