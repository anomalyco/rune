//! Windows thin-launcher probe binary for Phase C3 torture & `v1 <-> v2` bridge suites.
//!
//! Mirrors packaged thin-launcher behavior (`apps/desktop-thin` + `apps/desktop-library`):
//! - Embeds a frozen `"1.1.0"` PE `ProductVersion` inside the `.exe` (`build.rs`).
//! - On `--apply-update`, parses `--staged <dir>` before `--` and hard-links (or copies)
//!   `<staged>\<companion>.dll` to `<current_exe>.with_extension("dll")` **before** calling
//!   `LoadLibraryW`, so the helper loads the new version's library from `updates\` rather than
//!   locking `<staged>`.
//! - Calls `LoadLibraryW` (creating a real Win32 `SEC_IMAGE` mapping on the companion `.dll`),
//!   reads the companion DLL's 256-byte `ProbeStampSlot` (`rune_thin_probe_read_stamp`), and
//!   dispatches `--apply-update`, `--version`, or normal readiness receipt execution.

#[cfg(windows)]
fn main() {
    std::process::exit(win_thin::run());
}

#[cfg(not(windows))]
fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--version") {
        println!("rune-thin-probe 1.1.0 (dev)");
        return;
    }
    if args.get(1).map(String::as_str) == Some("--apply-update") {
        rune_update::apply::run_if_asked(|| None);
    }
}

#[cfg(windows)]
mod win_thin {
    use std::ffi::{OsStr, c_void};
    use std::io::Write as _;
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use rune_core::handoff;
    use rune_core::time::now;
    use rune_update::fault;
    use rune_update::windows::supervisor::COMPANION_DLL_ENV;

    const SLOT_LEN: usize = 256;
    const ENTRY_NAME: &[u8] = b"rune_thin_probe_read_stamp\0";

    #[allow(unsafe_code)]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    }

    struct StampInfo {
        app: String,
        version: String,
        channel: String,
        mode: String,
        extra_u64: u64,
    }

