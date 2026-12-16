//! A transparent, borderless window with `MacWindowOptions::corner_radius(16)` rounds its
//! content layer with a continuous curve and keeps its system shadow, and re-samples that
//! shadow once after each show and resize, never on ordinary frames. Reads the layer and
//! counts `-[NSWindow invalidateShadow]` calls without looking at the screen. Opens a native
//! window, so it only runs with RUNE_GUI_TESTS=1 in a logged-in macOS GUI session.

#![allow(unsafe_code)]

pub fn main() { mac::main() }

#[cfg(target_os = "macos")]
mod mac {
    use rune_objc::quartz_core::kCACornerCurveContinuous;
    use rune_objc::{AnyObject, BOOL, Class, Imp, Method, Sel, class, from_objc_bool, msg_send, sel};
    use rune::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Mutex, OnceLock};
    use std::time::Duration;

    struct State { frame: u32 }

    static INVALIDATIONS: AtomicUsize = AtomicUsize::new(0);
    static ORIGINAL: OnceLock<usize> = OnceLock::new();
    static WINDOW: OnceLock<WindowHandle> = OnceLock::new();

    #[link(name = "objc", kind = "dylib")]
    unsafe extern "C" {
        fn class_getInstanceMethod(cls: *const Class, sel: Sel) -> *mut Method;
        fn method_setImplementation(method: *mut Method, imp: Imp) -> Imp;
    }

    unsafe extern "C-unwind" fn counted(this: *mut AnyObject, sel: Sel) {
        INVALIDATIONS.fetch_add(1, Ordering::SeqCst);
        // SAFETY: the original -[NSWindow invalidateShadow] implementation.
        let original: unsafe extern "C-unwind" fn(*mut AnyObject, Sel) = unsafe { std::mem::transmute(*ORIGINAL.get().unwrap()) };
        // SAFETY: forwards the exact `this` and `sel` received by the swizzled `invalidateShadow` IMP.
        unsafe { original(this, sel) }
    }

    /// Counts every `invalidateShadow` on any window that doesn't override it.
    fn count_invalidations() {
        // SAFETY: `NSWindow` is loaded and `counted` matches `void (*)(id, SEL)` for `-[NSWindow invalidateShadow]`.
        let original = unsafe {
            let method = class_getInstanceMethod(class!(NSWindow), sel!(invalidateShadow));
            assert!(!method.is_null(), "NSWindow.invalidateShadow");
            let imp = std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel), Imp>(counted);
            method_setImplementation(method, imp)
        };
        ORIGINAL.set(original as usize).ok();
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().fill(Color { r: 0.2, g: 0.3, b: 0.5, a: 1.0 }).grow(1.0).child(text(format!("frame {}", s.frame)))
    }

    fn wait(what: &str, f: impl Fn() -> bool) {
        let start = rune::time::now();
        while !f() {
            assert!(start.elapsed() < Duration::from_secs(5), "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn count() -> usize { INVALIDATIONS.load(Ordering::SeqCst) }

    /// Waits for a resample beyond `before`, then for things to settle, and returns the count.
    fn resampled(what: &str, before: usize) -> usize {
        wait(what, || count() > before);
        std::thread::sleep(Duration::from_millis(400));
        count()
    }

    #[derive(Debug)]
    struct Readback { radius: f64, continuous: bool, masks: bool, shadow: bool }

    fn read(window: &WindowHandle) -> Readback {
        use raw_window_handle::RawWindowHandle;
        window.with_raw_handle(|raw| {
            let RawWindowHandle::AppKit(handle) = raw.as_raw() else { panic!("not AppKit") };
            let view = handle.ns_view.as_ptr().cast::<AnyObject>();
            // SAFETY: readbacks on the main thread from a live view.
            unsafe {
                let layer: *mut AnyObject = msg_send![view, layer];
                let window: *mut AnyObject = msg_send![view, window];
                let curve: *mut AnyObject = msg_send![layer, cornerCurve];
                let continuous: BOOL = msg_send![curve, isEqualToString: kCACornerCurveContinuous];
                let masks: BOOL = msg_send![layer, masksToBounds];
                let shadow: BOOL = msg_send![window, hasShadow];
                Readback { radius: msg_send![layer, cornerRadius], continuous: from_objc_bool(continuous), masks: from_objc_bool(masks), shadow: from_objc_bool(shadow) }
            }
        }).expect("window handle")
    }

    pub fn main() {
        if std::env::var_os("RUNE_GUI_TESTS").is_none() {
            println!("macos_window_corners: skipped (set RUNE_GUI_TESTS=1 in a GUI session)");
            return;
        }
        std::thread::spawn(|| { std::thread::sleep(Duration::from_secs(60)); eprintln!("timeout"); std::process::exit(2) });
        count_invalidations();
        let spec = AppSpec::new("corners", (240.0, 160.0), || State { frame: 0 }, view);
        let options = WindowOptions::default()
            .transparent(true)
            .borderless(true)
            .min_size((0.0, 0.0))
            .macos(|m| m.shadow(true).corner_radius(16.0));
        let window = &WINDOW;
        let (ready_tx, ready_rx) = mpsc::channel();
        let app = App::new(spec).args(Vec::new()).keep_running().window_options(options)
            .on_ready(move |w| { window.set(w.clone()).ok(); ready_tx.send(()).ok(); });
        let handle = app.handle();
        let result = std::sync::Arc::new(Mutex::new(None));
        let out = result.clone();
        std::thread::spawn(move || {
            let run = std::panic::catch_unwind(|| {
                ready_rx.recv_timeout(Duration::from_secs(10)).expect("window ready");
                let (tx, rx) = mpsc::channel();
                handle.update(move |_, _| { tx.send(read(window.get().unwrap())).ok(); });
                let readback = rx.recv_timeout(Duration::from_secs(5)).expect("readback");
                println!("macos_window_corners: layer {readback:?}");
                assert_eq!(readback.radius, 16.0);
                assert!(readback.continuous && readback.masks && readback.shadow, "{readback:?}");

                let shown = resampled("a resample after the first frame", 0);
                println!("macos_window_corners: show -> frame: {shown} invalidateShadow");
                for _ in 0..8 {
                    handle.update(|s, _| s.frame += 1);
                    std::thread::sleep(Duration::from_millis(30));
                }
                std::thread::sleep(Duration::from_millis(300));
                assert_eq!(count(), shown, "ordinary frames must not resample");

                window.get().unwrap().resize_instant((320.0, 200.0));
                let resized = resampled("a resample after the resize", shown);
                println!("macos_window_corners: resize -> frame: {resized} invalidateShadow");
                assert_eq!(resized, shown + 1, "one resample per resize");

                handle.hide();
                wait("hide", || !handle.is_visible());
                std::thread::sleep(Duration::from_millis(200));
                let hidden = count();
                handle.show();
                let reshown = resampled("a resample after showing again", hidden);
                println!("macos_window_corners: hide, show -> frame: {reshown} invalidateShadow");
                assert_eq!(reshown, hidden + 1, "one resample per show");
            });
            *out.lock().unwrap() = Some(run.is_ok());
            handle.quit();
        });
        app.run();
        assert_eq!(*result.lock().unwrap(), Some(true), "macos_window_corners failed");
        println!("macos_window_corners: ok");
    }
}
