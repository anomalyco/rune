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
    let exe = std::env::current_exe().expect("current_exe");
    std::process::Command::new(exe)
        .arg("--exact")
        .arg("app::crash::tests::crash_subprocess_entry")
        .arg("--nocapture")
        .env("RUNE_TEST_CRASH_MODE", mode)
        .env("RUNE_TEST_CRASH_DIR", dir)
        .status()
        .expect("spawn crash child")
}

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

        if mode == "sigsegv_chain" {
            let mut bytes = dir.join("chained.marker").as_os_str().as_bytes().to_vec();
            bytes.push(0);
            let leaked = Box::leak(bytes.into_boxed_slice());
            MARKER_PATH.store(leaked.as_mut_ptr().cast(), Ordering::Release);
            // SAFETY: Install a prior `SA_SIGINFO` handler before Rune's crash capture.
            unsafe {
                let mut act: libc::sigaction = core::mem::zeroed();
                libc::sigemptyset(&mut act.sa_mask);
                act.sa_flags = libc::SA_SIGINFO;
                act.sa_sigaction = prior_sigsegv as *const () as usize;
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
            "sigsegv_chain" => {
                // SAFETY: Intentionally raise `SIGSEGV` in the dedicated test subprocess.
                unsafe { libc::raise(libc::SIGSEGV) };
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
