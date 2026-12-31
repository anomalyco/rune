use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::frame::stage::FrameStage;

use super::format::{
    MAX_REPORT_FILE_BYTES, ModuleEntry, ModuleSnapshot, REPORT_BUF_LEN, RawCrash, parse_report,
    write_report,
};
use super::{
    CrashKind, MAX_CRASH_REPORTS, prune_dir, resolve_dir_with, take_crash_reports_in,
};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "rune-crash-test-{label}-{}-{seq}",
            std::process::id()
        ));
        drop(std::fs::remove_dir_all(&path));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        drop(std::fs::remove_dir_all(&self.0));
    }
}

#[test]
fn report_round_trip_preserves_fields_and_escapes() {
    let modules = ModuleSnapshot::from_vec(vec![
        ModuleEntry::new(
            0x1000,
            0x3000,
            0x1000,
            b"my\tapp",
            b"11223344-5566-7788-99aa-bbccddeeff00",
        ),
        ModuleEntry::new(0x5000, 0x6000, 0x5000, b"libfoo.dylib", b""),
    ]);
    let pcs = [0x1234, 0x5010, 0x9999];
    let raw = RawCrash {
        kind: CrashKind::Signal(6),
        fault_address: Some(0xdead_beef),
        backend: Some("metal"),
        frame_stage: Some(FrameStage::Encode),
        exc_name: b"NSInvalidArgumentException",
        exc_reason: b"line1\nline2\t\\slash\r\0end",
        pcs: &pcs,
        modules: Some(&modules),
    };
    let mut buf = [0u8; REPORT_BUF_LEN];
    let len = write_report(&mut buf, &raw);
    let parsed = parse_report(&buf[..len]).expect("valid report");

    assert_eq!(parsed.kind, CrashKind::Signal(6));
    assert_eq!(parsed.kind.name(), Some("SIGABRT"));
    assert_eq!(parsed.fault_address, Some(0xdead_beef));
    assert_eq!(parsed.rune_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(parsed.os, std::env::consts::OS);
    assert_eq!(parsed.arch, std::env::consts::ARCH);
    assert_eq!(parsed.backend.as_deref(), Some("metal"));
    assert_eq!(parsed.frame_stage, Some(FrameStage::Encode));
    assert_eq!(
        parsed.exception_name.as_deref(),
        Some("NSInvalidArgumentException")
    );
    assert_eq!(
        parsed.exception_reason.as_deref(),
        Some("line1\nline2\t\\slash\rend")
    );
    assert_eq!(parsed.frames.len(), 3);
    assert_eq!(parsed.frames[0].module, "my\tapp");
    assert_eq!(
        parsed.frames[0].build_id.as_deref(),
        Some("11223344-5566-7788-99aa-bbccddeeff00")
    );
    assert_eq!(parsed.frames[0].offset, 0x234);
    assert_eq!(parsed.frames[1].module, "libfoo.dylib");
    assert_eq!(parsed.frames[1].build_id, None);
    assert_eq!(parsed.frames[1].offset, 0x10);
    assert_eq!(parsed.frames[2].module, "");
    assert_eq!(parsed.frames[2].offset, 0x9999);

    // `details()` omits `exception_reason` so callers don't accidentally leak app data.
    let details = parsed.details();
    assert!(details.contains("NSInvalidArgumentException"));
    assert!(!details.contains("line1"));
}

#[test]
fn report_round_trip_windows_exception_and_objc() {
    let mut buf = [0u8; REPORT_BUF_LEN];
    let len = write_report(
        &mut buf,
        &RawCrash {
            kind: CrashKind::Exception(0xC000_0005),
            fault_address: None,
            backend: Some("dx12"),
            frame_stage: None,
            exc_name: &[],
            exc_reason: &[],
            pcs: &[],
            modules: None,
        },
    );
    let parsed = parse_report(&buf[..len]).unwrap();
    assert_eq!(parsed.kind, CrashKind::Exception(0xC000_0005));
    assert_eq!(parsed.kind.name(), Some("EXCEPTION_ACCESS_VIOLATION"));
    assert_eq!(parsed.backend.as_deref(), Some("dx12"));
    assert_eq!(parsed.frame_stage, None);

    let len = write_report(
        &mut buf,
        &RawCrash {
            kind: CrashKind::ObjCException,
            fault_address: None,
            backend: None,
            frame_stage: None,
            exc_name: b"NSRangeException",
            exc_reason: b"index 3",
            pcs: &[],
            modules: None,
        },
    );
    let parsed = parse_report(&buf[..len]).unwrap();
    assert_eq!(parsed.kind, CrashKind::ObjCException);
    assert_eq!(parsed.exception_name.as_deref(), Some("NSRangeException"));
    assert_eq!(parsed.exception_reason.as_deref(), Some("index 3"));
}

#[test]
fn queue_delivers_oldest_first_caps_and_deletes_before_returning() {
    let dir = TempDir::new("queue");
    // Unrelated file must be ignored and preserved.
    let keep = dir.0.join("notes.txt");
    std::fs::write(&keep, b"keep me").unwrap();
    // Malformed and oversized reports are deleted and skipped.
    std::fs::write(dir.0.join("crash-00000000000000000001-1.report"), b"garbage").unwrap();
    std::fs::write(
        dir.0.join("crash-00000000000000000002-1.report"),
        vec![b'x'; (MAX_REPORT_FILE_BYTES + 1) as usize],
    )
    .unwrap();

    for i in 0..7 {
        let mut buf = [0u8; 512];
        let len = write_report(
            &mut buf,
            &RawCrash {
                kind: CrashKind::Signal(100 + i),
                fault_address: None,
                backend: None,
                frame_stage: None,
                exc_name: &[],
                exc_reason: &[],
                pcs: &[],
                modules: None,
            },
        );
        let name = format!("crash-{:020}-1.report", 10 + i);
        std::fs::write(dir.0.join(name), &buf[..len]).unwrap();
    }

    let first = take_crash_reports_in(&dir.0);
    assert_eq!(first.len(), MAX_CRASH_REPORTS);
    let codes: Vec<_> = first.iter().map(|r| r.kind).collect();
    assert_eq!(
        codes,
        vec![
            CrashKind::Signal(100),
            CrashKind::Signal(101),
            CrashKind::Signal(102),
            CrashKind::Signal(103),
            CrashKind::Signal(104),
        ]
    );

    let second = take_crash_reports_in(&dir.0);
    let codes: Vec<_> = second.iter().map(|r| r.kind).collect();
    assert_eq!(codes, vec![CrashKind::Signal(105), CrashKind::Signal(106)]);

    assert!(take_crash_reports_in(&dir.0).is_empty());
    assert!(keep.exists());
}

#[test]
fn prune_dir_keeps_newest_reports() {
    let dir = TempDir::new("prune");
    for i in 0..8 {
        let name = format!("crash-{:020}-1.report", i);
        std::fs::write(
            dir.0.join(name),
            format!("rune-crash 1\nkind=signal\ncode={i}\n"),
        )
        .unwrap();
    }
    prune_dir(&dir.0, MAX_CRASH_REPORTS);
    let remaining = take_crash_reports_in(&dir.0);
    let codes: Vec<_> = remaining.iter().map(|r| r.kind).collect();
    assert_eq!(
        codes,
        vec![
            CrashKind::Signal(3),
            CrashKind::Signal(4),
            CrashKind::Signal(5),
            CrashKind::Signal(6),
            CrashKind::Signal(7),
        ]
    );
}

#[test]
fn resolve_dir_requires_explicit_dir_or_app_id() {
    let root = TempDir::new("dirs");
    let rooted = |id: &str| Some(rune_core::dirs::AppDirs::rooted(&root.0, id));

    assert_eq!(resolve_dir_with(None, None, rooted), None);
    assert_eq!(resolve_dir_with(None, Some("   "), rooted), None);
    assert_eq!(
        resolve_dir_with(Some(std::path::Path::new("")), Some("com.example.app"), rooted),
        None
    );

    let from_id = resolve_dir_with(None, Some("com.example.app"), rooted).unwrap();
    assert_eq!(
        from_id,
        root.0.join("state").join("com.example.app").join("crashes")
    );

    let custom = root.0.join("custom");
    assert_eq!(
        resolve_dir_with(Some(&custom), Some("com.example.app"), rooted),
        Some(custom)
    );
}

#[test]
fn app_builders_opt_in_cleanly() {
    let spec = crate::AppSpec::new("CrashTest", (320.0, 240.0), || (), |_, _| crate::el::el());
    let plain = crate::App::new(spec);
    assert!(!plain.crash.is_enabled());

    let spec = crate::AppSpec::new("CrashTest", (320.0, 240.0), || (), |_, _| crate::el::el());
    let with_dir = crate::App::new(spec).capture_crashes("custom-crashes");
    assert!(with_dir.crash.is_enabled());

    let spec = crate::AppSpec::new("CrashTest", (320.0, 240.0), || (), |_, _| crate::el::el());
    let with_hook = crate::App::new(spec).on_crash(|_, _, _| {});
    assert!(with_hook.crash.is_enabled());
}

#[test]
fn stage_breadcrumb_tracks_nested_guards_when_enabled() {
    use rune_present::timing::stage::{
        StageGuard, current_stage_breadcrumb, enable_stage_breadcrumb,
    };
    enable_stage_breadcrumb();
    {
        let _outer = StageGuard::enter(FrameStage::Redraw);
        assert_eq!(current_stage_breadcrumb(), Some(FrameStage::Redraw));
        {
            let _inner = StageGuard::enter(FrameStage::Encode);
            assert_eq!(current_stage_breadcrumb(), Some(FrameStage::Encode));
        }
        assert_eq!(current_stage_breadcrumb(), Some(FrameStage::Redraw));
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
fn run_crash_child(mode: &str, dir: &std::path::Path) -> std::process::ExitStatus {
    run_crash_child_with_lib(mode, dir, None)
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
fn run_crash_child_with_lib(
    mode: &str,
    dir: &std::path::Path,
    late_lib: Option<&std::path::Path>,
) -> std::process::ExitStatus {
    let exe = std::env::current_exe().expect("current_exe");
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--exact")
        .arg("app::crash::tests::crash_subprocess_entry")
        .arg("--nocapture")
        .env("RUNE_TEST_CRASH_MODE", mode)
        .env("RUNE_TEST_CRASH_DIR", dir);
    if let Some(lib) = late_lib {
        cmd.env("RUNE_TEST_LATE_LIB", lib);
    }
    cmd.status().expect("spawn crash child")
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn run_crash_child_timeout(
    mode: &str,
    dir: &std::path::Path,
    stderr_path: Option<&std::path::Path>,
    timeout: std::time::Duration,
) -> std::process::ExitStatus {
    let exe = std::env::current_exe().expect("current_exe");
    let stderr = match stderr_path {
        Some(p) => std::process::Stdio::from(std::fs::File::create(p).expect("create stderr file")),
        None => std::process::Stdio::null(),
    };
    let mut child = std::process::Command::new(exe)
        .arg("--exact")
        .arg("app::crash::tests::crash_subprocess_entry")
        .arg("--nocapture")
        .env("RUNE_TEST_CRASH_MODE", mode)
        .env("RUNE_TEST_CRASH_DIR", dir)
        .stdout(std::process::Stdio::null())
        .stderr(stderr)
        .spawn()
        .expect("spawn crash child");
    let deadline = rune_core::time::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().expect("poll crash child") {
            return status;
        }
        if rune_core::time::now() >= deadline {
            drop(child.kill());
            drop(child.wait());
            panic!("crash child ({mode}) timed out after {timeout:?}");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[cfg(target_os = "macos")]
#[path = "stack_overflow_tests.rs"]
mod stack_overflow_tests;

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
#[test]
#[allow(unsafe_code)]
fn crash_subprocess_entry() {
    let Some(mode) = std::env::var_os("RUNE_TEST_CRASH_MODE") else {
        return;
    };
    let dir = PathBuf::from(std::env::var_os("RUNE_TEST_CRASH_DIR").expect("dir"));
    let mode = mode.to_string_lossy();

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::os::unix::ffi::OsStrExt;
        use std::sync::atomic::AtomicPtr;

        static MARKER_PATH: AtomicPtr<libc::c_char> = AtomicPtr::new(std::ptr::null_mut());

        unsafe extern "C" fn prior_sigsegv(
            _sig: libc::c_int,
            _info: *mut libc::siginfo_t,
            _uc: *mut std::ffi::c_void,
        ) {
            let p = MARKER_PATH.load(Ordering::Acquire);
            if !p.is_null() {
                // SAFETY: `p` is a leaked NUL-terminated path; `open`/`write`/`close` are
                // async-signal-safe.
                unsafe {
                    let fd = libc::open(
                        p,
                        libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
                        0o600 as libc::c_uint,
                    );
                    if fd >= 0 {
                        libc::write(fd, b"ok".as_ptr().cast(), 2);
                        libc::close(fd);
                    }
                }
            }
            // SAFETY: Exit immediately with a distinct non-zero code after proving chaining ran.
            unsafe { libc::_exit(42) };
        }

        unsafe extern "C" fn prior_sigsegv_resethand(
            sig: libc::c_int,
            _info: *mut libc::siginfo_t,
            _uc: *mut std::ffi::c_void,
        ) {
            // SAFETY: `sigaction` and `_exit` are async-signal-safe; verify `SIG_DFL` is active.
            unsafe {
                let mut cur: libc::sigaction = core::mem::zeroed();
                let ok = libc::sigaction(sig, std::ptr::null(), &mut cur) == 0
                    && cur.sa_sigaction == libc::SIG_DFL;
                libc::_exit(if ok { 43 } else { 99 });
            }
        }

        unsafe extern "C" fn prior_sigsegv_return(
            sig: libc::c_int,
            _info: *mut libc::siginfo_t,
            _uc: *mut std::ffi::c_void,
        ) {
            // SAFETY: `pthread_sigmask`, `sigismember`, and `_exit` are async-signal-safe; verify
            // `sig` stays unblocked while the chained handler executes.
            unsafe {
                let mut mask: libc::sigset_t = core::mem::zeroed();
                if libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut mask) != 0
                    || libc::sigismember(&mask, sig) != 0
                {
                    libc::_exit(97);
                }
            }
        }

        if mode == "sigsegv_chain"
            || mode == "sigsegv_chain_resethand"
            || mode == "sigsegv_chain_return"
        {
            let mut bytes = dir.join("chained.marker").as_os_str().as_bytes().to_vec();
            bytes.push(0);
            let leaked = Box::leak(bytes.into_boxed_slice());
            MARKER_PATH.store(leaked.as_mut_ptr().cast(), Ordering::Release);
            let (flags, handler) = match mode.as_ref() {
                "sigsegv_chain_resethand" => (
                    libc::SA_SIGINFO | libc::SA_RESETHAND,
                    prior_sigsegv_resethand as *const () as usize,
                ),
                "sigsegv_chain_return" => {
                    (libc::SA_SIGINFO, prior_sigsegv_return as *const () as usize)
                }
                _ => (libc::SA_SIGINFO, prior_sigsegv as *const () as usize),
            };
            // SAFETY: Install a prior `SA_SIGINFO` handler before Rune's crash capture.
            unsafe {
                let mut act: libc::sigaction = core::mem::zeroed();
                libc::sigemptyset(&mut act.sa_mask);
                act.sa_flags = flags;
                act.sa_sigaction = handler;
                libc::sigaction(libc::SIGSEGV, &act, std::ptr::null_mut());
            }
        }

        assert!(super::install_in(&dir));
        #[cfg(target_os = "macos")]
        super::record_backend(rune_core::adapter_info::Backend::Metal);
        #[cfg(target_os = "linux")]
        super::record_backend(rune_core::adapter_info::Backend::Vulkan);
        let _stage = rune_present::timing::stage::StageGuard::enter(FrameStage::Encode);

        match mode.as_ref() {
            "sigabrt" => {
                // SAFETY: Intentionally abort the dedicated test subprocess.
                unsafe { libc::abort() };
            }
            "sigsegv_chain" | "sigsegv_chain_resethand" => {
                // SAFETY: Intentionally raise `SIGSEGV` in the dedicated test subprocess.
                unsafe { libc::raise(libc::SIGSEGV) };
            }
            "sigsegv_chain_return" => {
                // SAFETY: Raise a software `SIGSEGV` handled by `prior_sigsegv_return`, then check
                // that its original handler and flags (without our guard flags) were restored.
                unsafe {
                    libc::raise(libc::SIGSEGV);
                    let mut cur: libc::sigaction = core::mem::zeroed();
                    let ok = libc::sigaction(libc::SIGSEGV, std::ptr::null(), &mut cur) == 0
                        && cur.sa_sigaction == prior_sigsegv_return as *const () as usize
                        && (cur.sa_flags & (libc::SA_NODEFER | libc::SA_RESETHAND)) == 0;
                    libc::_exit(if ok { 44 } else { 98 });
                }
            }
            #[cfg(target_os = "macos")]
            m if stack_overflow_tests::run_subprocess_mode(m) => {}
            "late_library" => {
                let lib_path =
                    PathBuf::from(std::env::var_os("RUNE_TEST_LATE_LIB").expect("late lib"));
                let mut c_path = lib_path.as_os_str().as_bytes().to_vec();
                c_path.push(0);
                // SAFETY: Load the freshly compiled test cdylib *after* `install_in` and
                // `record_backend`, then invoke its faulting export in this dedicated child.
                unsafe {
                    let handle = libc::dlopen(c_path.as_ptr().cast(), libc::RTLD_NOW);
                    assert!(!handle.is_null(), "dlopen failed for {}", lib_path.display());
                    let sym = libc::dlsym(handle, c"rune_test_late_fault".as_ptr());
                    assert!(!sym.is_null(), "dlsym failed for rune_test_late_fault");
                    let mut info: libc::Dl_info = core::mem::zeroed();
                    if libc::dladdr(sym, &mut info) != 0 && !info.dli_fbase.is_null() {
                        let expected_off = (sym as usize).saturating_sub(info.dli_fbase as usize);
                        drop(std::fs::write(dir.join("expected.off"), expected_off.to_string()));
                    }
                    let fault: extern "C" fn() = core::mem::transmute(sym);
                    fault();
                }
            }
            #[cfg(target_os = "macos")]
            "objc_exception" => {
                use rune_objc::runtime::{objc_msgSend, sel_registerName};
                use std::ffi::c_void;
                unsafe extern "C" {
                    fn objc_getClass(name: *const libc::c_char) -> *mut c_void;
                    fn NSGetUncaughtExceptionHandler() -> Option<unsafe extern "C" fn(*mut c_void)>;
                }
                // SAFETY: Construct an `NSException` via public Foundation APIs, invoke the
                // installed uncaught exception handler, and abort (matching `objc_terminate`).
                unsafe {
                    let ns_string = objc_getClass(c"NSString".as_ptr());
                    let ns_exc = objc_getClass(c"NSException".as_ptr());
                    let sel_str = sel_registerName(c"stringWithUTF8String:".as_ptr()).unwrap();
                    let sel_exc =
                        sel_registerName(c"exceptionWithName:reason:userInfo:".as_ptr()).unwrap();
                    let mk_str: unsafe extern "C" fn(
                        *mut c_void,
                        rune_objc::runtime::Sel,
                        *const libc::c_char,
                    ) -> *mut c_void = core::mem::transmute(objc_msgSend as *const ());
                    let mk_exc: unsafe extern "C" fn(
                        *mut c_void,
                        rune_objc::runtime::Sel,
                        *mut c_void,
                        *mut c_void,
                        *mut c_void,
                    ) -> *mut c_void = core::mem::transmute(objc_msgSend as *const ());
                    let name = mk_str(ns_string, sel_str, c"RuneTestException".as_ptr());
                    let reason = mk_str(ns_string, sel_str, c"secret-payload".as_ptr());
                    let exc = mk_exc(ns_exc, sel_exc, name, reason, std::ptr::null_mut());
                    if let Some(handler) = NSGetUncaughtExceptionHandler() {
                        handler(exc);
                    }
                    libc::abort();
                }
            }
            other => panic!("unknown crash mode: {other}"),
        }
    }

    #[cfg(target_os = "windows")]
    {
        use std::ffi::c_void;
        use std::os::windows::ffi::OsStrExt;
        use std::sync::atomic::AtomicPtr;

        #[allow(clashing_extern_declarations)]
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetErrorMode(u_mode: u32) -> u32;
            fn RaiseException(
                dw_exception_code: u32,
                dw_exception_flags: u32,
                n_number_of_arguments: u32,
                lp_arguments: *const usize,
            );
            fn SetUnhandledExceptionFilter(
                filter: Option<unsafe extern "system" fn(*mut c_void) -> i32>,
            ) -> Option<unsafe extern "system" fn(*mut c_void) -> i32>;
        }

        static MARKER_PATH: AtomicPtr<u16> = AtomicPtr::new(std::ptr::null_mut());

        unsafe extern "system" fn prior_filter(_info: *mut c_void) -> i32 {
            let p = MARKER_PATH.load(Ordering::Acquire);
            if !p.is_null() {
                // SAFETY: `p` is a leaked NUL-terminated UTF-16 path.
                unsafe {
                    let h = rune_win32::Win32::Storage::FileSystem::CreateFileW(
                        p,
                        rune_win32::Win32::Foundation::GENERIC_WRITE,
                        rune_win32::Win32::Storage::FileSystem::FILE_SHARE_READ,
                        std::ptr::null(),
                        2,
                        rune_win32::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL,
                        std::ptr::null_mut(),
                    );
                    if h != rune_win32::Win32::Foundation::INVALID_HANDLE_VALUE && !h.is_null() {
                        let mut written = 0u32;
                        rune_win32::Win32::Storage::FileSystem::WriteFile(
                            h,
                            b"ok".as_ptr(),
                            2,
                            &mut written,
                            std::ptr::null_mut(),
                        );
                        rune_win32::Win32::Foundation::CloseHandle(h);
                    }
                }
            }
            1 // EXCEPTION_EXECUTE_HANDLER: terminate cleanly without WER dialog.
        }

        // SAFETY: Suppress Windows Error Reporting crash dialogs in the test subprocess.
        unsafe {
            SetErrorMode(0x0001 | 0x0002);
        }

        let mut wide: Vec<u16> = dir.join("chained.marker").as_os_str().encode_wide().collect();
        wide.push(0);
        let leaked = Box::leak(wide.into_boxed_slice());
        MARKER_PATH.store(leaked.as_mut_ptr(), Ordering::Release);
        // SAFETY: Install a prior unhandled exception filter before Rune's crash capture.
        unsafe {
            SetUnhandledExceptionFilter(Some(prior_filter));
        }

        assert!(super::install_in(&dir));
        super::record_backend(rune_core::adapter_info::Backend::Dx12);
        let _stage = rune_present::timing::stage::StageGuard::enter(FrameStage::Encode);

        match mode.as_ref() {
            "access_violation" => {
                // SAFETY: Intentionally raise a non-continuable exception in the test subprocess.
                unsafe { RaiseException(0xC000_0005, 1, 0, std::ptr::null()) };
            }
            "late_library" => {
                #[allow(clashing_extern_declarations)]
                #[link(name = "kernel32")]
                unsafe extern "system" {
                    fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
                    fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *mut c_void;
                }
                let lib_path =
                    PathBuf::from(std::env::var_os("RUNE_TEST_LATE_LIB").expect("late lib"));
                let mut lib_wide: Vec<u16> = lib_path.as_os_str().encode_wide().collect();
                lib_wide.push(0);
                // SAFETY: Load the freshly compiled test DLL *after* `install_in` and
                // `record_backend`, then invoke its faulting export in this dedicated child.
                unsafe {
                    let handle = LoadLibraryW(lib_wide.as_ptr());
                    assert!(!handle.is_null(), "LoadLibraryW failed for {}", lib_path.display());
                    let sym = GetProcAddress(handle, b"rune_test_late_fault\0".as_ptr());
                    assert!(!sym.is_null(), "GetProcAddress failed for rune_test_late_fault");
                    let expected_off = (sym as usize).saturating_sub(handle as usize);
                    drop(std::fs::write(dir.join("expected.off"), expected_off.to_string()));
                    let fault: extern "C" fn() = core::mem::transmute(sym);
                    fault();
                }
            }
            "stack_overflow" => {
                #[allow(unconditional_recursion)]
                #[inline(never)]
                fn recurse(n: u64) -> u64 {
                    let buf = [n; 64];
                    std::hint::black_box(&buf);
                    recurse(n.wrapping_add(1)).wrapping_add(buf[0])
                }
                let _ = std::hint::black_box(recurse(1));
            }
            other => panic!("unknown crash mode: {other}"),
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn forced_unix_sigabrt_and_chained_sigsegv_produce_reports() {
    let dir = TempDir::new("unix-abrt");
    let status = run_crash_child("sigabrt", &dir.0);
    assert!(!status.success());
    let reports = take_crash_reports_in(&dir.0);
    assert_eq!(reports.len(), 1);
    let r = &reports[0];
    assert_eq!(r.kind, CrashKind::Signal(libc::SIGABRT));
    assert_eq!(r.os, std::env::consts::OS);
    assert_eq!(r.frame_stage, Some(FrameStage::Encode));
    #[cfg(target_os = "macos")]
    assert_eq!(r.backend.as_deref(), Some("metal"));
    #[cfg(target_os = "linux")]
    assert_eq!(r.backend.as_deref(), Some("vulkan"));
    assert!(!r.frames.is_empty(), "expected at least one captured frame");
    assert!(
        r.frames.iter().any(|f| !f.module.is_empty()),
        "expected at least one resolved module: {:?}",
        r.frames
    );

    let dir2 = TempDir::new("unix-chain");
    let status2 = run_crash_child("sigsegv_chain", &dir2.0);
    assert_eq!(status2.code(), Some(42), "prior SIGSEGV handler must run");
    assert!(dir2.0.join("chained.marker").exists());
    let reports2 = take_crash_reports_in(&dir2.0);
    assert_eq!(reports2.len(), 1);
    assert_eq!(reports2[0].kind, CrashKind::Signal(libc::SIGSEGV));

    // macOS XNU honors `SA_RESETHAND` on delivery but omits it from `sigaction`'s `oact.sa_flags`,
    // so only Linux exposes a prior handler's `SA_RESETHAND` bit to `install`.
    #[cfg(target_os = "linux")]
    {
        let dir3 = TempDir::new("unix-chain-reset");
        let status3 = run_crash_child_timeout(
            "sigsegv_chain_resethand",
            &dir3.0,
            None,
            std::time::Duration::from_secs(5),
        );
        assert_eq!(status3.code(), Some(43), "SA_RESETHAND prior handler must see SIG_DFL");
    }

    let dir4 = TempDir::new("unix-chain-ret");
    let status4 = run_crash_child_timeout(
        "sigsegv_chain_return",
        &dir4.0,
        None,
        std::time::Duration::from_secs(5),
    );
    assert_eq!(status4.code(), Some(44), "returning prior handler must keep original flags");
}


#[cfg(target_os = "macos")]
#[test]
fn forced_macos_objc_exception_coalesces_with_sigabrt() {
    let dir = TempDir::new("macos-objc");
    let status = run_crash_child("objc_exception", &dir.0);
    assert!(!status.success());
    let reports = take_crash_reports_in(&dir.0);
    assert_eq!(reports.len(), 1, "ObjC exception + SIGABRT must yield one report");
    let r = &reports[0];
    assert_eq!(r.kind, CrashKind::Signal(libc::SIGABRT));
    assert_eq!(r.exception_name.as_deref(), Some("RuneTestException"));
    assert_eq!(r.exception_reason.as_deref(), Some("secret-payload"));
    assert!(!r.frames.is_empty());
    assert!(
        r.frames.iter().any(|f| f.build_id.is_some()),
        "expected Mach-O LC_UUID build ID on at least one frame"
    );
}

#[cfg(target_os = "windows")]
#[test]
fn forced_windows_exception_and_stack_overflow_produce_reports() {
    let dir = TempDir::new("win-av");
    let status = run_crash_child("access_violation", &dir.0);
    assert!(!status.success());
    assert!(dir.0.join("chained.marker").exists(), "prior filter must run");
    let reports = take_crash_reports_in(&dir.0);
    assert_eq!(reports.len(), 1);
    let r = &reports[0];
    assert_eq!(r.kind, CrashKind::Exception(0xC000_0005));
    assert_eq!(r.os, "windows");
    assert_eq!(r.backend.as_deref(), Some("dx12"));
    assert_eq!(r.frame_stage, Some(FrameStage::Encode));
    assert!(!r.frames.is_empty());
    assert!(
        r.frames.iter().any(|f| !f.module.is_empty() && f.build_id.is_some()),
        "expected resolved PE module with build ID: {:?}",
        r.frames
    );

    let dir2 = TempDir::new("win-so");
    let status2 = run_crash_child("stack_overflow", &dir2.0);
    assert!(!status2.success());
    let reports2 = take_crash_reports_in(&dir2.0);
    assert_eq!(reports2.len(), 1);
    assert_eq!(reports2[0].kind, CrashKind::Exception(0xC000_00FD));
}

#[test]
fn encode_u32_hex_and_late_module_cache() {
    use super::format::{LateModuleCache, encode_u32_hex};

    let mut buf = [0u8; 8];
    assert_eq!(encode_u32_hex(0, &mut buf), 1);
    assert_eq!(&buf[..1], b"0");
    assert_eq!(encode_u32_hex(0x1a, &mut buf), 2);
    assert_eq!(&buf[..2], b"1a");
    assert_eq!(encode_u32_hex(u32::MAX, &mut buf), 8);
    assert_eq!(&buf[..8], b"ffffffff");
    let mut tiny = [0u8; 3];
    assert_eq!(encode_u32_hex(0xabcde, &mut tiny), 3);
    assert_eq!(&tiny, b"abc");

    let mut cache = LateModuleCache::new();
    assert!(cache.find(0x1500).is_none());
    for i in 0..9usize {
        let base = 0x1000 * (i + 1);
        cache.insert(ModuleEntry::new(base, base + 0x100, base, b"lib", b"id"));
    }
    // Slot 0 (0x1000) was evicted by the 9th insert (0x9000).
    assert!(cache.find(0x1010).is_none());
    assert_eq!(cache.find(0x9010).map(|e| e.base), Some(0x9000));
    cache.clear();
    assert!(cache.find(0x9010).is_none());
}

#[test]
fn dynamic_table_insert_update_remove_evict_and_skip_busy() {
    use super::dynamic_table::DynamicTable;

    let table = DynamicTable::with_capacity(2);
    table.insert(&ModuleEntry::new(0x1000, 0x2000, 0x1000, b"a.dylib", b"11"));
    table.insert(&ModuleEntry::new(0x3000, 0x4000, 0x3000, b"b.dylib", b"22"));
    assert_eq!(table.find(0x1500).unwrap().name_bytes(), b"a.dylib");
    assert_eq!(table.find(0x3500).unwrap().build_id_bytes(), b"22");

    // Updating the same base replaces in place without evicting the other slot.
    table.insert(&ModuleEntry::new(0x1000, 0x2500, 0x1000, b"a2.dylib", b"33"));
    assert_eq!(table.find(0x2200).unwrap().name_bytes(), b"a2.dylib");
    assert_eq!(table.find(0x3500).unwrap().name_bytes(), b"b.dylib");

    // A slot marked mid-write (odd seq) is skipped without blocking.
    table.test_set_slot_busy(0, true);
    assert!(table.find(0x1500).is_none());
    assert_eq!(table.find(0x3500).unwrap().name_bytes(), b"b.dylib");
    table.test_set_slot_busy(0, false);
    assert_eq!(table.find(0x1500).unwrap().name_bytes(), b"a2.dylib");

    // Removing frees the slot for reuse.
    table.remove(0x1000);
    assert!(table.find(0x1500).is_none());
    table.insert(&ModuleEntry::new(0x5000, 0x6000, 0x5000, b"c.dylib", b"44"));
    assert_eq!(table.find(0x5500).unwrap().name_bytes(), b"c.dylib");
    assert_eq!(table.find(0x3500).unwrap().name_bytes(), b"b.dylib");

    // Inserting when full evicts in ring order so the newest library stays visible.
    table.insert(&ModuleEntry::new(0x7000, 0x8000, 0x7000, b"d.dylib", b"55"));
    assert_eq!(table.find(0x7500).unwrap().name_bytes(), b"d.dylib");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn parse_proc_maps_line_handles_paths_and_deleted_suffix() {
    use super::modules_unix::parse_proc_maps_line;

    let line = b"7f8a12001000-7f8a12002000 r-xp 00001000 08:0a 12345   /tmp/my dir/liblate.so (deleted)\n";
    let parsed = parse_proc_maps_line(line).expect("valid maps line");
    assert_eq!(parsed.start, 0x7f8a_1200_1000);
    assert_eq!(parsed.end, 0x7f8a_1200_2000);
    assert!(parsed.readable);
    assert_eq!(parsed.offset, 0x1000);
    assert_eq!(parsed.dev_major, 0x08);
    assert_eq!(parsed.dev_minor, 0x0a);
    assert_eq!(parsed.inode, 12345);
    assert_eq!(parsed.path, b"/tmp/my dir/liblate.so");

    let anon = parse_proc_maps_line(b"1000-2000 ---p 00000000 00:00 0\n").unwrap();
    assert!(!anon.readable);
    assert_eq!(anon.inode, 0);
    assert!(anon.path.is_empty());
    assert!(parse_proc_maps_line(b"not a maps line").is_none());
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
#[test]
fn late_loaded_library_crash_reports_module_offset_and_build_id() {
    let dir = TempDir::new("late-lib");
    let src = dir.0.join("late_fault.rs");
    std::fs::write(
        &src,
        concat!(
            "#[unsafe(no_mangle)]\n",
            "#[inline(never)]\n",
            "pub extern \"C\" fn rune_test_late_fault() {\n",
            "    let ptr = core::hint::black_box(0x10usize as *mut u32);\n",
            "    unsafe { core::ptr::write_volatile(ptr, 1); }\n",
            "}\n",
        ),
    )
    .expect("write late_fault.rs");

    #[cfg(target_os = "macos")]
    let lib_name = "librune_late_test.dylib";
    #[cfg(target_os = "linux")]
    let lib_name = "librune_late_test.so";
    #[cfg(target_os = "windows")]
    let lib_name = "rune_late_test.dll";

    let lib_path = dir.0.join(lib_name);
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let mut build = std::process::Command::new(rustc);
    build
        .arg("--edition=2024")
        .arg("--crate-type=cdylib")
        .arg("-C")
        .arg("opt-level=1")
        .arg("-C")
        .arg("panic=abort")
        .arg("-o")
        .arg(&lib_path)
        .arg(&src);
    #[cfg(target_os = "linux")]
    build.arg("-C").arg("link-arg=-Wl,--build-id");
    let out = build.output().expect("invoke rustc for late cdylib");
    assert!(
        out.status.success(),
        "failed to compile test cdylib: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let report_dir = dir.0.join("reports");
    let status = run_crash_child_with_lib("late_library", &report_dir, Some(&lib_path));
    assert!(!status.success(), "late-library crash child should fail");

    let reports = take_crash_reports_in(&report_dir);
    assert_eq!(reports.len(), 1, "expected one crash report");
    let frame0 = reports[0]
        .frames
        .first()
        .expect("expected faulting frame 0");
    assert_eq!(
        frame0.module, lib_name,
        "expected late-loaded module name, got report:\n{}",
        reports[0].details()
    );
    assert!(
        frame0.build_id.as_deref().is_some_and(|id| !id.is_empty()),
        "expected build ID for late-loaded library: {frame0:?}"
    );
    if let Ok(raw) = std::fs::read_to_string(report_dir.join("expected.off"))
        && let Ok(sym_off) = raw.trim().parse::<u64>()
    {
        assert!(
            frame0.offset >= sym_off && frame0.offset - sym_off < 0x200,
            "expected offset near symbol offset 0x{sym_off:x}, got 0x{:x}",
            frame0.offset
        );
    }
}
