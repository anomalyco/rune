//! Off-screen macOS integration test for `App::on_quit_request` and `QuitResponse`.
//! Spawns child processes with `NSApplicationActivationPolicyProhibited` and windowless hosts
//! so ZERO windows, ZERO Dock icons, ZERO menu bar changes, and ZERO system dialogs appear,
//! while driving real `-[NSApplication terminate:]`, `applicationShouldTerminate:`, and
//! `replyToApplicationShouldTerminate:`.

#![allow(unsafe_code)]

pub fn main() { mac::main(); }

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::os::unix::process::ExitStatusExt;
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;

    use rune_objc::app_kit::{NSApplication, NSApplicationActivationPolicy};
    use rune_objc::foundation::NSThread;
    use rune_objc::runtime::object_getClass;
    use rune_objc::{AnyObject, BOOL, Class, Imp, Method, RcBlock, Retained, Sel, msg_send, sel};
    use rune::{App, AppSpec, QuitResponse, RunOptions, Tx, WindowOptions, WindowSpec, el};

    const CASE: &str = "RUNE_MACOS_QUIT_REQUEST_CASE";
    const TERMINATE_NOW: usize = 1;
    const TERMINATE_LATER: usize = 2;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopDefaultMode: *const c_void;
        fn CFRunLoopGetMain() -> *mut c_void;
        fn CFRunLoopPerformBlock(rl: *mut c_void, mode: *const c_void, block: *const c_void);
        fn CFRunLoopWakeUp(rl: *mut c_void);
        fn CFRelease(cf: *const c_void);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGSessionCopyCurrentDictionary() -> *const c_void;
    }

    /// Whether this process can reach the window server, the check Rune's launch makes: over ssh
    /// to a Mac no one is logged in to, the event loop refuses to start, so there is nothing to test.
    fn window_server_session() -> bool {
        // SAFETY: a Copy-rule CF function; a non-null result is released exactly once.
        unsafe {
            let session = CGSessionCopyCurrentDictionary();
            if session.is_null() {
                return false;
            }
            CFRelease(session);
        }
        true
    }

    fn on_default_mode(f: impl FnOnce() + 'static) {
        let f = Cell::new(Some(f));
        let block = RcBlock::new(move || {
            if let Some(f) = f.take() {
                f();
            }
        });
        // SAFETY: main-thread CoreFoundation calls; kCFRunLoopDefaultMode is static and
        // CFRunLoopPerformBlock copies the block.
        unsafe {
            let rl = CFRunLoopGetMain();
            CFRunLoopPerformBlock(rl, kCFRunLoopDefaultMode, block.as_raw());
            CFRunLoopWakeUp(rl);
        }
    }

    fn check_hidden_app() -> Retained<NSApplication> {
        assert!(NSThread::is_main_thread(), "main thread");
        // SAFETY: verified above to run on the macOS main thread.
        let app = unsafe { NSApplication::shared_application() };
        assert!(
            matches!(
                app.activation_policy(),
                NSApplicationActivationPolicy::Accessory | NSApplicationActivationPolicy::Prohibited
            ),
            "unexpected activation policy: {:?}",
            app.activation_policy(),
        );
        assert!(app.windows().is_empty(), "off-screen test must open no windows");
        app
    }

    /// Queues `f` to run on `kCFRunLoopDefaultMode` on the first idle turn after `Windows::resumed`
    /// (and `quit::install`) completes.
    fn after_resumed<S: 'static>(handle: &rune::AppHandle<S>, f: impl FnOnce() + Send + 'static) {
        let mut f = Some(f);
        handle.update(move |_, _| {
            if let Some(f) = f.take() {
                on_default_mode(f);
            }
        });
    }

    fn ask_delegate_directly(app: &NSApplication) -> usize {
        // SAFETY: main-thread AppKit calls on the live NSApplication and its winit delegate.
        unsafe {
            let delegate: *mut AnyObject = msg_send![app, delegate];
            assert!(!delegate.is_null(), "NSApplication delegate missing");
            msg_send![delegate, applicationShouldTerminate: app.as_ptr()]
        }
    }

    fn trigger_real_terminate(app: &NSApplication) {
        app.terminate(None);
    }

    static HOOK_COUNT: AtomicUsize = AtomicUsize::new(0);
    static QUIT_COUNT: AtomicUsize = AtomicUsize::new(0);
    static ORDER: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    static HOST1_DEFER: AtomicBool = AtomicBool::new(false);

    struct WatchdogGuard(Option<std::sync::mpsc::Sender<()>>);
    impl Drop for WatchdogGuard {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() { let _sent = tx.send(()); }
        }
    }

    pub fn main() {
        let _watchdog = if std::env::var_os(CASE).is_some() {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                if matches!(rx.recv_timeout(Duration::from_secs(15)), Err(std::sync::mpsc::RecvTimeoutError::Timeout)) {
                    eprintln!("macos_quit_request: child timed out");
                    std::process::exit(99);
                }
            });
            Some(WatchdogGuard(Some(tx)))
        } else {
            None
        };
        match rune::env::var(CASE).as_deref() {
            Some("no_hook_delegate_now") => case_no_hook_delegate_now(),
            Some("no_hook_terminate") => case_no_hook_terminate(),
            Some("hook_delegate_later") => case_hook_delegate_later(),
            Some("hook_returns_quit") => case_hook_returns_quit(),
            Some("hook_defers_then_tx_quit") => case_hook_defers_then_tx_quit(),
            Some("tx_quit_inside_hook") => case_tx_quit_inside_hook(),
            Some("two_hosts_order_and_short_circuit") => case_two_hosts_order_and_short_circuit(),
            Some("app_initiated_no_spurious_mac_reply") => case_app_initiated_no_spurious_mac_reply(),
            Some("open_windows_tx_quit_orderly") => case_open_windows_tx_quit(true),
            Some("open_windows_tx_quit_fast") => case_open_windows_tx_quit(false),
            Some("open_windows_terminate_now") => case_open_windows_terminate(false),
            Some("open_windows_terminate_later_allow") => case_open_windows_terminate(true),
            _ => parent(),
        }
    }

    fn run_child(case: &str) -> (std::process::ExitStatus, String) {
        let out = Command::new(std::env::current_exe().expect("current_exe"))
            .env_remove("RUNE_HARNESS_SUITE")
            .env(CASE, case)
            .env("RUST_BACKTRACE", "0")
            .output()
            .expect("spawn child");
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        println!("--- {case}: {:?}\n{log}", out.status);
        (out.status, log)
    }

    fn parent() {
        if !window_server_session() {
            println!("macos_quit_request: skipped, no window server session (no one is logged in to this Mac)");
            return;
        }
        for (case, expected_markers) in [
            ("no_hook_delegate_now", &["DELEGATE_ANSWER=1", "QUIT_RAN=1"][..]),
            ("no_hook_terminate", &["BEFORE_TERMINATE", "QUIT_RAN=1"][..]),
            ("hook_delegate_later", &["DELEGATE_ANSWER=2", "HOOK_RAN=1", "QUIT_RAN=1"][..]),
            ("hook_returns_quit", &["HOOK_RAN=1", "QUIT_RAN=1"][..]),
            (
                "hook_defers_then_tx_quit",
                &[
                    "TERMINATE1_RETURNED",
                    "DEFAULT_MODE_UPDATE=1",
                    "TERMINATE2_RETURNED",
                    "HOOK_TOTAL=2",
                    "QUIT_RAN=1",
                ][..],
            ),
            ("tx_quit_inside_hook", &["HOOK_RAN=1", "QUIT_RAN=1"][..]),
            (
                "two_hosts_order_and_short_circuit",
                &["AFTER_T1=h1,h2", "AFTER_T2=h1,h2,h1", "QUIT_TOTAL=2"][..],
            ),
            (
                "app_initiated_no_spurious_mac_reply",
                &[
                    "ASK_REASON=Update:DIRTY=true",
                    "DECISION_1=false",
                    "ASK_REASON=Update:DIRTY=false",
                    "DECISION_2=true",
                    "MAC_REPLIES_BEFORE_QUIT=0",
                    "QUIT_REASON=Some(Update)",
                    "MAC_REPLIES_FINAL=0",
                ][..],
            ),
        ] {
            let (status, log) = run_child(case);
            assert_eq!(status.signal(), None, "{case} aborted with signal: {status:?}\n{log}");
            assert!(status.success(), "{case} failed: {status:?}\n{log}");
            for marker in expected_markers {
                assert!(log.contains(marker), "{case} missing {marker:?} in:\n{log}");
            }
        }
        for (case, expected_events, expected_markers) in [
            (
                "open_windows_tx_quit_orderly",
                &["quit:a:quitting=true", "quit:b:quitting=true"][..],
                &[][..],
            ),
            (
                "open_windows_tx_quit_fast",
                &["quit:a:quitting=true", "quit:b:quitting=true"][..],
                &[][..],
            ),
            (
                "open_windows_terminate_now",
                &[
                    "quit:a:quitting=true",
                    "quit:b:quitting=true",
                    "close:a:quitting=true",
                    "close:b:quitting=true",
                ][..],
                &[][..],
            ),
            (
                "open_windows_terminate_later_allow",
                &[
                    "quit:a:quitting=true",
                    "quit:b:quitting=true",
                    "close:a:quitting=true",
                    "close:b:quitting=true",
                ][..],
                &["REQ=a", "REQ=b"][..],
            ),
        ] {
            let (status, log) = run_child(case);
            assert_eq!(status.signal(), None, "{case} aborted with signal: {status:?}\n{log}");
            assert!(status.success(), "{case} failed: {status:?}\n{log}");
            let events: Vec<&str> = log.lines().filter_map(|l| l.strip_prefix("EVENT=")).collect();
            assert_eq!(events, expected_events, "{case} unexpected hook order in:\n{log}");
            for marker in expected_markers {
                assert!(log.contains(marker), "{case} missing {marker:?} in:\n{log}");
            }
        }
        println!("macos_quit_request: ok");
    }

    fn case_no_hook_delegate_now() {
        rune::orderly_exit();
        let app = App::new(AppSpec::new("no-hook-now", (120.0, 80.0), || (), |_, _| el()))
            .args(Vec::<String>::new())
            .accessory()
            .windowless()
            .on_quit(|_, _| {
                let n = QUIT_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
                eprintln!("QUIT_RAN={n}");
            });
        let handle = app.handle();
        let quit_handle = handle.clone();
        after_resumed(&handle, move || {
            let ns = check_hidden_app();
            let reply = ask_delegate_directly(&ns);
            eprintln!("DELEGATE_ANSWER={reply}");
            assert_eq!(reply, TERMINATE_NOW);
            quit_handle.quit();
        });
        app.run();
    }

    fn case_no_hook_terminate() {
        let app = App::new(AppSpec::new("no-hook-term", (120.0, 80.0), || (), |_, _| el()))
            .args(Vec::<String>::new())
            .accessory()
            .windowless()
            .on_quit(|_, _| {
                let n = QUIT_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
                eprintln!("QUIT_RAN={n}");
            });
        let handle = app.handle();
        after_resumed(&handle, || {
            let ns = check_hidden_app();
            eprintln!("BEFORE_TERMINATE");
            trigger_real_terminate(&ns);
        });
        app.run();
    }

    fn case_hook_delegate_later() {
        rune::orderly_exit();
        let app = App::new(AppSpec::new("hook-later", (120.0, 80.0), || (), |_, _| el()))
            .args(Vec::<String>::new())
            .accessory()
            .windowless()
            .on_quit_request(|_, _| {
                let n = HOOK_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
                eprintln!("HOOK_RAN={n}");
                QuitResponse::Defer
            })
            .on_quit(|_, _| {
                let n = QUIT_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
                eprintln!("QUIT_RAN={n}");
            });
        let handle = app.handle();
        let quit_handle = handle.clone();
        after_resumed(&handle, move || {
            let ns = check_hidden_app();
            let reply = ask_delegate_directly(&ns);
            eprintln!("DELEGATE_ANSWER={reply}");
            assert_eq!(reply, TERMINATE_LATER);
            // Let WakeEvent::QuitRequest run and reply NO before exiting programmatically.
            std::thread::spawn(move || {
                let start = rune::time::now();
                while HOOK_COUNT.load(Ordering::SeqCst) == 0 && start.elapsed() < Duration::from_secs(5) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                std::thread::sleep(Duration::from_millis(10));
                quit_handle.quit();
            });
        });
        app.run();
    }

    fn case_hook_returns_quit() {
        let app = App::new(AppSpec::new("hook-quit", (120.0, 80.0), || (), |_, _| el()))
            .args(Vec::<String>::new())
            .accessory()
            .windowless()
            .on_quit_request(|_, _| {
                assert!(!rune::quitting(), "quitting() must be false while on_quit_request runs");
                let n = HOOK_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
                eprintln!("HOOK_RAN={n}");
                QuitResponse::Quit
            })
            .on_quit(|_, _| {
                assert!(rune::quitting(), "quitting() must be true in on_quit");
                let n = QUIT_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
                eprintln!("QUIT_RAN={n}");
            });
        let handle = app.handle();
        after_resumed(&handle, || {
            let ns = check_hidden_app();
            trigger_real_terminate(&ns);
        });
        app.run();
    }

    fn case_hook_defers_then_tx_quit() {
        rune::orderly_exit();
        let app = App::new(AppSpec::new("hook-defer", (120.0, 80.0), || 0u32, |_, _| el()))
            .args(Vec::<String>::new())
            .accessory()
            .windowless()
            .on_quit_request(|s, _| {
                assert!(!rune::quitting(), "quitting() must stay false on Defer");
                *s += 1;
                let n = HOOK_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
                eprintln!("HOOK_CALL={n}");
                QuitResponse::Defer
            })
            .on_quit(|_, _| {
                let n = QUIT_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
                eprintln!("QUIT_RAN={n}");
            });
        let handle = app.handle();
        let drive = handle.clone();
        after_resumed(&handle, move || {
            let handle = drive;
            let ns = check_hidden_app();
            // 1. First real terminate: returns once replyToApplicationShouldTerminate:NO runs.
            trigger_real_terminate(&ns);
            eprintln!("TERMINATE1_RETURNED");
            assert_eq!(HOOK_COUNT.load(Ordering::SeqCst), 1);
            assert_eq!(QUIT_COUNT.load(Ordering::SeqCst), 0);
            assert!(!rune::quitting());

            // 2. Prove the loop returned to kCFRunLoopDefaultMode and processes normal updates,
            //    then fire a second real terminate: and finally exit via Tx::quit().
            let h = handle.clone();
            on_default_mode(move || {
                h.update(|s, _| {
                    assert_eq!(*s, 1);
                    eprintln!("DEFAULT_MODE_UPDATE=1");
                });
                let h2 = h.clone();
                on_default_mode(move || {
                    assert!(NSThread::is_main_thread(), "main thread");
                    // SAFETY: verified above to run on the macOS main thread.
                    let ns = unsafe { NSApplication::shared_application() };
                    trigger_real_terminate(&ns);
                    eprintln!("TERMINATE2_RETURNED");
                    assert_eq!(HOOK_COUNT.load(Ordering::SeqCst), 2);
                    assert_eq!(QUIT_COUNT.load(Ordering::SeqCst), 0);
                    eprintln!("HOOK_TOTAL={}", HOOK_COUNT.load(Ordering::SeqCst));
                    // 3. Programmatic Tx::quit() exits cleanly without re-asking on_quit_request.
                    h2.update(|_, tx| tx.quit());
                });
            });
        });
        app.run();
        assert_eq!(HOOK_COUNT.load(Ordering::SeqCst), 2, "Tx::quit must not re-invoke on_quit_request");
        assert_eq!(QUIT_COUNT.load(Ordering::SeqCst), 1);
    }

    fn case_tx_quit_inside_hook() {
        let app = App::new(AppSpec::new("tx-quit-in-hook", (120.0, 80.0), || (), |_, _| el()))
            .args(Vec::<String>::new())
            .accessory()
            .windowless()
            .on_quit_request(|_, tx| {
                let n = HOOK_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
                eprintln!("HOOK_RAN={n}");
                // Calling Tx::quit() inside on_quit_request must upgrade the pending
                // NSTerminateLater reply to YES even when the hook returns Defer.
                tx.quit();
                QuitResponse::Defer
            })
            .on_quit(|_, _| {
                let n = QUIT_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
                eprintln!("QUIT_RAN={n}");
            });
        let handle = app.handle();
        after_resumed(&handle, || {
            let ns = check_hidden_app();
            trigger_real_terminate(&ns);
        });
        app.run();
    }

    fn case_two_hosts_order_and_short_circuit() {
        rune::orderly_exit();
        let res = rune::try_run_windows_with_args(RunOptions { accessory: true }, std::iter::empty::<String>(), |_| {
            let h1 = App::new(AppSpec::new("h1", (120.0, 80.0), || (), |_, _| el()))
                .windowless()
                .on_quit_request(|_, _| {
                    ORDER.lock().unwrap().push("h1");
                    if HOST1_DEFER.load(Ordering::SeqCst) { QuitResponse::Defer } else { QuitResponse::Quit }
                })
                .on_quit(|_, _| {
                    let n = QUIT_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
                    eprintln!("QUIT_TOTAL={n}");
                });
            let h1_handle = h1.handle();
            let h2 = App::new(AppSpec::new("h2", (120.0, 80.0), || (), |_, _| el()))
                .windowless()
                .on_quit_request(|_, _| {
                    ORDER.lock().unwrap().push("h2");
                    QuitResponse::Defer
                })
                .on_quit(|_, _| {
                    let n = QUIT_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
                    eprintln!("QUIT_TOTAL={n}");
                });
            let drive = h1_handle.clone();
            after_resumed(&h1_handle, move || {
                let h1_handle = drive;
                let ns = check_hidden_app();
                // First terminate: h1 allows, h2 defers -> both run in order.
                trigger_real_terminate(&ns);
                eprintln!("AFTER_T1={}", ORDER.lock().unwrap().join(","));

                // Second terminate: h1 defers -> short-circuits before h2.
                HOST1_DEFER.store(true, Ordering::SeqCst);
                let h = h1_handle.clone();
                on_default_mode(move || {
                    assert!(NSThread::is_main_thread(), "main thread");
                    // SAFETY: verified above to run on the macOS main thread.
                    let ns = unsafe { NSApplication::shared_application() };
                    trigger_real_terminate(&ns);
                    eprintln!("AFTER_T2={}", ORDER.lock().unwrap().join(","));
                    h.quit();
                });
            });
            vec![WindowSpec::from_app("h1", h1), WindowSpec::from_app("h2", h2)]
        });
        assert!(res.is_ok(), "run_windows_with failed: {res:?}");
        assert_eq!(QUIT_COUNT.load(Ordering::SeqCst), 2);
    }

    static REPLY_CALL_COUNT: AtomicUsize = AtomicUsize::new(0);
    static ORIG_REPLY_IMP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    #[link(name = "objc", kind = "dylib")]
    unsafe extern "C" {
        fn class_getInstanceMethod(cls: *const Class, sel: Sel) -> *mut Method;
        fn method_getImplementation(method: *mut Method) -> Imp;
        fn method_setImplementation(method: *mut Method, imp: Imp) -> Imp;
    }

    extern "C-unwind" fn spy_reply_to_should_terminate(this: *mut AnyObject, cmd: Sel, should_terminate: BOOL) {
        REPLY_CALL_COUNT.fetch_add(1, Ordering::SeqCst);
        let orig = ORIG_REPLY_IMP.load(Ordering::SeqCst);
        if orig != 0 {
            // SAFETY: `orig` is the original IMP for `-[NSApplication replyToApplicationShouldTerminate:]`.
            let f: extern "C-unwind" fn(*mut AnyObject, Sel, BOOL) =
                unsafe { std::mem::transmute(orig) };
            f(this, cmd, should_terminate);
        }
    }

    struct ReplySpyGuard {
        method: *mut Method,
        orig: Imp,
    }

    impl Drop for ReplySpyGuard {
        fn drop(&mut self) {
            // SAFETY: restores the original `-[NSApplication replyToApplicationShouldTerminate:]`
            // implementation unconditionally, even on panic/unwind.
            unsafe {
                let _ = method_setImplementation(self.method, self.orig);
            }
            ORIG_REPLY_IMP.store(0, Ordering::SeqCst);
        }
    }

    fn install_reply_spy(app: &NSApplication) -> ReplySpyGuard {
        // SAFETY: main-thread swizzle on NSApplication's replyToApplicationShouldTerminate: in
        // this isolated child test process so we can assert zero spurious calls when MacReply::None.
        unsafe {
            let cls = object_getClass(app.as_objc_ptr());
            let method = class_getInstanceMethod(cls, sel!(replyToApplicationShouldTerminate:));
            assert!(!method.is_null(), "replyToApplicationShouldTerminate: method missing");
            let orig = method_getImplementation(method);
            ORIG_REPLY_IMP.store(orig as usize, Ordering::SeqCst);
            let spy = std::mem::transmute::<extern "C-unwind" fn(*mut AnyObject, Sel, BOOL), Imp>(
                spy_reply_to_should_terminate,
            );
            let _ = method_setImplementation(method, spy);
            ReplySpyGuard { method, orig }
        }
    }

    fn case_app_initiated_no_spurious_mac_reply() {
        rune::orderly_exit();
        struct State {
            dirty: bool,
            after_defer: Option<Box<dyn FnOnce() + Send>>,
        }
        let decisions = std::sync::Arc::new(Mutex::new(Vec::<bool>::new()));
        let app = App::new(AppSpec::new(
            "app-init-no-reply",
            (120.0, 80.0),
            || State { dirty: false, after_defer: None },
            |_, _| el(),
        ))
        .args(Vec::<String>::new())
        .accessory()
        .windowless()
        .on_quit_request_with_reason(|s, reason, _| {
            eprintln!("ASK_REASON={reason:?}:DIRTY={}", s.dirty);
            if s.dirty {
                if let Some(next) = s.after_defer.take() {
                    on_default_mode(next);
                }
                QuitResponse::Defer
            } else {
                QuitResponse::Allow
            }
        })
        .on_quit(|_, _| {
            eprintln!("QUIT_REASON={:?}", rune::quit_reason());
            QUIT_COUNT.fetch_add(1, Ordering::SeqCst);
        });
        thread_local! {
            static ACTIVE_SPY: std::cell::RefCell<Option<ReplySpyGuard>> = const { std::cell::RefCell::new(None) };
        }
        struct ClearSpy;
        impl Drop for ClearSpy {
            fn drop(&mut self) {
                ACTIVE_SPY.with(|s| drop(s.borrow_mut().take()));
            }
        }
        let _clear_spy = ClearSpy;
        let handle = app.handle();
        let drive = handle.clone();
        let dec = std::sync::Arc::clone(&decisions);
        after_resumed(&handle, move || {
            let ns = check_hidden_app();
            ACTIVE_SPY.with(|s| *s.borrow_mut() = Some(install_reply_spy(&ns)));

            // 1. Dirty deferral + cancel via request_quit_then(Update) -> zero AppKit replies.
            // Sequence cancel_quit() alone once dirty deferral actually runs, then start step 2
            // from inside the first decision callback so a second request_quit_then cannot
            // overwrite HandleQuitConsent::Cancel in WindowRequests before it drains.
            let h_cancel = drive.clone();
            drive.update(move |s, _| {
                s.dirty = true;
                s.after_defer = Some(Box::new(move || {
                    h_cancel.cancel_quit();
                }));
            });
            let d1 = std::sync::Arc::clone(&dec);
            let dec2 = std::sync::Arc::clone(&dec);
            let h_step2 = drive.clone();
            drive.request_quit_then(rune::QuitReason::Update, move |ok| {
                d1.lock().unwrap().push(ok);
                eprintln!("DECISION_1={ok}");
                assert!(!ok, "cancel_quit must resolve deferred handoff with false");
                on_default_mode(move || {
                    // 2. Clean handoff -> on_decision(true), still zero AppKit replies, then handle.quit().
                    h_step2.update(|s, _| s.dirty = false);
                    let h3 = h_step2.clone();
                    h_step2.request_quit_then(rune::QuitReason::Update, move |ok| {
                        dec2.lock().unwrap().push(ok);
                        eprintln!("DECISION_2={ok}");
                        eprintln!("MAC_REPLIES_BEFORE_QUIT={}", REPLY_CALL_COUNT.load(Ordering::SeqCst));
                        assert_eq!(REPLY_CALL_COUNT.load(Ordering::SeqCst), 0);
                        h3.quit();
                    });
                });
            });
        });
        app.run();
        drop(_clear_spy);
        let replies = REPLY_CALL_COUNT.load(Ordering::SeqCst);
        eprintln!("MAC_REPLIES_FINAL={replies}");
        assert_eq!(replies, 0, "app-initiated request_quit_then must never call replyToApplicationShouldTerminate:");
        assert_eq!(*decisions.lock().unwrap(), vec![false, true]);
        assert_eq!(QUIT_COUNT.load(Ordering::SeqCst), 1);
    }

    fn open_window_options() -> WindowOptions {
        WindowOptions::default()
            .transparent(true)
            .borderless(true)
            .click_through(true)
            .resizable(false)
            .macos(|m| m.shadow(false))
    }

    fn check_open_windows_app(expected: usize) -> Retained<NSApplication> {
        assert!(NSThread::is_main_thread(), "main thread");
        // SAFETY: verified above to run on the macOS main thread.
        let app = unsafe { NSApplication::shared_application() };
        assert!(
            matches!(
                app.activation_policy(),
                NSApplicationActivationPolicy::Accessory | NSApplicationActivationPolicy::Prohibited
            ),
            "unexpected activation policy: {:?}",
            app.activation_policy(),
        );
        let count = app.windows().count();
        assert!(count >= expected, "expected at least {expected} open NSWindows, got {count}");
        app
    }

    fn open_window_app(
        name: &'static str,
        on_quit: fn(&mut (), &mut Tx),
        on_close: fn(&mut (), &mut Tx),
        on_quit_request: Option<fn(&mut (), &mut Tx) -> QuitResponse>,
    ) -> App<()> {
        let app = App::new(AppSpec::new(name, (120.0, 80.0), || (), |_, _| el()))
            .open_inactive()
            .window_options(open_window_options())
            .on_ready(|w| w.set_opacity(0.0, None))
            .on_quit(on_quit)
            .on_close(on_close);
        if let Some(hook) = on_quit_request { app.on_quit_request(hook) } else { app }
    }

    fn record_quit_a(_: &mut (), _: &mut Tx) {
        eprintln!("EVENT=quit:a:quitting={}", rune::quitting());
    }

    fn record_quit_b(_: &mut (), _: &mut Tx) {
        eprintln!("EVENT=quit:b:quitting={}", rune::quitting());
    }

    fn record_close_a(_: &mut (), _: &mut Tx) {
        eprintln!("EVENT=close:a:quitting={}", rune::quitting());
    }

    fn record_close_b(_: &mut (), _: &mut Tx) {
        eprintln!("EVENT=close:b:quitting={}", rune::quitting());
    }

    fn allow_quit_a(_: &mut (), _: &mut Tx) -> QuitResponse {
        assert!(!rune::quitting(), "quitting() must be false in on_quit_request");
        eprintln!("REQ=a");
        QuitResponse::Allow
    }

    fn allow_quit_b(_: &mut (), _: &mut Tx) -> QuitResponse {
        assert!(!rune::quitting(), "quitting() must be false in on_quit_request");
        eprintln!("REQ=b");
        QuitResponse::Allow
    }

    fn case_open_windows_tx_quit(orderly: bool) {
        if orderly {
            rune::orderly_exit();
        }
        let res = rune::try_run_windows_with_args(
            RunOptions { accessory: true },
            std::iter::empty::<String>(),
            |_| {
                let a = open_window_app("a", record_quit_a, record_close_a, None);
                let a_handle = a.handle();
                let b = open_window_app("b", record_quit_b, record_close_b, None);
                let quit_handle = a_handle.clone();
                after_resumed(&a_handle, move || {
                    let _ns = check_open_windows_app(2);
                    quit_handle.update(|_, tx| tx.quit());
                });
                vec![WindowSpec::from_app("a", a), WindowSpec::from_app("b", b)]
            },
        );
        assert!(res.is_ok(), "try_run_windows_with_args failed: {res:?}");
    }

    fn case_open_windows_terminate(use_hook: bool) {
        if use_hook {
            rune::orderly_exit();
        }
        let res = rune::try_run_windows_with_args(
            RunOptions { accessory: true },
            std::iter::empty::<String>(),
            move |_| {
                let req_a: Option<fn(&mut (), &mut Tx) -> QuitResponse> =
                    use_hook.then_some(allow_quit_a);
                let req_b: Option<fn(&mut (), &mut Tx) -> QuitResponse> =
                    use_hook.then_some(allow_quit_b);
                let a = open_window_app("a", record_quit_a, record_close_a, req_a);
                let a_handle = a.handle();
                let b = open_window_app("b", record_quit_b, record_close_b, req_b);
                after_resumed(&a_handle, move || {
                    let ns = check_open_windows_app(2);
                    trigger_real_terminate(&ns);
                });
                vec![WindowSpec::from_app("a", a), WindowSpec::from_app("b", b)]
            },
        );
        assert!(res.is_ok(), "try_run_windows_with_args failed: {res:?}");
    }
}