    fn wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain([0]).collect()
    }

    #[allow(unsafe_code)]
    fn load_library(path: &Path) -> Option<*mut c_void> {
        let w = wide(path.as_os_str());
        // SAFETY: `w` is a NUL-terminated UTF-16 path; module stays loaded for the process lifetime.
        let module = unsafe { LoadLibraryW(w.as_ptr()) };
        (!module.is_null()).then_some(module)
    }

    #[allow(unsafe_code)]
    fn read_dll_stamp(module: *mut c_void) -> Option<StampInfo> {
        // SAFETY: `module` is a live handle from `LoadLibraryW` and `ENTRY_NAME` is NUL-terminated.
        let sym = unsafe { GetProcAddress(module, ENTRY_NAME.as_ptr()) };
        if sym.is_null() {
            return None;
        }
        // SAFETY: `rune_thin_probe_read_stamp` is exported by `probe_shim_dll.dll` with exact C ABI.
        let func: unsafe extern "C" fn(*mut u8, usize) -> usize =
            unsafe { std::mem::transmute(sym) };
        let mut raw = [0u8; SLOT_LEN];
        // SAFETY: `raw` owns `SLOT_LEN` writable bytes.
        let written = unsafe { func(raw.as_mut_ptr(), SLOT_LEN) };
        if written != SLOT_LEN || &raw[..8] != b"RNUPRBE1" {
            return None;
        }
        let str_at = |start: usize, end: usize| -> String {
            let slice = &raw[start..end];
            let len = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
            String::from_utf8_lossy(&slice[..len]).into_owned()
        };
        let mut extra = [0u8; 8];
        extra.copy_from_slice(&raw[232..240]);
        Some(StampInfo {
            app: str_at(8, 40),
            version: str_at(40, 104),
            channel: str_at(104, 136),
            mode: str_at(136, 232),
            extra_u64: u64::from_le_bytes(extra),
        })
    }

    /// Mirrors `apps/desktop-thin` (`R-03`): on `--apply-update`, locates `--staged <dir>` before
    /// `--`, removes any stale `<helper>.dll`, and hard-links (or copies) `<staged>\<dll>` beside
    /// `<helper>.exe` BEFORE `LoadLibraryW` maps it.
    fn link_staged_before_load(library: &Path) -> Option<()> {
        let mut args = std::env::args_os().skip(1);
        if args.next()? != "--apply-update" {
            return None;
        }
        let own: Vec<std::ffi::OsString> = args.take_while(|a| a != "--").collect();
        let staged_idx = own.iter().position(|a| a == "--staged")?;
        let staged_dir = PathBuf::from(own.get(staged_idx + 1)?);

        let dll_name = std::env::var_os(COMPANION_DLL_ENV)
            .and_then(|v| v.into_string().ok())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let exe_idx = own.iter().position(|a| a == "--exe")?;
                let exe = PathBuf::from(own.get(exe_idx + 1)?);
                Some(
                    exe.with_extension("dll")
                        .file_name()?
                        .to_string_lossy()
                        .into_owned(),
                )
            })
            .unwrap_or_else(|| "rune-update-thin-probe.dll".to_owned());

        let staged_dll = staged_dir.join(dll_name);
        if !staged_dll.is_file() {
            return None;
        }
        std::fs::remove_file(library).ok();
        std::fs::hard_link(&staged_dll, library)
            .or_else(|_| std::fs::copy(&staged_dll, library).map(|_| ()))
            .ok()
    }

    pub fn run() -> i32 {
        let Ok(exe) = std::env::current_exe() else {
            return 101;
        };
        let library = exe.with_extension("dll");
        let is_apply = std::env::args_os().nth(1).as_deref() == Some(OsStr::new("--apply-update"));
        if is_apply {
            let _ = link_staged_before_load(&library);
        }
        let Some(module) = load_library(&library) else {
            eprintln!(
                "thin-probe: failed to load {} ({})",
                library.display(),
                std::io::Error::last_os_error()
            );
            return 102;
        };
        let Some(stamp) = read_dll_stamp(module) else {
            eprintln!(
                "thin-probe: failed to read stamp from {}",
                library.display()
            );
            return 103;
        };

        if is_apply {
            rune_update::apply::run_if_asked(|| None);
            return 0;
        }

        let first = std::env::args().nth(1);
        if first.as_deref() == Some("--version") {
            writeln!(
                std::io::stdout(),
                "{} {} ({})",
                stamp.app,
                stamp.version,
                stamp.channel
            )
            .ok();
            std::io::stdout().flush().ok();
            return 0;
        }

        let plan = fault::current_plan();
        let mode = plan
            .as_ref()
            .and_then(|p| p.mode.clone())
            .unwrap_or(stamp.mode);
        let slow_ms = plan
            .as_ref()
            .map(|p| p.slow_parent_exit_ms)
            .filter(|&v| v > 0)
            .unwrap_or(stamp.extra_u64);

        if mode == "crash_before_m" {
            return 42;
        }

        // SAFETY: called once on the main thread at process startup before spawning any threads.
        #[allow(unsafe_code)]
        unsafe {
            handoff::enter_main(Some("OPENCODE_UPDATE"));
        }

        if mode == "crash_after_g_before_r" {
            return 43;
        }

        if let Some(ms_str) = mode.strip_prefix("slow_parent_exit_ms:")
            && let Ok(ms) = ms_str.parse::<u64>()
        {
            std::thread::sleep(Duration::from_millis(ms));
        } else if slow_ms > 0 {
            std::thread::sleep(Duration::from_millis(slow_ms));
        }

        if mode == "install_on_quit" {
            return 0;
        }

        handoff::signal_ready();
        if let Some(dir) = handoff::resolve_ready_dir() {
            let receipt = handoff::ReadyReceipt::new(
                std::process::id(),
                format!("app.{}", stamp.app),
                0,
                stamp.version,
            );
            if let Some(res) = receipt.write_in(Some(dir.as_os_str())) {
                res.ok();
            }
        }
        let _ = now();
        0
    }
}
